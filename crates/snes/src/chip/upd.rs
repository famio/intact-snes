//! The NEC uPD77C25 (DSP-1, DSP-1B, DSP-2, DSP-3, DSP-4) and its larger sibling the uPD96050
//! (Seta ST010, ST011): a fixed-program DSP with 24-bit opcodes that each take one cycle. The
//! programs are in the chip, so they come from a dump of it. After fullsnes's "SNES Cart
//! DSP-n/ST010/ST011" chapters.

/// Which program a board's chip holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Dsp1,
    Dsp1b,
    Dsp2,
    Dsp3,
    Dsp4,
    St010,
    St011,
}

impl Model {
    /// Whether `chip::dsp1`, `chip::dsp2` or `chip::dsp3` can do the chip's work when there is no dump.
    pub fn has_stand_in(self) -> bool {
        matches!(self, Model::Dsp1 | Model::Dsp1b | Model::Dsp2 | Model::Dsp3)
    }

    /// The dump's file name, as emulators commonly have it.
    pub fn file(self) -> &'static str {
        match self {
            Model::Dsp1 => "dsp1.rom",
            Model::Dsp1b => "dsp1b.rom",
            Model::Dsp2 => "dsp2.rom",
            Model::Dsp3 => "dsp3.rom",
            Model::Dsp4 => "dsp4.rom",
            Model::St010 => "st010.rom",
            Model::St011 => "st011.rom",
        }
    }

    /// The uPD96050 of the Seta chips.
    pub fn big(self) -> bool {
        matches!(self, Model::St010 | Model::St011)
    }

    /// Opcodes, data ROM words and data RAM words the chip has.
    fn sizes(self) -> (usize, usize, usize) {
        if self.big() { (16384, 2048, 2048) } else { (2048, 1024, 256) }
    }

    /// The chip's clock in Hz.
    fn hz(self) -> u64 {
        match self {
            Model::St010 => 11_000_000,
            Model::St011 => 15_000_000,
            _ => 7_600_000,
        }
    }

    /// The bytes a dump of this chip has: its opcodes, three bytes each, then its data ROM.
    pub fn dump_len(self) -> usize {
        let (program, data, _) = self.sizes();
        program * 3 + data * 2
    }

    /// The program a Seta board has: the header doesn't say. The titles may be in katakana, which
    /// reads as spaces, but the two boards' ROMs differ: 512 KiB with an ST011 (Morita Shogi), 1 MiB
    /// with an ST010 (Exhaust Heat II).
    pub fn seta(title: &str, rom_len: usize) -> Self {
        let t = title.to_ascii_uppercase();
        let shogi = t.contains("SHOGI") || t.contains("MORITA");
        if shogi || rom_len <= 0x8_0000 { Model::St011 } else { Model::St010 }
    }

    /// The program a DSP-n board has, by its title: the header doesn't say.
    pub fn dsp(title: &str) -> Self {
        let t = title.to_ascii_uppercase();
        if t.contains("DUNGEON MASTER") {
            Model::Dsp2
        } else if t.starts_with("SD") && t.trim_end().ends_with("GX") {
            // SD Gundam GX: its title is in katakana, which reads as spaces here.
            Model::Dsp3
        } else if t.contains("3000") || t.contains("PLANETS CHAMP") {
            Model::Dsp4
        } else if t.contains("PILOTWINGS") {
            // Pilotwings shows DSP-1's bugs in its demo; the DSP-1B fixed them.
            Model::Dsp1
        } else {
            Model::Dsp1b
        }
    }
}

const RQM: u16 = 0x8000;
const DRS: u16 = 0x1000;
const DRC: u16 = 0x0400;
/// SR's bits that a program can't write: the two that tell of DR, and 2 to 6, which are nothing.
const READ_ONLY: u16 = RQM | DRS | 0x1F << 2;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Flags {
    s1: bool,
    s0: bool,
    c: bool,
    z: bool,
    ov1: bool,
    ov0: bool,
}

impl Flags {
    fn pack(self) -> u8 {
        (self.s1 as u8) << 5
            | (self.s0 as u8) << 4
            | (self.c as u8) << 3
            | (self.z as u8) << 2
            | (self.ov1 as u8) << 1
            | self.ov0 as u8
    }

