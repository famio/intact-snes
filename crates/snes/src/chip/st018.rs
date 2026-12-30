//! The Seta ST018 (Hayazashi Nidan Morita Shogi 2): an ARM CPU with its own ROM and RAM, which
//! trades bytes with the console through a port each way. Its program is in the chip, so it comes
//! from a dump of it. After fullsnes's "SNES Cart Seta ST018" chapter, written from the game and
//! the program alone: what it doesn't know is marked as a guess here.
//!
//! The CPU is the Game Boy Advance's (ARMv4T). The ST018's seems to be an ARMv3, whose
//! instructions are the same; the later ones, which the program doesn't use, aren't refused.

use std::sync::Arc;

use intact_arm::bus::{Access, Bus};
use intact_arm::cpu::Cpu;

/// The chip's program ROM, at 00000000h, and its data ROM, at A0000000h: a dump has both, in this
/// order.
const PROGRAM: usize = 0x2_0000;
const DATA: usize = 0x8000;
pub const DUMP_LEN: usize = PROGRAM + DATA;
pub const FILE: &str = "st018.rom";
const RAM: usize = 0x4000;

/// The oscillator on the board. That the CPU runs at its speed, a cycle for each access, is a
/// guess.
const HZ: u64 = 21_440_000;

/// Oscillator cycles from a reset, or from its end, until the chip says that it's ready (a guess).
const RESET_TIME: u64 = 1024;

// The status register's bits, on whichever side they are seen.
const TO_SNES: u8 = 0x01;
const FLAG: u8 = 0x04;
const TO_ARM: u8 = 0x08;
/// Bit 7, which the game waits for, and bit 6, which it would if it was made otherwise.
const READY: u8 = 0xC0;

/// What the CPU is wired to.
struct Board {
    rom: Arc<[u8]>,
    ram: Vec<u8>,
    /// The byte last sent each way, and which are yet to be taken.
    to_snes: u8,
    to_arm: u8,
    status: u8,
    /// Cycles the CPU has used, less those it was given: past the time reached, when above 0.
    ahead: i64,
}

crate::state::snapshot!(Board {
    ram: Vec<u8>,
    to_snes: u8,
    to_arm: u8,
    status: u8,
    ahead: i64,
} skip { rom });

impl Default for Board {
    fn default() -> Self {
        Self { rom: Arc::new([]), ram: vec![0; RAM], to_snes: 0, to_arm: 0, status: 0, ahead: 0 }
    }
}

fn word(memory: &[u8], at: usize) -> u32 {
    memory.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl Board {
    /// The aligned word at `addr`. The top three address bits pick the device, which repeats
    /// (a guess) through the rest; where there is none, 0 is read (a guess).
    fn read(&mut self, addr: u32) -> u32 {
        self.ahead += 1;
        let at = addr as usize & !3;
        match addr >> 29 {
            0 => word(&self.rom, at & (PROGRAM - 1)),
            2 => match addr & 0x3C {
                0x10 => {
                    self.status &= !TO_ARM;
                    self.to_arm as u32
                }
                0x20 => (self.status & (TO_SNES | TO_ARM)) as u32,
                _ => 0,
            },
            // Eight bits wide, and read so: what a word gives isn't known.
            5 => word(&self.rom, PROGRAM + (at & (DATA - 1))),
            7 => word(&self.ram, at & (RAM - 1)),
            _ => 0,
        }
    }

    fn write(&mut self, addr: u32, bytes: &[u8]) {
        self.ahead += 1;
        match addr >> 29 {
            2 => match addr & 0x3C {
                0x00 => {
                    self.to_snes = bytes[0];
                    self.status |= TO_SNES;
                }
                0x10 => self.status |= FLAG,
                // $20-$2F set the chip up, in ways not known.
                _ => {}
            },
            7 => {
                let at = addr as usize & (RAM - 1) & !(bytes.len() - 1);
                self.ram[at..at + bytes.len()].copy_from_slice(bytes);
            }
            _ => {}
        }
    }
}

impl Bus for Board {
    fn read8(&mut self, addr: u32, _: Access) -> u8 {
        (self.read(addr) >> (8 * (addr & 3))) as u8
    }
    fn read16(&mut self, addr: u32, _: Access) -> u16 {
        (self.read(addr) >> (8 * (addr & 2))) as u16
    }
    fn read32(&mut self, addr: u32, _: Access) -> u32 {
        self.read(addr)
    }
    fn write8(&mut self, addr: u32, value: u8, _: Access) {
        self.write(addr, &[value]);
    }
    fn write16(&mut self, addr: u32, value: u16, _: Access) {
        self.write(addr, &value.to_le_bytes());
    }
    fn write32(&mut self, addr: u32, value: u32, _: Access) {
        self.write(addr, &value.to_le_bytes());
    }
    fn idle(&mut self) {
        self.ahead += 1;
    }
}

pub struct St018 {
    cpu: Cpu,
    board: Board,
    /// The console holds the CPU in reset.
    held: bool,
    /// Cycles until the chip is ready; the CPU starts then, if it isn't held.
    busy: u64,
    /// Master clocks the chip has run to, and the part of a cycle carried over, in the
    /// oscillator's Hz.
    clock: u64,
    carry: u64,
    master_hz: u64,
}

crate::state::snapshot!(St018 {
    cpu: Cpu,
    board: Board,
    held: bool,
    busy: u64,
    clock: u64,
    carry: u64,
} skip { master_hz });

impl Default for St018 {
    fn default() -> Self {
        Self {
            cpu: Cpu::new(),
            board: Board::default(),
            held: false,
            busy: RESET_TIME,
            clock: 0,
            carry: 0,
            master_hz: crate::system::NTSC_HZ as u64,
        }
    }
}

impl St018 {
    /// The chip with the ROMs of `dump`, which has `DUMP_LEN` bytes or more.
    pub fn new(dump: &[u8], master_hz: u64) -> Self {
        let mut chip = Self { master_hz, ..Self::default() };
        chip.board.rom = dump[..DUMP_LEN].into();
        chip
    }

    /// The same chip at power on, sharing the dump.
    pub fn fresh(&self) -> Self {
        let mut chip = Self { master_hz: self.master_hz, ..Self::default() };
        chip.board.rom = self.board.rom.clone();
        chip
    }

    /// Whether a loaded state's chip can be run, on a console at master clock `clock`: it's never
    /// far behind.
    pub fn sane(&self, clock: u64) -> bool {
        clock.checked_sub(self.clock).is_some_and(|behind| behind < 1 << 20)
            && self.board.ram.len() == RAM
            && (0..1024).contains(&self.board.ahead)
            && self.busy <= RESET_TIME
            && self.carry < self.master_hz
    }

    // The console's side, at $3800-$3804.

    /// `None` where nothing answers.
    pub fn read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x3800 => {
                self.board.status &= !TO_SNES;
                Some(self.board.to_snes)
            }
            // What it gives isn't known; the game reads it to take the flag down.
            0x3802 => {
                self.board.status &= !FLAG;
                Some(0)
            }
            0x3804 => {
                let ready = if self.busy == 0 { READY } else { 0 };
                Some(self.board.status & (TO_SNES | FLAG) | ready)
            }
            _ => None,
        }
    }

    pub fn write(&mut self, addr: u16, v: u8) {
        match addr {
            0x3802 => {
                self.board.to_arm = v;
                self.board.status |= TO_ARM;
            }
            // 0 lets the CPU run, and 1 holds it in reset. $FF may be a "soft reset": here it is one
            // that ends by itself, which serves a game whether or not it writes 0 next. Guesses
            // too: a reset empties the ports and keeps the RAM, and the chip gets ready even held.
            0x3804 => {
                if v != 0 {
                    self.board.status = 0;
                }
                if v != 0 || self.held {
                    self.busy = RESET_TIME;
                    self.board.ahead = 0;
                }
                self.held = v != 0 && v != 0xFF;
            }
            _ => {}
        }
    }

    /// Whether the CPU is out of reset.
    fn running(&self) -> bool {
        !self.held && self.busy == 0
    }

    /// Runs the chip up to master clock `until`.
    pub fn run(&mut self, until: u64) {
        if until <= self.clock {
            return;
        }
        let total = (until - self.clock) * HZ + self.carry;
        let mut cycles = total / self.master_hz;
        self.carry = total % self.master_hz;
        self.clock = until;
        if self.busy > 0 {
            let wait = self.busy.min(cycles);
            self.busy -= wait;
            cycles -= wait;
            if self.running() {
                self.cpu = Cpu::new();
                self.cpu.r[15] = 0;
                self.cpu.flush(&mut self.board);
            }
        }
        if self.running() {
            self.board.ahead -= cycles as i64;
            while self.board.ahead < 0 {
                self.cpu.step(&mut self.board);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: u64 = 21_477_272;

    /// A monitor in the program ROM: takes a command and an address, and for a write a word;
    /// answers with a word, or for a write with the flag. 0 reads a byte, 1 a word, 2 writes a
    /// byte, 3 a word, 4 answers with the CPSR an SWI kept, and more with $55 out of the
    /// undefined-instruction exception.
    #[rustfmt::skip]
    const MONITOR: &[u32] = &[
        // vectors:
        0xEA000001, // b start
        0xEA000025, // b undef
        0xEA000022, // b swint
        // start:
        0xE3A0D20E, // mov r13, #0xE0000000
        0xE28DD901, // add r13, r13, #0x4000
        0xE3A0C101, // mov r12, #0x40000000
        // loop:
        0xEB000023, // bl take
        0xE1A04000, // mov r4, r0
        0xEB000026, // bl take4
        0xE1A05000, // mov r5, r0
        0xE3540000, // cmp r4, #0
        0x05D50000, // ldrbeq r0, [r5]
        0xE3540001, // cmp r4, #1
        0x05950000, // ldreq r0, [r5]
        0xE3540002, // cmp r4, #2
        0x2A000008, // bhs store
        // give4:
        0xE3A06004, // mov r6, #4
        0xE59C1020, // 1:  ldr r1, [r12, #0x20]
        0xE3110001, // tst r1, #1
        0x1AFFFFFC, // bne 1b
        0xE58C0000, // str r0, [r12]
        0xE1A00420, // mov r0, r0, lsr #8
        0xE2566001, // subs r6, r6, #1
        0x1AFFFFF8, // bne 1b
        0xEAFFFFEC, // b loop
        // store:
        0x8A000002, // bhi 2f
        0xEB000014, // bl take4
        0xE5C50000, // strb r0, [r5]
        0xEA000003, // b done
        0xE3540003, // 2:  cmp r4, #3
        0x8A000003, // bhi 3f
        0xEB00000F, // bl take4
        0xE5850000, // str r0, [r5]
        // done:
        0xE58C0010, // str r0, [r12, #0x10]
        0xEAFFFFE2, // b loop
        0xE3540004, // 3:  cmp r4, #4
        0x0F000000, // svceq #0
        0xE7F000F0, // .word 0xE7F000F0
        // swint:
        0xE14F0000, // mrs r0, spsr
        0xEAFFFFE7, // b give4
        // undef:
        0xE3A00055, // mov r0, #0x55
        0xE321F0D3, // msr cpsr_c, #0xD3
        0xEAFFFFE4, // b give4
        // take:
        0xE59C0020, // ldr r0, [r12, #0x20]
        0xE3100008, // tst r0, #8
        0x0AFFFFFC, // beq take
        0xE5DC0010, // ldrb r0, [r12, #0x10]
        0xE1A0F00E, // mov pc, r14
        // take4:
        0xE92D4000, // stmfd r13!, {r14}
        0xE3A07000, // mov r7, #0
        0xE3A06004, // mov r6, #4
        0xEBFFFFF6, // 4:  bl take
        0xE1807467, // orr r7, r0, r7, ror #8
        0xE2566001, // subs r6, r6, #1
        0x1AFFFFFB, // bne 4b
        0xE1A00467, // mov r0, r7, ror #8
        0xE8BD8000, // ldmfd r13!, {pc}
    ];

    fn dump() -> Vec<u8> {
        let mut dump: Vec<u8> = MONITOR.iter().flat_map(|w| w.to_le_bytes()).collect();
        dump.resize(PROGRAM, 0);
        dump[PROGRAM - 4..].copy_from_slice(&[0xFC, 0xFD, 0xFE, 0xFF]);
        dump.extend((0..DATA).map(|i| (i ^ i >> 8) as u8));
        dump
    }

    fn chip() -> St018 {
        let mut chip = St018::new(&dump(), MASTER);
        assert_eq!(chip.read(0x3804), Some(0));
        wait(&mut chip, READY);
        chip
    }

    /// Runs until the console sees one of `bits` in the status.
    fn wait(chip: &mut St018, bits: u8) {
        for _ in 0..100 {
            if chip.read(0x3804).unwrap() & bits != 0 {
                return;
            }
            chip.run(chip.clock + 128);
        }
        panic!("no answer");
    }

    fn send(chip: &mut St018, bytes: &[u8]) {
        for &b in bytes {
            chip.write(0x3802, b);
            // Taken: the console can't see it, and the game goes by time or answers.
            while chip.board.status & TO_ARM != 0 {
                chip.run(chip.clock + 16);
            }
        }
    }

    fn answer(chip: &mut St018) -> u32 {
        let byte = |_| {
            wait(chip, TO_SNES);
            let b = chip.read(0x3800).unwrap();
            assert_eq!(chip.read(0x3804).unwrap() & TO_SNES, 0);
            b
        };
        u32::from_le_bytes([0, 1, 2, 3].map(byte))
    }

    fn ask(chip: &mut St018, command: u8, addr: u32) -> u32 {
        send(chip, &[command]);
        send(chip, &addr.to_le_bytes());
        answer(chip)
    }

    fn put(chip: &mut St018, command: u8, addr: u32, value: u32) {
        assert_eq!(chip.read(0x3804), Some(READY));
        send(chip, &[command]);
        send(chip, &addr.to_le_bytes());
        send(chip, &value.to_le_bytes());
        wait(chip, FLAG);
        assert_eq!(chip.read(0x3804), Some(READY | FLAG));
        chip.read(0x3802);
        assert_eq!(chip.read(0x3804), Some(READY));
    }

    #[test]
    fn the_arm_sees_its_memory() {
        let chip = &mut chip();
        assert_eq!(ask(chip, 1, 0), MONITOR[0]);
        assert_eq!(ask(chip, 1, 0x1_FFFC), 0xFFFE_FDFC);
        assert_eq!(ask(chip, 0, 0x1_FFFE), 0xFE);
        for at in [0, 1, 2, 3, 0x1234, 0x7FFF] {
            assert_eq!(ask(chip, 0, 0xA000_0000 + at), (at ^ at >> 8) & 0xFF, "{at:X}");
        }
        put(chip, 3, 0xE000_0000, 0x1234_5678);
        put(chip, 2, 0xE000_0001, 0xABCD_EF99);
        assert_eq!(ask(chip, 1, 0xE000_0000), 0x1234_9978);
        assert_eq!(ask(chip, 0, 0xE000_0003), 0x12);
        // The program's own misaligned "str r14,[r2,2]" goes to the word it is in; a misaligned
        // read turns the word.
        put(chip, 3, 0xE000_0402, 0x0102_0304);
        assert_eq!(ask(chip, 1, 0xE000_0400), 0x0102_0304);
        assert_eq!(ask(chip, 1, 0xE000_0401), 0x0401_0203);
        // The ROMs aren't written, nor is what isn't there.
        put(chip, 3, 0x0000_0000, 0);
        put(chip, 3, 0xA000_0000, 0);
        put(chip, 3, 0x6000_0000, 0x1111_1111);
        assert_eq!(ask(chip, 1, 0), MONITOR[0]);
        assert_eq!(ask(chip, 0, 0xA000_0001), 1);
        assert_eq!(ask(chip, 1, 0x6000_0000), 0);
        // Nor does setting the chip up do anything.
        put(chip, 3, 0x4000_002C, 0xFFFF_FFFF);
        assert_eq!(ask(chip, 1, 0x4000_0020), 0);
    }

    #[test]
    fn the_arm_takes_exceptions() {
        let chip = &mut chip();
        // Out of supervisor mode, IRQ and FIQ off, with Z and C from the comparison before.
        assert_eq!(ask(chip, 4, 0), 0x6000_00D3);
        assert_eq!(ask(chip, 5, 0), 0x55);
        // And it goes on, with its stack.
        assert_eq!(ask(chip, 1, 0), MONITOR[0]);
    }

    #[test]
    fn a_reset_holds_the_arm_and_starts_it_over() {
        let chip = &mut chip();
        put(chip, 3, 0xE000_0000, 0x1234_5678);
        for hold in [0x01, 0x80] {
            // Amid a command, with a byte on its way.
            send(chip, &[1, 0, 0]);
            chip.write(0x3802, 9);
            chip.write(0x3804, hold);
            assert_eq!((chip.read(0x3804), chip.board.status), (Some(0), 0));
            wait(chip, READY);
            // Held, it takes nothing.
            chip.write(0x3802, 9);
            chip.run(chip.clock + 100_000);
            assert_eq!(chip.board.status, TO_ARM);
            chip.write(0x3804, hold);
            chip.write(0x3804, 0);
            assert_eq!(chip.read(0x3804), Some(0));
            wait(chip, READY);
            assert_eq!(ask(chip, 1, 0xE000_0000), 0x1234_5678);
        }
        // $FF lets go by itself, and a 0 after it does no harm.
        for zero in [false, true] {
            send(chip, &[1, 0, 0]);
            chip.write(0x3804, 0xFF);
            assert_eq!(chip.read(0x3804), Some(0));
            if zero {
                chip.write(0x3804, 0);
            }
            wait(chip, READY);
            assert_eq!(ask(chip, 1, 0xE000_0000), 0x1234_5678);
        }
        // Let go already, it isn't reset by being let go again.
        send(chip, &[1, 0, 0]);
        chip.write(0x3804, 0);
        assert_eq!(chip.read(0x3804), Some(READY));
        send(chip, &[0, 0xE0]);
        assert_eq!(answer(chip), 0x1234_5678);
    }

    #[test]
    fn it_runs_at_its_oscillators_speed_however_the_time_is_cut() {
        // add r0, r0, #1; b $-4: four cycles.
        let mut dump = vec![0; DUMP_LEN];
        dump[..4].copy_from_slice(&0xE280_0001u32.to_le_bytes());
        dump[4..8].copy_from_slice(&0xEAFF_FFFDu32.to_le_bytes());
        for step in [1, 7, 128, 1364, MASTER / 10] {
            let mut chip = St018::new(&dump, MASTER);
            while chip.clock < MASTER / 10 {
                chip.run((chip.clock + step).min(MASTER / 10));
                assert!(chip.sane(chip.clock));
            }
            let cycles = MASTER / 10 * HZ / MASTER - RESET_TIME;
            // Two fetches first, then the loop.
            let counted = (cycles - 2).div_ceil(4);
            assert!(counted > 500_000);
            assert_eq!(chip.cpu.r[0] as u64, counted, "{step}");
            assert!(chip.board.ahead < 3);
        }
    }

    #[test]
    fn a_state_with_the_chip_far_from_the_consoles_time_is_refused() {
        let mut chip = chip();
        chip.run(1 << 30);
        for (clock, sane) in [((1 << 30) - 1, false), (1 << 30, true), ((1 << 30) + 1364, true), (1 << 31, false)] {
            assert_eq!(chip.sane(clock), sane);
        }
    }

    #[test]
    fn only_its_three_ports_answer() {
        let chip = &mut chip();
        for addr in [0x37FF, 0x3801, 0x3803, 0x3805, 0x3900] {
            assert_eq!(chip.read(addr), None);
            chip.write(addr, 1);
        }
        assert_eq!((chip.read(0x3804), chip.board.status), (Some(READY), 0));
    }
}