    fn unpack(v: u8) -> Self {
        Self {
            s1: v & 0x20 != 0,
            s0: v & 0x10 != 0,
            c: v & 0x08 != 0,
            z: v & 0x04 != 0,
            ov1: v & 0x02 != 0,
            ov0: v & 0x01 != 0,
        }
    }
}

pub struct Upd {
    pub model: Model,
    program: std::sync::Arc<[u32]>,
    data_rom: std::sync::Arc<[u16]>,
    pub ram: Vec<u16>,
    pc: u16,
    rp: u16,
    dp: u16,
    stack: [u16; 8],
    sp: u8,
    k: u16,
    l: u16,
    a: u16,
    b: u16,
    flag_a: u8,
    flag_b: u8,
    tr: u16,
    trb: u16,
    pub sr: u16,
    dr: u16,
    so: u16,
    /// Master clocks the chip has run to, and the part of a cycle carried over, in the chip's
    /// cycles times the master clock's rate.
    pub clock: u64,
    carry: u64,
    master_hz: u64,
    /// Bumped whenever the data RAM changes: the Seta chips keep it with a battery.
    pub generation: u64,
}

crate::state::snapshot!(Upd {
    ram: Vec<u16>,
    pc: u16,
    rp: u16,
    dp: u16,
    stack: [u16; 8],
    sp: u8,
    k: u16,
    l: u16,
    a: u16,
    b: u16,
    flag_a: u8,
    flag_b: u8,
    tr: u16,
    trb: u16,
    sr: u16,
    dr: u16,
    so: u16,
    clock: u64,
    carry: u64,
} skip { model, program, data_rom, master_hz, generation });

impl Default for Upd {
    fn default() -> Self {
        Self::new(Model::Dsp1b, &[], crate::system::NTSC_HZ as u64)
    }
}

impl Upd {
    /// The chip with the program and data ROM of `dump`, in any of the dump layouts fullsnes
    /// lists: little-endian 24-bit opcodes, big-endian, or big-endian padded to 32 bits.
    pub fn new(model: Model, dump: &[u8], master_hz: u64) -> Self {
        let (program_len, data_len, ram_len) = model.sizes();
        let padded = dump.len() == program_len * 4 + data_len * 2;
        let width = if padded { 4 } else { 3 };
        // Every program starts with "JRQM $" in its first four opcodes: 97C0xx.
        let big_endian = (0..4).any(|i| dump.get(i * width) == Some(&0x97) && dump.get(i * width + 1) == Some(&0xC0));
        let mut program = vec![0u32; program_len];
        for (i, op) in program.iter_mut().enumerate() {
            let at = i * width;
            if let Some(b) = dump.get(at..at + 3) {
                *op = if big_endian {
                    (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32
                } else {
                    (b[2] as u32) << 16 | (b[1] as u32) << 8 | b[0] as u32
                };
            }
        }
        let base = program_len * width;
        let mut data_rom = vec![0u16; data_len];
        for (i, word) in data_rom.iter_mut().enumerate() {
            let at = base + i * 2;
            if let Some(b) = dump.get(at..at + 2) {
                *word = if big_endian { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) };
            }
        }
        Self {
            model,
            program: program.into(),
            data_rom: data_rom.into(),
            ram: vec![0; ram_len],
            pc: 0,
            rp: 0x3FF,
            dp: 0,
            stack: [0; 8],
            sp: 0,
            k: 0,
            l: 0,
            a: 0,
            b: 0,
            flag_a: 0,
            flag_b: 0,
            tr: 0,
            trb: 0,
            sr: 0,
            dr: 0,
            so: 0,
            clock: 0,
            carry: 0,
            master_hz,
            generation: 0,
        }
    }

    /// Whether this is the same model as `other`, with as much memory.
    pub fn is_like(&self, other: &Self) -> bool {
        self.model == other.model
            && self.ram.len() == other.ram.len()
            && self.program.len() == other.program.len()
            && self.data_rom.len() == other.data_rom.len()
    }

    /// The same chip at power on, sharing the dump.
    pub fn fresh(&self) -> Self {
        let mut chip = Self::new(self.model, &[], self.master_hz);
        chip.program = self.program.clone();
        chip.data_rom = self.data_rom.clone();
        chip
    }

    /// The same chip at power on, to go on from master clock `clock` with its start already run.
    pub fn started(&self, clock: u64) -> Self {
        let mut chip = self.fresh();
        chip.clock = clock.saturating_sub(100_000);
        chip.run(clock);
        chip
    }

    /// Gives it `bytes` as the console would, with time to take each in, before the console goes on.
    pub fn tell(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_dr(b);
            let clock = self.clock;
            self.clock = clock.saturating_sub(10_000);
            self.run(clock);
        }
    }

    /// Whether a DSP-1 waits for a command: a byte, where all else goes over in words.
    pub fn idle(&self) -> bool {
        self.sr & (RQM | DRC) == RQM | DRC
    }

    /// The master clock it has run up to.
    pub fn clock(&self) -> u64 {
        self.clock
    }

    // The console's side: the data register and the status register's top byte.

    pub fn read_dr(&mut self) -> u8 {
        if self.sr & DRC != 0 {
            self.sr &= !RQM;
            return self.dr as u8;
        }
        if self.sr & DRS == 0 {
            self.sr |= DRS;
            self.dr as u8
        } else {
            self.sr &= !(DRS | RQM);
            (self.dr >> 8) as u8
        }
    }

    pub fn write_dr(&mut self, v: u8) {
        if self.sr & DRC != 0 {
            self.sr &= !RQM;
            self.dr = (self.dr & 0xFF00) | v as u16;
            return;
        }
        if self.sr & DRS == 0 {
            self.sr |= DRS;
            self.dr = (self.dr & 0xFF00) | v as u16;
        } else {
            self.sr &= !(DRS | RQM);
            self.dr = (self.dr & 0x00FF) | (v as u16) << 8;
        }
    }

    pub fn read_sr(&self) -> u8 {
        (self.sr >> 8) as u8
    }

    /// The console's view of the data RAM (the Seta chips'): a byte at a time, low byte at
    /// even addresses.
    pub fn read_ram(&self, addr: u16) -> u8 {
        let w = self.ram[(addr as usize >> 1) % self.ram.len()];
        if addr & 1 == 0 { w as u8 } else { (w >> 8) as u8 }
    }

    pub fn write_ram(&mut self, addr: u16, v: u8) {
        let i = (addr as usize >> 1) % self.ram.len();
        let w = self.ram[i];
        let new = if addr & 1 == 0 { (w & 0xFF00) | v as u16 } else { (w & 0x00FF) | (v as u16) << 8 };
        if new != w {
            self.ram[i] = new;
            self.generation += 1;
        }
    }

    /// Whether a loaded state's chip can be run, on a console at master clock `clock`: it is never
    /// far behind.
    pub fn sane(&self, clock: u64) -> bool {
        clock.checked_sub(self.clock).is_some_and(|behind| behind < 1 << 20)
            && self.carry < self.master_hz
            && self.pc <= self.program_mask()
            && self.sp <= self.stack_mask()
    }

    /// Runs the chip up to master clock `until`.
    pub fn run(&mut self, until: u64) {
        if until <= self.clock {
            return;
        }
        // Cycles of the chip in the time, kept exact with the remainder.
        let hz = self.model.hz();
        let total = (until - self.clock) * hz + self.carry;
        let mut cycles = total / self.master_hz;
        self.carry = total % self.master_hz;
        self.clock = until;
        while cycles > 0 {
            let op = self.program[self.pc as usize % self.program.len()];
            // Waiting on the console: a jump to itself while RQM keeps it there.
            if op >> 22 == 2 {
                let brch = (op >> 13) & 0x1FF;
                let target = self.jump_target(op);
                let waiting = match brch {
                    0x0BE => self.sr & RQM != 0,
                    0x0BC => self.sr & RQM == 0,
                    _ => false,
                };
                if waiting && target == self.pc {
                    return;
                }
            }
            self.step(op);
            cycles -= 1;
        }
    }

    fn jump_target(&self, op: u32) -> u16 {
        let na = ((op >> 2) & 0x7FF) as u16;
        if self.model.big() { na | ((op & 3) as u16) << 11 | (self.pc & 0x2000) } else { na }
    }

    fn program_mask(&self) -> u16 {
        (self.program.len() - 1) as u16
    }

    fn step(&mut self, op: u32) {
        self.pc = self.pc.wrapping_add(1) & self.program_mask();
        match op >> 22 {
            0 | 1 => self.alu(op),
            2 => self.jump(op),
            _ => {
                let id = (op >> 6) as u16;
                self.write_dst((op & 0xF) as u8, id);
            }
        }
        // The multiplier works on K and L after every instruction; read as M and N.
    }

    fn product(&self) -> i32 {
        (self.k as i16 as i32 * self.l as i16 as i32).wrapping_mul(2)
    }

    fn dp_mask(&self) -> u16 {
        (self.ram.len() - 1) as u16
    }

    fn read_src(&mut self, src: u8) -> u16 {
        match src {
            0x0 => self.trb,
            0x1 => self.a,
            0x2 => self.b,
            0x3 => self.tr,
            0x4 => self.dp,
            0x5 => self.rp,
            0x6 => self.data_rom[self.rp as usize % self.data_rom.len()],
            0x7 => 0x8000 - Flags::unpack(self.flag_a).s1 as u16,
            0x8 => {
                self.sr |= RQM;
                self.dr
            }
            0x9 => self.dr,
            0xA => self.sr,
            0xB | 0xC => 0,
            0xD => self.k,
            0xE => self.l,
            _ => self.ram[(self.dp & self.dp_mask()) as usize],
        }
    }

    fn write_dst(&mut self, dst: u8, v: u16) {
        match dst {
            0x1 => self.a = v,
            0x2 => self.b = v,
            0x3 => self.tr = v,
            0x4 => self.dp = v & self.dp_mask(),
            0x5 => self.rp = v & (self.data_rom.len() - 1) as u16,
            0x6 => {
                self.sr |= RQM;
                self.dr = v;
            }
            0x7 => self.sr = self.sr & READ_ONLY | v & !READ_ONLY,
            0x8 | 0x9 => self.so = v,
            0xA => self.k = v,
            0xB => {
                self.k = v;
                self.l = self.data_rom[self.rp as usize % self.data_rom.len()];
            }
            0xC => {
                self.l = v;
                self.k = self.ram[((self.dp | 0x40) & self.dp_mask()) as usize];
            }
            0xD => self.l = v,
            0xE => self.trb = v,
            0xF => {
                let i = (self.dp & self.dp_mask()) as usize;
                if self.ram[i] != v {
                    self.ram[i] = v;
                    self.generation += 1;
                }
            }
            _ => {}
        }
    }

    fn alu(&mut self, op: u32) {
        let src = ((op >> 4) & 0xF) as u8;
        let dst = (op & 0xF) as u8;
        let idb = self.read_src(src);
        let alu_op = (op >> 16) & 0xF;
        if alu_op != 0 {
            let use_b = op & 0x8000 != 0;
            let p = match (op >> 20) & 3 {
                0 => self.ram[(self.dp & self.dp_mask()) as usize],
                1 => idb,
                2 => (self.product() >> 16) as u16,
                _ => self.product() as u16,
            };
            let (acc, flags, other_c) = if use_b {
                (self.b, Flags::unpack(self.flag_b), Flags::unpack(self.flag_a).c)
            } else {
                (self.a, Flags::unpack(self.flag_a), Flags::unpack(self.flag_b).c)
            };
            let (r, flags) = Self::compute(alu_op, acc, p, flags, other_c);
            if use_b {
                self.b = r;
                self.flag_b = flags.pack();
            } else {
                self.a = r;
                self.flag_a = flags.pack();
            }
        }
        self.write_dst(dst, idb);
        // DP's low 4 bits step; its high 4 bits flip by DPH.
        let dpl = match (op >> 13) & 3 {
            1 => self.dp.wrapping_add(1) & 0xF,
            2 => self.dp.wrapping_sub(1) & 0xF,
            3 => 0,
            _ => self.dp & 0xF,
        };
        let dph = ((op >> 9) & 0xF) as u16;
        self.dp = ((self.dp & !0xF) ^ (dph << 4)) | dpl;
        self.dp &= self.dp_mask();
        if op & 0x100 != 0 {
            self.rp = self.rp.wrapping_sub(1) & (self.data_rom.len() - 1) as u16;
        }
        if op & 0x40_0000 != 0 {
            self.sp = self.sp.wrapping_sub(1) & self.stack_mask();
            self.pc = self.stack[self.sp as usize] & self.program_mask();
        }
    }

    fn stack_mask(&self) -> u8 {
        if self.model.big() { 7 } else { 3 }
    }

    fn compute(op: u32, acc: u16, p: u16, mut f: Flags, other_c: bool) -> (u16, Flags) {
        let arith = |f: &mut Flags, r: u16, c: bool, ov: bool| {
            f.s0 = r & 0x8000 != 0;
            f.z = r == 0;
            f.c = c;
            f.ov0 = ov;
            if ov {
                f.s1 = f.s0;
                f.ov1 = !f.ov1;
            }
        };
        let logic = |f: &mut Flags, r: u16, c: bool| {
            f.s0 = r & 0x8000 != 0;
            f.s1 = f.s0;
            f.z = r == 0;
            f.c = c;
            f.ov0 = false;
            f.ov1 = false;
        };
        let add = |a: u16, b: u16, c: bool| {
            let r = a as u32 + b as u32 + c as u32;
            let v = r as u16;
            (v, r > 0xFFFF, (!(a ^ b) & (a ^ v) & 0x8000) != 0)
        };
        let sub = |a: u16, b: u16, c: bool| {
            let r = a as i32 - b as i32 - c as i32;
            let v = r as u16;
            (v, r < 0, ((a ^ b) & (a ^ v) & 0x8000) != 0)
        };
        let r = match op {
            0x1 => {
                let r = acc | p;
                logic(&mut f, r, false);
                r
            }
            0x2 => {
                let r = acc & p;
                logic(&mut f, r, false);
                r
            }
            0x3 => {
                let r = acc ^ p;
                logic(&mut f, r, false);
                r
            }
            0x4 | 0x6 | 0x8 => {
                let (b, c) = match op {
                    0x4 => (p, false),
                    0x6 => (p, other_c),
                    _ => (1, false),
                };
                let (r, c, ov) = sub(acc, b, c);
                arith(&mut f, r, c, ov);
                r
            }
            0x5 | 0x7 | 0x9 => {
                let (b, c) = match op {
                    0x5 => (p, false),
                    0x7 => (p, other_c),
                    _ => (1, false),
                };
                let (r, c, ov) = add(acc, b, c);
                arith(&mut f, r, c, ov);
                r
            }
            0xA => {
                let r = !acc;
                logic(&mut f, r, false);
                r
            }
            0xB => {
                let r = ((acc as i16) >> 1) as u16;
                logic(&mut f, r, acc & 1 != 0);
                r
            }
            0xC => {
                let r = acc << 1 | other_c as u16;
                logic(&mut f, r, acc & 0x8000 != 0);
                r
            }
            0xD => {
                let r = acc << 2 | 3;
                logic(&mut f, r, false);
                r
            }
            0xE => {
                let r = acc << 4 | 15;
                logic(&mut f, r, false);
                r
            }
            _ => {
                let r = acc.rotate_left(8);
                logic(&mut f, r, false);
                r
            }
        };
        (r, f)
    }

    fn jump(&mut self, op: u32) {
        let brch = (op >> 13) & 0x1FF;
        let target = self.jump_target(op);
        let fa = Flags::unpack(self.flag_a);
        let fb = Flags::unpack(self.flag_b);
        let dpl = self.dp & 0xF;
        let taken = match brch {
            0x000 => {
                self.pc = self.so & self.program_mask();
                return;
            }
            0x100 => {
                self.pc = target & !0x2000 & self.program_mask();
                return;
            }
            0x101 => {
                self.pc = (target | 0x2000) & self.program_mask();
                return;
            }
            0x140 | 0x141 => {
                self.stack[self.sp as usize] = self.pc;
                self.sp = (self.sp + 1) & self.stack_mask();
                let t = if brch == 0x141 { target | 0x2000 } else { target & !0x2000 };
                self.pc = t & self.program_mask();
                return;
            }
            0x080 => !fa.c,
            0x082 => fa.c,
            0x084 => !fb.c,
            0x086 => fb.c,
            0x088 => !fa.z,
            0x08A => fa.z,
            0x08C => !fb.z,
            0x08E => fb.z,
            0x090 => !fa.ov0,
            0x092 => fa.ov0,
            0x094 => !fb.ov0,
            0x096 => fb.ov0,
            0x098 => !fa.ov1,
            0x09A => fa.ov1,
            0x09C => !fb.ov1,
            0x09E => fb.ov1,
            0x0A0 => !fa.s0,
            0x0A2 => fa.s0,
            0x0A4 => !fb.s0,
            0x0A6 => fb.s0,
            0x0A8 => !fa.s1,
            0x0AA => fa.s1,
            0x0AC => !fb.s1,
            0x0AE => fb.s1,
            0x0B0 => dpl == 0,
            0x0B1 => dpl != 0,
            0x0B2 => dpl == 0xF,
            0x0B3 => dpl != 0xF,
            // The serial port isn't wired: its acknowledges stay low.
            0x0B4 | 0x0B8 => true,
            0x0B6 | 0x0BA => false,
            0x0BC => self.sr & RQM == 0,
            0x0BE => self.sr & RQM != 0,
            _ => false,
        };
        if taken {
            // A conditional jump keeps PC's bit 13.
            self.pc = ((self.pc & 0x2000) | (target & 0x1FFF)) & self.program_mask();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ld(id: u16, dst: u32) -> u32 {
        0xC0_0000 | (id as u32) << 6 | dst
    }

    fn dump(program: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for &op in program {
            out.extend_from_slice(&[op as u8, (op >> 8) as u8, (op >> 16) as u8]);
        }
        out.resize(Model::Dsp1b.dump_len(), 0);
        out
    }

    #[test]
    fn a_value_goes_out_through_dr_in_two_halves() {
        // LD #$1234 -> A ; ALU: A = A + 1 (INC), copy A to DR ; JRQM $
        let program = [ld(0x1234, 1), 0x09_0000 | 0x1 << 4 | 0x6, 0x80_0000 | 0x0BE << 13 | 2 << 2];
        let mut upd = Upd::new(Model::Dsp1b, &dump(&program), 21_477_272);
        upd.run(100);
        assert_eq!(upd.sr & RQM, RQM);
        assert_eq!(upd.read_dr(), 0x34);
        assert_eq!(upd.read_dr(), 0x12);
        assert_eq!(upd.sr & RQM, 0);
        assert_eq!(upd.a, 0x1235);
    }

    #[test]
    fn it_takes_in_what_it_is_told() {
        // A move from DR (source 8) asks for the next byte; each is waited for with JRQM $.
        let wait = |pc: u32| 0x80_0000 | 0x0BE << 13 | pc << 2;
        let program = [ld(0x0400, 7), 0x80, wait(2), 0x81, wait(4), 0x82, wait(6)];
        let mut upd = Upd::new(Model::Dsp2, &dump(&program), 21_477_272).started(5_000_000);
        upd.tell(&[0x03, 0x0A]);
        assert_eq!((upd.a, upd.b, upd.clock), (0x03, 0x0A, 5_000_000));
        assert!(upd.idle());
    }

    #[test]
    fn the_multiplier_doubles_the_signed_product() {
        let mut upd = Upd::new(Model::Dsp1b, &dump(&[]), 21_477_272);
        upd.k = 0x4000;
        upd.l = 0xC000;
        assert_eq!(upd.product(), -(0x4000 * 0x4000 * 2));
    }

    fn jump(brch: u32, to: u32) -> u32 {
        0x80_0000 | brch << 13 | (to & 0x7FF) << 2 | (to >> 11 & 3)
    }

    /// An ALU instruction moving `src` to `dst` and returning if `ret`.
    fn mov(src: u32, dst: u32, ret: bool) -> u32 {
        (ret as u32) << 22 | src << 4 | dst
    }

    #[test]
    fn the_seta_chips_reach_the_upper_half_of_their_program() {
        // Long calls eight deep go between the halves of the program, conditional jumps stay in
        // theirs, and each return comes back to the half it left.
        let mut program = vec![0; 0x4000];
        program[0] = ld(1, 1);
        program[1] = jump(0x141, 0x0010); // call $2010
        program[2] = jump(0x100, 2);
        program[0x2010] = ld(2, 2);
        program[0x2011] = jump(0x088, 0x1800); // A isn't zero: on to $3800
        program[0x3800] = jump(0x140, 0x1000); // call $1000
        program[0x3801] = mov(4, 1, true); // DP to A, back to 2
        program[0x1000] = ld(0x7FF, 4);
        program[0x1001] = mov(2, 15, true); // B to the last word of the RAM
        let mut upd = Upd::new(Model::St011, &{
            let mut out: Vec<u8> = program.iter().flat_map(|op: &u32| op.to_le_bytes()[..3].to_vec()).collect();
            out.resize(Model::St011.dump_len(), 0);
            out
        }, 21_477_272);
        upd.run(200);
        assert_eq!((upd.pc, upd.sp, upd.a, upd.b, upd.dp), (2, 0, 0x7FF, 2, 0x7FF));
        assert_eq!((upd.read_ram(0xFFE), upd.read_ram(0xFFF)), (2, 0));
        for n in 0..8 {
            upd.step(jump(0x140, n));
        }
        for n in (0..7).rev() {
            upd.step(mov(0, 0, true));
            assert_eq!(upd.pc, n + 1);
        }
    }

    #[test]
    fn the_flags_drive_the_jumps() {
        let mut upd = Upd::new(Model::St010, &[], 21_477_272);
        let alu = |op: u32, b: u32| 1 << 20 | op << 16 | b << 15 | 3 << 4;
        // (operation, A before, TR, A after, the jumps it takes of those on A's flags)
        for (op, a, p, after, taken) in [
            (0x5, 0x7FFF, 1, 0x8000, [0x080, 0x088, 0x092, 0x09A, 0x0A2, 0x0AA]), // ADD: overflow
            (0x5, 0xFFFF, 1, 0x0000, [0x082, 0x08A, 0x090, 0x098, 0x0A0, 0x0A8]),
            (0x4, 0x0001, 2, 0xFFFF, [0x082, 0x088, 0x090, 0x098, 0x0A2, 0x0A8]), // SUB: borrow
            (0x1, 0x8000, 1, 0x8001, [0x080, 0x088, 0x090, 0x098, 0x0A2, 0x0AA]), // OR
            (0xB, 0x8001, 0, 0xC000, [0x082, 0x088, 0x090, 0x098, 0x0A2, 0x0AA]), // SHR1
            (0xF, 0x1234, 0, 0x3412, [0x080, 0x088, 0x090, 0x098, 0x0A0, 0x0A8]), // XCHG
        ] {
            (upd.a, upd.tr, upd.flag_a) = (a, p, 0);
            upd.step(alu(op, 0));
            assert_eq!(upd.a, after, "{op:X}");
            for pair in (0x080..0x0B0).step_by(2).filter(|b| b & 4 == 0) {
                upd.pc = 0x2000;
                upd.step(jump(pair, 0x123));
                assert_eq!(upd.pc == 0x2123, taken.contains(&pair), "{op:X} {pair:03X}");
            }
        }
    }

    #[test]
    fn a_board_is_told_by_its_title_or_its_size() {
        assert_eq!(Model::seta("EXHAUST HEAT2", 0x10_0000), Model::St010);
        assert_eq!(Model::seta("F1 ROC II", 0x10_0000), Model::St010);
        assert_eq!(Model::seta("            2", 0x10_0000), Model::St010);
        assert_eq!(Model::seta("", 0x8_0000), Model::St011);
        assert_eq!(Model::dsp("TOP GEAR 3000"), Model::Dsp4);
        assert_eq!(Model::dsp("       TG3000"), Model::Dsp4);
        assert_eq!(Model::dsp("SUPER MARIOKART"), Model::Dsp1b);
    }
}
