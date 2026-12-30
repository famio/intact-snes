//! The CPU's quick way through what games do nearly all the time: 65C816 code in ROM (or work RAM,
//! as long as it leaves itself alone), in native mode, that reads ROM and RAM and writes work RAM,
//! between two events. It does exactly what `Cpu::step` (cpu.rs, which names its sources) would, to
//! the clock. Anything else (I/O, a chip's registers, an instruction an event falls into, memory with
//! uneven speeds, emulation or decimal mode) it leaves alone, before any of the instruction is done,
//! for `Cpu::step` to do.
//!
//! Each instruction is a function that ends by calling the next one's, which an optimizing build
//! makes a jump, with the CPU's registers in the machine's. In other builds the calls nest, no
//! deeper than the instructions between two events of a line.
//!
//! A function gets the clocks left until the event and the program counter in one word (`at`),
//! as nearly every instruction moves both.

use crate::cpu::{Bus as _, C, Cpu, D, I, M, N, V, X, Z};
use crate::system::{FAST_RAM, FAST_ROM, FAST_WRAM, System};

/// A run of a bank's pages that are one piece of ROM, read at one speed.
#[derive(Clone, Copy)]
pub(crate) struct Window {
    /// Where in ROM it begins, and how long it is.
    rom: u32,
    len: u32,
    /// The program counter there.
    pc: u16,
    /// Clocks a read takes; 0 where the bank has none, `UNKNOWN` until it is looked for.
    speed: u8,
}

const UNKNOWN: u8 = 0xFF;

/// How much of the code in work RAM is looked at at once, a copy, and how much of it before the CPU.
pub(crate) const NEAR: usize = 512;
const BEFORE: usize = 128;

impl Window {
    pub(crate) const UNKNOWN: Self = Self { rom: 0, len: 0, pc: 0, speed: UNKNOWN };

    /// The one around $8000, where every map has the bank's ROM.
    fn find(bank: u8, fast: &[u32; 2048]) -> Self {
        let page = |n: usize| fast[(bank as usize) << 3 | n];
        let is_rom = |e: u32| e & 3 == FAST_ROM && e >> 4 & 0xF != 0;
        let none = Self { rom: 0, len: 0, pc: 0, speed: 0 };
        if !is_rom(page(4)) {
            return none;
        }
        // A page is the next one of the same piece.
        let follows = |n: usize| page(n) == page(n - 1).wrapping_add(0x2000);
        let (mut first, mut last) = (4, 4);
        while first > 0 && follows(first) {
            first -= 1;
        }
        while last < 7 && follows(last + 1) {
            last += 1;
        }
        Self {
            rom: page(first) & !0x1FFF,
            len: ((last - first + 1) as u32) << 13,
            pc: (first as u16) << 13,
            speed: (page(first) >> 4 & 0xF) as u8,
        }
    }
}

/// The last taken jump back, for loops that wait to be seen: where to, the writes and events
/// counted by then (`System::effects`), and the registers the last two times.
#[derive(Clone, Copy)]
pub(crate) struct Watch {
    to: u32,
    effects: u32,
    keys: [u64; 2],
}

impl Watch {
    pub(crate) const NONE: Self = Self { to: u32::MAX, effects: 0, keys: [u64::MAX; 2] };

    /// Whether a jump back to `to` with these registers may be a loop's that does nothing.
    #[inline(always)]
    pub(crate) fn seen(&mut self, to: u32, effects: u32, a: u32, x: u32, y: u32) -> bool {
        let key = a as u64 | (x as u64) << 16 | (y as u64) << 32;
        if self.to != to || self.effects != effects {
            *self = Self { to, effects, keys: [key, u64::MAX] };
            return false;
        }
        if self.keys[0] == key || self.keys[1] == key {
            return true;
        }
        self.keys = [key, self.keys[0]];
        false
    }
}

/// What the instructions share. The registers seldom used are here.
struct Bus<'a> {
    code: &'a [u8],
    /// Where the code is in work RAM; far past its end for code in ROM.
    own: usize,
    /// What a byte of code read does to `at`.
    byte: u64,
    /// The address of the code's first byte.
    origin: u32,
    d: u32,
    /// The clocks a direct page off a page boundary takes, as `at` has them.
    d_idle: u64,
    s: u32,
    /// The data bank, as the address's top byte.
    dbr: u32,
    fast: &'a [u32; 2048],
    rom: &'a [u8],
    wram: &'a mut [u8; 0x20000],
    ram: &'a [u8],
    windows: &'a mut [Window; 256],
    effects: u32,
    watch: &'a mut Watch,
    /// An IRQ is there, but masked.
    irq: bool,
    /// What the instruction needs of the system first, or did last (`Access`).
    access: Option<Access>,
    /// What was read for the first instruction.
    given: Option<u32>,
    /// A Super FX is there: whether it runs changes where memory is.
    gsu: bool,
    /// Where the instructions ended: the registers, and whether in what looks like a loop that
    /// waits, whose last byte read this is.
    at: u64,
    a: u32,
    x: u32,
    y: u32,
    p: u32,
    looped: Option<u8>,
}

/// A cycle or two on the bus that aren't plain work: a register's, cartridge RAM's. An instruction
/// that only reads there stops before anything is done, and starts again with what was read
/// (`Bus::given`); one that only writes is over but for this.
#[derive(Clone, Copy)]
struct Access {
    addr: u32,
    wide: bool,
    /// What to write; else it reads, and the bus's last value is this one.
    write: Option<u32>,
    last: u8,
    /// The clocks left when it starts, as `at` has them.
    at: u64,
}

/// The registers an instruction gets. Z is whether the low 16 bits of `nz` are 0, N whether bit 15
/// or 16 is 1; `p` has the other flags.
#[derive(Clone, Copy)]
struct Regs {
    a: u32,
    x: u32,
    y: u32,
    nz: u32,
    p: u32,
}

type Op = for<'b, 'a> fn(&'b mut Bus<'a>, u64, u32, u32, u32, u32, u32, u32);

/// As a `Regs`' `nz`, N alone.
const NEGATIVE: u32 = 0x1_0000;

/// `n` clocks, as `at` has them.
const fn clocks(n: u32) -> u64 {
    (n as u64) << 32
}

/// A cycle inside the CPU, and work RAM's.
const IDLE: u64 = clocks(6);
const LOW: u64 = clocks(8);

// The addressing modes, the operand's.
const IMM: u8 = 0;
const DP: u8 = 1;
const DPX: u8 = 2;
const DPY: u8 = 3;
/// (dp)
const DPI: u8 = 4;
/// (dp,X)
const DPXI: u8 = 5;
/// (dp),Y
const DPIY: u8 = 6;
/// `[dp]`
const DPIL: u8 = 7;
/// `[dp],Y`
const DPILY: u8 = 8;
const ABS: u8 = 9;
const ABSX: u8 = 10;
const ABSY: u8 = 11;
const LONG: u8 = 12;
const LONGX: u8 = 13;
const SR: u8 = 14;
/// (sr,S),Y
const SRIY: u8 = 15;

/// How long an instruction is; `wide` is for an immediate operand of 16 bits.
const fn len(mode: u8, wide: bool) -> u64 {
    match mode {
        IMM => 2 + wide as u64,
        ABS | ABSX | ABSY => 3,
        LONG | LONGX => 4,
        _ => 2,
    }
}

/// No place in work RAM, nor `NEAR` bytes past one.
const NOWHERE: usize = 1 << 20;

impl Bus<'_> {
    /// Goes on in `bank`, if it has a window.
    #[inline(always)]
    fn enter(&mut self, bank: u8) -> bool {
        if self.origin >> 16 != bank as u32 || self.own != NOWHERE {
            return self.enter_other(bank);
        }
        true
    }

    #[inline(always)]
    fn enter_other(&mut self, bank: u8) -> bool {
        let mut window = self.windows[bank as usize];
        if window.speed == UNKNOWN {
            window = Window::find(bank, self.fast);
            self.windows[bank as usize] = window;
        }
        let from = window.rom as usize;
        // One byte short, for the code after its end to be another's to see.
        let Some(code) = self.rom.get(from..(from + window.len as usize).saturating_sub(1)) else {
            return false;
        };
        if window.speed == 0 {
            return false;
        }
        self.code = code;
        self.own = NOWHERE;
        self.byte = 1u64.wrapping_sub(clocks(window.speed as u32));
        self.origin = (bank as u32) << 16 | window.pc as u32;
        true
    }

    /// Where in the window the program counter `pc` is; at once past its end if it isn't there.
    #[inline(always)]
    fn place(&self, pc: u32) -> u32 {
        (pc & 0xFFFF).wrapping_sub(self.origin & 0xFFFF)
    }

    /// The byte or word at `addr`, and the clocks it takes.
    #[inline(always)]
    fn read<const WIDE: bool>(&self, addr: u32) -> Option<(u32, u64)> {
        let fast = self.fast[(addr >> 13 & 2047) as usize];
        let offset = addr & 0x1FFF;
        if WIDE && offset == 0x1FFF {
            return None;
        }
        let at = (fast & !0x1FFF | offset) as usize;
        let from: &[u8] = match fast & 3 {
            FAST_WRAM => &self.wram[..],
            FAST_ROM => self.rom,
            FAST_RAM => self.ram,
            _ => return None,
        };
        let v = if WIDE {
            u16::from_le_bytes(from.get(at..at + 2)?.try_into().ok()?) as u32
        } else {
            *from.get(at)? as u32
        };
        Some((v, clocks((fast >> 4 & 0xF) << WIDE as u32)))
    }

    /// Where in work RAM a write to `addr` goes, and the clocks it takes.
    #[inline(always)]
    fn slot<const WIDE: bool>(&self, addr: u32) -> Option<(usize, u64)> {
        let fast = self.fast[(addr >> 13 & 2047) as usize];
        let offset = addr & 0x1FFF;
        if fast & 3 != FAST_WRAM || WIDE && offset == 0x1FFF {
            return None;
        }
        Some(((fast & 0x1_E000 | offset) as usize, clocks((fast >> 4 & 0xF) << WIDE as u32)))
    }

    #[inline(always)]
    fn get<const WIDE: bool>(&self, at: usize) -> u32 {
        if WIDE {
            u16::from_le_bytes([self.wram[at & 0x1_FFFF], self.wram[(at + 1) & 0x1_FFFF]]) as u32
        } else {
            self.wram[at & 0x1_FFFF] as u32
        }
    }

    #[inline(always)]
    fn put<const WIDE: bool>(&mut self, at: usize, v: u32) {
        self.effects = self.effects.wrapping_add(1);
        if (at & 0x1_FFFF).wrapping_add(1).wrapping_sub(self.own) <= NEAR {
            // It may write over the code, whose copy is of no use then.
            self.code = &[];
        }
        if WIDE {
            let at = at & 0x1_FFFF;
            if let Some(to) = self.wram.get_mut(at..at + 2) {
                to.copy_from_slice(&(v as u16).to_le_bytes());
            }
        } else {
            self.wram[at & 0x1_FFFF] = v as u8;
        }
    }

    /// The word at `addr` in bank 0, of the direct page or the stack: in work RAM.
    #[inline(always)]
    fn low_word(&self, addr: u32) -> Option<u32> {
        (addr < 0x1FFF).then(|| self.get::<true>(addr as usize))
    }

    /// Pushes `N` bytes, the lowest last; `None` if the stack isn't in work RAM. The last thing
    /// that can fail, as it's done.
    #[inline(always)]
    fn push<const BYTES: u32>(&mut self, next: u64, v: u32) -> Option<()> {
        let to = self.s.wrapping_sub(BYTES - 1);
        if to >= 0x2001 - BYTES || (next as i64) < 0 {
            return None;
        }
        match BYTES {
            1 => self.put::<false>(to as usize, v),
            2 => self.put::<true>(to as usize, v),
            _ => {
                self.put::<true>(to as usize, v);
                self.put::<false>(to as usize + 2, v >> 16);
            }
        }
        self.s = to.wrapping_sub(1) & 0xFFFF;
        Some(())
    }

    /// Whether a push of `BYTES` bytes is over the byte of code at `at`, in work RAM.
    #[inline(always)]
    fn covers<const BYTES: usize>(&self, at: u64) -> bool {
        self.own != NOWHERE && (self.s as usize).wrapping_sub(self.own + at as u32 as usize) < BYTES
    }

    /// Pulls `BYTES` bytes, the lowest first, if it can and the instruction ends in time.
    #[inline(always)]
    fn pull<const BYTES: u32>(&mut self, next: u64) -> Option<u32> {
        let from = self.s + 1;
        if from >= 0x2001 - BYTES || (next as i64) < 0 {
            return None;
        }
        let v = match BYTES {
            1 => self.get::<false>(from as usize),
            2 => self.get::<true>(from as usize),
            _ => self.get::<true>(from as usize) | self.get::<false>(from as usize + 2) << 16,
        };
        self.s += BYTES;
        Some(v)
    }

    /// The operand's address, and the clocks finding it takes past reading the instruction.
    #[inline(always)]
    fn address<const MODE: u8, const WIDE_INDEX: bool, const WRITES: bool>(&self, w: u32, r: &Regs) -> Option<(u32, u64)> {
        let byte = w >> 8 & 0xFF;
        let word = w >> 8 & 0xFFFF;
        let index = |base: u32, by: u32| {
            let addr = (base + by) & 0xFF_FFFF;
            let idle = WRITES || WIDE_INDEX || (base ^ addr) & 0xFF00 != 0;
            (addr, if idle { IDLE } else { 0 })
        };
        let dp = |by: u32| (self.d + byte + by) & 0xFFFF;
        let long = |at: u32| {
            // The bank is the byte after the word.
            if at >= 0x1FFE {
                return None;
            }
            Some(self.get::<true>(at as usize) | self.get::<false>(at as usize + 2) << 16)
        };
        Some(match MODE {
            DP => (dp(0), self.d_idle),
            DPX => (dp(r.x), self.d_idle + IDLE),
            DPY => (dp(r.y), self.d_idle + IDLE),
            DPI => (self.dbr | self.low_word(dp(0))?, self.d_idle + 2 * LOW),
            DPXI => (self.dbr | self.low_word(dp(r.x))?, self.d_idle + IDLE + 2 * LOW),
            DPIY => {
                let (addr, idle) = index(self.dbr | self.low_word(dp(0))?, r.y);
                (addr, self.d_idle + 2 * LOW + idle)
            }
            DPIL => (long(dp(0))?, self.d_idle + 3 * LOW),
            DPILY => ((long(dp(0))? + r.y) & 0xFF_FFFF, self.d_idle + 3 * LOW),
            ABS => (self.dbr | word, 0),
            ABSX => index(self.dbr | word, r.x),
            ABSY => index(self.dbr | word, r.y),
            LONG => (w >> 8, 0),
            LONGX => (((w >> 8) + r.x) & 0xFF_FFFF, 0),
            SR => ((self.s + byte) & 0xFFFF, IDLE),
            _ => {
                let base = self.dbr | self.low_word((self.s + byte) & 0xFFFF)?;
                ((base + r.y) & 0xFF_FFFF, 2 * IDLE + 2 * LOW)
            }
        })
    }

    /// The operand, and `at` after an instruction that only reads it; `None` if an event falls due
    /// by then, or it has to be fetched first (`Access`).
    #[inline(always)]
    fn operand<const MODE: u8, const WIDE: bool, const WIDE_INDEX: bool>(&mut self, at: u64, w: u32, r: &Regs) -> Option<(u32, u64)> {
        let next = self.after(at, len(MODE, WIDE));
        if MODE == IMM {
            return in_time(next).map(|next| (if WIDE { w >> 8 & 0xFFFF } else { w >> 8 & 0xFF }, next));
        }
        let (addr, idle) = self.address::<MODE, WIDE_INDEX, false>(w, r)?;
        let next = next.wrapping_sub(idle);
        let (v, data) = if matches!(MODE, DP | DPX | DPY | SR) {
            // Nearly always work RAM's first page.
            if addr >= 0x2000 - WIDE as u32 {
                return self.fetch(addr, WIDE, w >> 8, next);
            }
            (self.get::<WIDE>(addr as usize), LOW << WIDE as u32)
        } else {
            match self.read::<WIDE>(addr) {
                Some(read) => read,
                None => {
                    // The last byte read is the operand's, or the pointer's.
                    let last = match MODE {
                        ABS | ABSX | ABSY => w >> 16,
                        LONG | LONGX => w >> 24,
                        DPI | DPXI => addr >> 8,
                        DPIY => addr.wrapping_sub(r.y) >> 8,
                        DPIL => addr >> 16,
                        DPILY => addr.wrapping_sub(r.y) >> 16,
                        _ => return None,
                    };
                    return self.fetch(addr, WIDE, last, next);
                }
            }
        };
        in_time(next.wrapping_sub(data)).map(|next| (v, next))
    }

    /// What was read at `addr`, for an instruction whose other cycles are over at `next`, or has it
    /// read.
    #[inline(never)]
    fn fetch(&mut self, addr: u32, wide: bool, last: u32, next: u64) -> Option<(u32, u64)> {
        if let Some(v) = self.given.take() {
            // The clocks are counted already.
            return Some((v, self.at & !0xFFFF_FFFF | next & 0xFFFF_FFFF));
        }
        // Nothing a read does may put memory there meanwhile.
        let fixed = !self.gsu || addr & 0x40_0000 == 0 && addr & 0xFFFF < 0x6000;
        if fixed && (next as i64) >= 0 && !(wide && addr & 0x1FFF == 0x1FFF) {
            self.access = Some(Access { addr, wide, write: None, last: last as u8, at: next });
        }
        None
    }

    /// Writes the operand, the last an instruction does; `at` after it.
    #[inline(always)]
    fn store<const MODE: u8, const WIDE: bool, const WIDE_INDEX: bool>(&mut self, at: u64, w: u32, r: &Regs, v: u32) -> Option<u64> {
        let next = self.after(at, len(MODE, WIDE));
        let (addr, idle) = self.address::<MODE, WIDE_INDEX, true>(w, r)?;
        let next = next.wrapping_sub(idle);
        let (to, data) = if matches!(MODE, DP | DPX | DPY | SR) {
            if addr >= 0x2000 - WIDE as u32 {
                return self.send(addr, WIDE, v, next);
            }
            (addr as usize, LOW << WIDE as u32)
        } else {
            match self.slot::<WIDE>(addr) {
                Some(slot) => slot,
                None => return self.send(addr, WIDE, v, next),
            }
        };
        let next = in_time(next.wrapping_sub(data))?;
        self.put::<WIDE>(to, v);
        Some(next)
    }

    /// Has `v` written to `addr`. No clocks are left after that, for no other instruction to run
    /// before.
    #[inline(never)]
    fn send(&mut self, addr: u32, wide: bool, v: u32, next: u64) -> Option<u64> {
        if (next as i64) < 0 || wide && addr & 0x1FFF == 0x1FFF {
            return None;
        }
        self.access = Some(Access { addr, wide, write: Some(v), last: 0, at: next });
        Some(next & 0xFFFF_FFFF)
    }

    /// Where the operand is in work RAM, for an instruction that reads it, changes it and writes it
    /// back, and `at` after that.
    #[inline(always)]
    fn target<const MODE: u8, const WIDE: bool, const WIDE_INDEX: bool>(&self, at: u64, w: u32, r: &Regs) -> Option<(usize, u64)> {
        let next = self.after(at, len(MODE, WIDE));
        let (addr, idle) = self.address::<MODE, WIDE_INDEX, true>(w, r)?;
        let (slot, data) = if matches!(MODE, DP | DPX) {
            if addr >= 0x2000 - WIDE as u32 {
                return None;
            }
            (addr as usize, LOW << WIDE as u32)
        } else {
            self.slot::<WIDE>(addr)?
        };
        in_time(next.wrapping_sub(idle + data * 2 + IDLE)).map(|next| (slot, next))
    }

    #[inline(always)]
    fn after(&self, at: u64, bytes: u64) -> u64 {
        at.wrapping_add(self.byte.wrapping_mul(bytes))
    }
}

/// `next`, if no event falls due by then.
#[inline(always)]
fn in_time(next: u64) -> Option<u64> {
    (next as i64 >= 0).then_some(next)
}

/// `v` as `nz` has it.
#[inline(always)]
fn nz<const WIDE: bool>(v: u32) -> u32 {
    if WIDE { v & 0xFFFF } else { (v & 0xFF) << 8 }
}

impl Regs {
    #[inline(always)]
    fn set_a<const WIDE: bool>(&mut self, v: u32) {
        self.a = if WIDE { v & 0xFFFF } else { self.a & 0xFF00 | v & 0xFF };
        self.nz = nz::<WIDE>(v);
    }

    #[inline(always)]
    fn negative(&self) -> bool {
        self.nz & (NEGATIVE | 0x8000) != 0
    }

    #[inline(always)]
    fn carry(&mut self, on: bool) {
        self.p = self.p & !(C as u32) | on as u32;
    }

    /// All of P.
    #[inline(always)]
    fn flags(&self) -> u32 {
        let n = if self.negative() { N } else { 0 };
        let z = if self.nz as u16 == 0 { Z } else { 0 };
        self.p & !((N | Z) as u32) | (n | z) as u32
    }

    /// Takes P back.
    #[inline(always)]
    fn set_flags(&mut self, p: u32) {
        self.p = p;
        self.nz = (p & Z as u32 == 0) as u32 | (p & N as u32) << 9;
        if p & X as u32 != 0 {
            self.x &= 0xFF;
            self.y &= 0xFF;
        }
    }

    /// Z alone, from the bits both `a` and `v` have.
    #[inline(always)]
    fn zero(&mut self, both: u32) {
        let n = if self.negative() { NEGATIVE } else { 0 };
        self.nz = n | (both != 0) as u32;
    }

    #[inline(always)]
    fn add<const WIDE: bool>(&mut self, v: u32) {
        let bits = if WIDE { 16 } else { 8 };
        let a = if WIDE { self.a } else { self.a & 0xFF };
        let sum = a + v + (self.p & C as u32);
        // The sign bit, to bit 6, V's.
        let over = (!(a ^ v) & (a ^ sum)) >> (bits - 7) & V as u32;
        self.p = self.p & !((C | V) as u32) | sum >> bits | over;
        self.set_a::<WIDE>(sum);
    }

    #[inline(always)]
    fn compare<const WIDE: bool>(&mut self, reg: u32, v: u32) {
        let reg = if WIDE { reg } else { reg & 0xFF };
        self.carry(reg >= v);
        self.nz = nz::<WIDE>(reg.wrapping_sub(v));
    }

    /// What an instruction that reads, changes and writes back does with `v`.
    #[inline(always)]
    fn change<const WIDE: bool, const WHAT: u8>(&mut self, v: u32) -> u32 {
        let top = if WIDE { 15 } else { 7 };
        let carry = self.p & C as u32;
        let v = match WHAT {
            ASL | ROL => {
                self.carry(v >> top & 1 != 0);
                v << 1 | if WHAT == ROL { carry } else { 0 }
            }
            LSR | ROR => {
                self.carry(v & 1 != 0);
                v >> 1 | if WHAT == ROR { carry << top } else { 0 }
            }
            INC => v.wrapping_add(1),
            DEC => v.wrapping_sub(1),
            _ => {
                let a = if WIDE { self.a } else { self.a & 0xFF };
                self.zero(a & v);
                return if WHAT == TSB { v | a } else { v & !a };
            }
        };
        self.nz = nz::<WIDE>(v);
        v
    }
}

// What `modify` and `accumulator` do.
const ASL: u8 = 0;
const ROL: u8 = 1;
const LSR: u8 = 2;
const ROR: u8 = 3;
const INC: u8 = 4;
const DEC: u8 = 5;
const TSB: u8 = 6;
const TRB: u8 = 7;

/// The I flag, by a name the tables can use.
const MASK: u8 = crate::cpu::I;

// When `branch` does.
const PL: u8 = 0;
const MI: u8 = 1;
const VC: u8 = 2;
const VS: u8 = 3;
const CC: u8 = 4;
const CS: u8 = 5;
const NE: u8 = 6;
const EQ: u8 = 7;
const ALWAYS: u8 = 8;

/// The next instruction, with the accumulator 16 bits `W` and the index registers 16 bits `I`.
#[inline(always)]
fn go<const W: bool, const I: bool>(b: &mut Bus, at: u64, r: Regs) {
    let pc = at as u32 as usize;
    let Some(&[w0, w1, w2, w3]) = b.code.get(pc..pc.wrapping_add(4)) else {
        return leave(b, at, 0, r.a, r.x, r.y, r.nz, r.p);
    };
    let w = u32::from_le_bytes([w0, w1, w2, w3]);
    let op = if W {
        if I { &OPS_16_16 } else { &OPS_16_8 }
    } else if I {
        &OPS_8_16
    } else {
        &OPS_8_8
    };
    op[w0 as usize](b, at, w, r.a, r.x, r.y, r.nz, r.p)
}

/// The same after an instruction that may have changed the registers' sizes.
#[inline(always)]
fn go_as_p(b: &mut Bus, at: u64, r: Regs) {
    match (r.p & M as u32 == 0, r.p & X as u32 == 0) {
        (true, true) => go::<true, true>(b, at, r),
        (true, false) => go::<true, false>(b, at, r),
        (false, true) => go::<false, true>(b, at, r),
        (false, false) => go::<false, false>(b, at, r),
    }
}

/// The end: the instruction at `at` is for `Cpu::step`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn leave(b: &mut Bus, at: u64, _w: u32, a: u32, x: u32, y: u32, nz: u32, p: u32) {
    let r = Regs { a, x, y, nz, p };
    b.at = at;
    b.a = a;
    b.x = x;
    b.y = y;
    b.p = r.flags();
}

/// Instructions as functions of `Op`'s kind. The body moves on the registers it is given and says
/// where `at` is after it, or has touched nothing and says `None`, for `Cpu::step` to do it. The
/// first two parameters are the sizes; `then` is what calls the next.
macro_rules! ops {
    ($($(#[$doc:meta])* fn $name:ident<$(const $g:ident: $t:ty),*>($b:ident, $at:ident, $w:ident, $r:ident) then $go:path $body:block)*) => {$(
        $(#[$doc])*
        #[allow(clippy::too_many_arguments)]
        fn $name<$(const $g: $t),*>(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, p: u32) {
            #[allow(unused_variables)]
            #[inline(always)]
            fn body<$(const $g: $t),*>($b: &mut Bus, $at: u64, $w: u32, $r: &mut Regs) -> Option<u64> $body
            let mut r = Regs { a, x, y, nz, p };
            match body::<$($g),*>(b, at, w, &mut r) {
                Some(next) => $go(b, next, r),
                None => leave(b, at, w, a, x, y, nz, p),
            }
        }
    )*};
}

/// An instruction of one byte and one cycle more.
macro_rules! implied {
    ($($name:ident($b:ident, $r:ident) $body:block)*) => {
        ops! {$(
            fn $name<const W: bool, const I: bool>($b, at, w, $r) then go::<W, I> {
                let next = in_time($b.after(at, 1).wrapping_sub(IDLE))?;
                $body
                Some(next)
            }
        )*}
    };
}

/// Not for here: `Cpu::step` does it.
use leave as plainly;

ops! {
    fn ora<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.set_a::<W>(r.a | v);
        Some(next)
    }

    fn and<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.set_a::<W>(r.a & v);
        Some(next)
    }

    fn eor<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.set_a::<W>(r.a ^ v);
        Some(next)
    }

    fn adc<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        if r.p & D as u32 != 0 {
            return None;
        }
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.add::<W>(v);
        Some(next)
    }

    fn sbc<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        if r.p & D as u32 != 0 {
            return None;
        }
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.add::<W>(v ^ if W { 0xFFFF } else { 0xFF });
        Some(next)
    }

    fn lda<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.set_a::<W>(v);
        Some(next)
    }

    fn cmp<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        r.compare::<W>(r.a, v);
        Some(next)
    }

    fn cpx<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, I, I>(at, w, r)?;
        r.compare::<I>(r.x, v);
        Some(next)
    }

    fn cpy<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, I, I>(at, w, r)?;
        r.compare::<I>(r.y, v);
        Some(next)
    }

    fn ldx<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, I, I>(at, w, r)?;
        r.x = v;
        r.nz = nz::<I>(v);
        Some(next)
    }

    fn ldy<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, I, I>(at, w, r)?;
        r.y = v;
        r.nz = nz::<I>(v);
        Some(next)
    }

    fn bit<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        let (v, next) = b.operand::<MODE, W, I>(at, w, r)?;
        let both = r.a & v;
        if MODE == IMM {
            r.zero(both);
        } else {
            let v = if W { v } else { v << 8 };
            r.nz = (v & 0x8000) << 1 | (both != 0) as u32;
            r.p = r.p & !(V as u32) | v >> 8 & V as u32;
        }
        Some(next)
    }

    fn sta<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        b.store::<MODE, W, I>(at, w, r, r.a)
    }

    fn stz<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        b.store::<MODE, W, I>(at, w, r, 0)
    }

    fn stx<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        b.store::<MODE, I, I>(at, w, r, r.x)
    }

    fn sty<const W: bool, const I: bool, const MODE: u8>(b, at, w, r) then go::<W, I> {
        b.store::<MODE, I, I>(at, w, r, r.y)
    }

    /// Reads, changes and writes back memory.
    fn modify<const W: bool, const I: bool, const MODE: u8, const WHAT: u8>(b, at, w, r) then go::<W, I> {
        let (to, next) = b.target::<MODE, W, I>(at, w, r)?;
        let v = b.get::<W>(to);
        let v = r.change::<W, WHAT>(v);
        b.put::<W>(to, v);
        Some(next)
    }

    fn accumulator<const W: bool, const I: bool, const WHAT: u8>(b, at, w, r) then go::<W, I> {
        let next = in_time(b.after(at, 1).wrapping_sub(IDLE))?;
        let v = r.change::<W, WHAT>(if W { r.a } else { r.a & 0xFF });
        r.set_a::<W>(v);
        Some(next)
    }

    fn flag<const W: bool, const I: bool, const FLAG: u8, const ON: bool>(b, at, w, r) then go::<W, I> {
        // The IRQ would come in now.
        if FLAG == MASK && !ON && b.irq {
            return None;
        }
        let next = in_time(b.after(at, 1).wrapping_sub(IDLE))?;
        r.p = if ON { r.p | FLAG as u32 } else { r.p & !(FLAG as u32) };
        Some(next)
    }

    /// Changes any of the flags.
    fn rep<const W: bool, const I: bool>(b, at, w, r) then go_as_p {
        let next = in_time(b.after(at, 2).wrapping_sub(IDLE))?;
        let p = r.flags() & !(w >> 8 & 0xFF);
        if b.irq && p & MASK as u32 == 0 {
            return None;
        }
        r.set_flags(p);
        Some(next)
    }

    fn sep<const W: bool, const I: bool>(b, at, w, r) then go_as_p {
        let next = in_time(b.after(at, 2).wrapping_sub(IDLE))?;
        r.set_flags(r.flags() | w >> 8 & 0xFF);
        Some(next)
    }

    fn plp<const W: bool, const I: bool>(b, at, w, r) then go_as_p {
        if b.irq {
            return None;
        }
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + LOW);
        let p = b.pull::<1>(next)?;
        r.set_flags(p);
        Some(next)
    }

    fn xba<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = in_time(b.after(at, 1).wrapping_sub(2 * IDLE))?;
        r.a = (r.a as u16).swap_bytes() as u32;
        r.nz = nz::<false>(r.a);
        Some(next)
    }

    fn pha<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + (LOW << W as u32));
        if W { b.push::<2>(next, r.a)? } else { b.push::<1>(next, r.a)? };
        Some(next)
    }

    fn phx<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + (LOW << I as u32));
        if I { b.push::<2>(next, r.x)? } else { b.push::<1>(next, r.x)? };
        Some(next)
    }

    fn phy<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + (LOW << I as u32));
        if I { b.push::<2>(next, r.y)? } else { b.push::<1>(next, r.y)? };
        Some(next)
    }

    fn php<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + LOW);
        b.push::<1>(next, r.flags())?;
        Some(next)
    }

    fn phb<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + LOW);
        b.push::<1>(next, b.dbr >> 16)?;
        Some(next)
    }

    fn phk<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + LOW);
        b.push::<1>(next, b.origin >> 16)?;
        Some(next)
    }

    fn phd<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(IDLE + 2 * LOW);
        b.push::<2>(next, b.d)?;
        Some(next)
    }

    fn pla<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + (LOW << W as u32));
        let v = if W { b.pull::<2>(next)? } else { b.pull::<1>(next)? };
        r.set_a::<W>(v);
        Some(next)
    }

    fn plx<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + (LOW << I as u32));
        r.x = if I { b.pull::<2>(next)? } else { b.pull::<1>(next)? };
        r.nz = nz::<I>(r.x);
        Some(next)
    }

    fn ply<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + (LOW << I as u32));
        r.y = if I { b.pull::<2>(next)? } else { b.pull::<1>(next)? };
        r.nz = nz::<I>(r.y);
        Some(next)
    }

    fn plb<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + LOW);
        let v = b.pull::<1>(next)?;
        b.dbr = v << 16;
        r.nz = nz::<false>(v);
        Some(next)
    }

    fn pld<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(2 * IDLE + 2 * LOW);
        let v = b.pull::<2>(next)?;
        b.set_d(v);
        r.nz = v;
        Some(next)
    }

    fn pea<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 3).wrapping_sub(2 * LOW);
        b.push::<2>(next, w >> 8)?;
        Some(next)
    }

    fn pei<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 2).wrapping_sub(b.d_idle + 4 * LOW);
        let v = b.low_word((b.d + (w >> 8 & 0xFF)) & 0xFFFF)?;
        b.push::<2>(next, v)?;
        Some(next)
    }

    fn per<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 3).wrapping_sub(IDLE + 2 * LOW);
        b.push::<2>(next, b.origin.wrapping_add(at as u32 + 3 + (w >> 8 & 0xFFFF)))?;
        Some(next)
    }

    // Jumps and calls. One to where no window is, is not for here.

    fn jml<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = in_time(b.after(at, 4))?;
        b.jump_to(next, w >> 8)
    }

    fn jmp_indirect<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let (pc, read) = b.read::<true>(w >> 8 & 0xFFFF)?;
        let next = in_time(b.after(at, 3).wrapping_sub(read))?;
        b.jump(next, pc)
    }

    fn jmp_table<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let entry = b.origin & 0xFF_0000 | ((w >> 8) + r.x) & 0xFFFF;
        let (pc, read) = b.read::<true>(entry)?;
        let next = in_time(b.after(at, 3).wrapping_sub(IDLE + read))?;
        b.jump(next, pc)
    }

    fn jsr<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 3).wrapping_sub(IDLE + 2 * LOW);
        let to = b.jump(next, w >> 8)?;
        b.push::<2>(next, b.origin.wrapping_add(at as u32 + 2))?;
        Some(to)
    }

    fn jsr_table<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let entry = b.origin & 0xFF_0000 | ((w >> 8) + r.x) & 0xFFFF;
        // The call's own push could change an entry in RAM first.
        if b.fast[(entry >> 13) as usize] & 3 != FAST_ROM || b.covers::<2>(at + 2) {
            return None;
        }
        let (pc, read) = b.read::<true>(entry)?;
        let next = b.after(at, 3).wrapping_sub(IDLE + 2 * LOW + read);
        let to = b.jump(next, pc)?;
        b.push::<2>(next, b.origin.wrapping_add(at as u32 + 2))?;
        Some(to)
    }

    fn jsl<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 4).wrapping_sub(IDLE + 3 * LOW);
        let back = b.origin & 0xFF_0000 | b.origin.wrapping_add(at as u32 + 3) & 0xFFFF;
        // It could change the bank it goes to, too, which is read after.
        if !b.leads(w >> 8) || b.covers::<3>(at + 3) {
            return None;
        }
        b.push::<3>(next, back)?;
        b.jump_to(next, w >> 8)
    }

    fn rts<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = b.after(at, 1).wrapping_sub(3 * IDLE + 2 * LOW);
        let to = b.jump(next, b.low_word(b.s + 1)? + 1)?;
        b.pull::<2>(next)?;
        Some(to)
    }

    fn rtl<const W: bool, const I: bool>(b, at, w, r) then go::<W, I> {
        let next = in_time(b.after(at, 1).wrapping_sub(2 * IDLE + 3 * LOW))?;
        if b.s >= 0x1FFD {
            return None;
        }
        let s = b.s as usize + 1;
        let to = b.get::<false>(s + 2) << 16 | (b.get::<true>(s) + 1) & 0xFFFF;
        let next = b.jump_to(next, to)?;
        b.s += 3;
        Some(next)
    }
}

implied! {
    nop(b, r) {}
    inx(b, r) { r.set_x::<I>(r.x.wrapping_add(1)); }
    iny(b, r) { r.set_y::<I>(r.y.wrapping_add(1)); }
    dex(b, r) { r.set_x::<I>(r.x.wrapping_sub(1)); }
    dey(b, r) { r.set_y::<I>(r.y.wrapping_sub(1)); }
    tax(b, r) { r.set_x::<I>(r.a); }
    tay(b, r) { r.set_y::<I>(r.a); }
    tsx(b, r) { r.set_x::<I>(b.s); }
    txy(b, r) { r.set_y::<I>(r.x); }
    tyx(b, r) { r.set_x::<I>(r.y); }
    txa(b, r) { r.set_a::<W>(r.x); }
    tya(b, r) { r.set_a::<W>(r.y); }
    txs(b, r) { b.s = r.x; }
    tcs(b, r) { b.s = r.a; }
    tsc(b, r) { r.a = b.s; r.nz = b.s; }
    tcd(b, r) { b.set_d(r.a); r.nz = r.a; }
    tdc(b, r) { r.a = b.d; r.nz = b.d; }
}

impl Regs {
    #[inline(always)]
    fn set_x<const WIDE: bool>(&mut self, v: u32) {
        self.x = v & if WIDE { 0xFFFF } else { 0xFF };
        self.nz = nz::<WIDE>(v);
    }

    #[inline(always)]
    fn set_y<const WIDE: bool>(&mut self, v: u32) {
        self.y = v & if WIDE { 0xFFFF } else { 0xFF };
        self.nz = nz::<WIDE>(v);
    }
}

impl Bus<'_> {
    #[inline(always)]
    fn set_d(&mut self, d: u32) {
        self.d = d;
        self.d_idle = if d & 0xFF != 0 { IDLE } else { 0 };
    }

    /// `at` with the program counter moved to `pc` in the bank, if the window has it.
    #[inline(always)]
    fn jump(&self, at: u64, pc: u32) -> Option<u64> {
        let to = self.place(pc);
        ((to as usize) < self.code.len()).then_some(at & !0xFFFF_FFFF | to as u64)
    }

    /// The same to `addr` in any bank.
    #[inline(always)]
    fn jump_to(&mut self, at: u64, addr: u32) -> Option<u64> {
        if !self.leads(addr) || !self.enter((addr >> 16) as u8) {
            return None;
        }
        self.jump(at, addr)
    }

    /// Whether `addr` is in its bank's window.
    #[inline(always)]
    fn leads(&mut self, addr: u32) -> bool {
        let bank = (addr >> 16) as usize & 0xFF;
        if self.windows[bank].speed == UNKNOWN {
            self.windows[bank] = Window::find(bank as u8, self.fast);
        }
        let window = &self.windows[bank];
        window.speed != 0 && (addr & 0xFFFF).wrapping_sub(window.pc as u32) < window.len - 1
    }
}

/// Goes on at `to` in the window, a jump from `from`: at once back in a loop that may only wait,
/// the end, for `Snes::run_frame` to look at it. `last` is the last byte read.
#[inline(always)]
fn land<const W: bool, const I: bool>(b: &mut Bus, at: u64, from: u64, r: Regs, last: u32) {
    if at as u32 <= from as u32 {
        let to = b.origin.wrapping_add(at as u32);
        if b.watch.seen(to, b.effects, r.a, r.x, r.y) {
            b.looped = Some(last as u8);
            return leave(b, at, 0, r.a, r.x, r.y, r.nz, r.p);
        }
    }
    go::<W, I>(b, at, r)
}

#[allow(clippy::too_many_arguments)]
fn branch<const W: bool, const I: bool, const WHEN: u8>(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, p: u32) {
    let r = Regs { a, x, y, nz, p };
    let taken = match WHEN {
        PL => !r.negative(),
        MI => r.negative(),
        VC => p & V as u32 == 0,
        VS => p & V as u32 != 0,
        CC => p & C as u32 == 0,
        CS => p & C as u32 != 0,
        NE => nz as u16 != 0,
        EQ => nz as u16 == 0,
        _ => true,
    };
    let mut next = b.after(at, 2);
    if !taken {
        if (next as i64) < 0 {
            return leave(b, at, w, a, x, y, nz, p);
        }
        return go::<W, I>(b, next, r);
    }
    next = next.wrapping_sub(IDLE);
    let to = (next as u32).wrapping_add((w >> 8) as i8 as u32);
    if (next as i64) < 0 || to as usize >= b.code.len() {
        return leave(b, at, w, a, x, y, nz, p);
    }
    land::<W, I>(b, next & !0xFFFF_FFFF | to as u64, at, r, w >> 8)
}

#[allow(clippy::too_many_arguments)]
fn jmp<const W: bool, const I: bool>(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, p: u32) {
    let next = b.after(at, 3);
    match b.jump(next, w >> 8) {
        Some(to) if to as i64 >= 0 => land::<W, I>(b, to, at, Regs { a, x, y, nz, p }, w >> 16),
        _ => leave(b, at, w, a, x, y, nz, p),
    }
}

#[allow(clippy::too_many_arguments)]
fn brl<const W: bool, const I: bool>(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, p: u32) {
    let next = b.after(at, 3).wrapping_sub(IDLE);
    let to = b.origin.wrapping_add(next as u32).wrapping_add(w >> 8);
    match b.jump(next, to) {
        Some(to) if to as i64 >= 0 => land::<W, I>(b, to, at, Regs { a, x, y, nz, p }, w >> 16),
        _ => leave(b, at, w, a, x, y, nz, p),
    }
}

/// Every opcode's function, with the sizes `W` and `I`.
const fn table<const W: bool, const I: bool>() -> [Op; 256] {
    #[rustfmt::skip]
    let ops: [Op; 256] = [
        plainly, ora::<W, I, DPXI>, plainly, ora::<W, I, SR>, // 00
        modify::<W, I, DP, TSB>, ora::<W, I, DP>, modify::<W, I, DP, ASL>, ora::<W, I, DPIL>,
        php::<W, I>, ora::<W, I, IMM>, accumulator::<W, I, ASL>, phd::<W, I>,
        modify::<W, I, ABS, TSB>, ora::<W, I, ABS>, modify::<W, I, ABS, ASL>, ora::<W, I, LONG>,
        branch::<W, I, PL>, ora::<W, I, DPIY>, ora::<W, I, DPI>, ora::<W, I, SRIY>, // 10
        modify::<W, I, DP, TRB>, ora::<W, I, DPX>, modify::<W, I, DPX, ASL>, ora::<W, I, DPILY>,
        flag::<W, I, C, false>, ora::<W, I, ABSY>, accumulator::<W, I, INC>, tcs::<W, I>,
        modify::<W, I, ABS, TRB>, ora::<W, I, ABSX>, modify::<W, I, ABSX, ASL>, ora::<W, I, LONGX>,
        jsr::<W, I>, and::<W, I, DPXI>, jsl::<W, I>, and::<W, I, SR>, // 20
        bit::<W, I, DP>, and::<W, I, DP>, modify::<W, I, DP, ROL>, and::<W, I, DPIL>,
        plp::<W, I>, and::<W, I, IMM>, accumulator::<W, I, ROL>, pld::<W, I>,
        bit::<W, I, ABS>, and::<W, I, ABS>, modify::<W, I, ABS, ROL>, and::<W, I, LONG>,
        branch::<W, I, MI>, and::<W, I, DPIY>, and::<W, I, DPI>, and::<W, I, SRIY>, // 30
        bit::<W, I, DPX>, and::<W, I, DPX>, modify::<W, I, DPX, ROL>, and::<W, I, DPILY>,
        flag::<W, I, C, true>, and::<W, I, ABSY>, accumulator::<W, I, DEC>, tsc::<W, I>,
        bit::<W, I, ABSX>, and::<W, I, ABSX>, modify::<W, I, ABSX, ROL>, and::<W, I, LONGX>,
        plainly, eor::<W, I, DPXI>, plainly, eor::<W, I, SR>, // 40
        plainly, eor::<W, I, DP>, modify::<W, I, DP, LSR>, eor::<W, I, DPIL>,
        pha::<W, I>, eor::<W, I, IMM>, accumulator::<W, I, LSR>, phk::<W, I>,
        jmp::<W, I>, eor::<W, I, ABS>, modify::<W, I, ABS, LSR>, eor::<W, I, LONG>,
        branch::<W, I, VC>, eor::<W, I, DPIY>, eor::<W, I, DPI>, eor::<W, I, SRIY>, // 50
        plainly, eor::<W, I, DPX>, modify::<W, I, DPX, LSR>, eor::<W, I, DPILY>,
        flag::<W, I, MASK, false>, eor::<W, I, ABSY>, phy::<W, I>, tcd::<W, I>,
        jml::<W, I>, eor::<W, I, ABSX>, modify::<W, I, ABSX, LSR>, eor::<W, I, LONGX>,
        rts::<W, I>, adc::<W, I, DPXI>, per::<W, I>, adc::<W, I, SR>, // 60
        stz::<W, I, DP>, adc::<W, I, DP>, modify::<W, I, DP, ROR>, adc::<W, I, DPIL>,
        pla::<W, I>, adc::<W, I, IMM>, accumulator::<W, I, ROR>, rtl::<W, I>,
        jmp_indirect::<W, I>, adc::<W, I, ABS>, modify::<W, I, ABS, ROR>, adc::<W, I, LONG>,
        branch::<W, I, VS>, adc::<W, I, DPIY>, adc::<W, I, DPI>, adc::<W, I, SRIY>, // 70
        stz::<W, I, DPX>, adc::<W, I, DPX>, modify::<W, I, DPX, ROR>, adc::<W, I, DPILY>,
        flag::<W, I, MASK, true>, adc::<W, I, ABSY>, ply::<W, I>, tdc::<W, I>,
        jmp_table::<W, I>, adc::<W, I, ABSX>, modify::<W, I, ABSX, ROR>, adc::<W, I, LONGX>,
        branch::<W, I, ALWAYS>, sta::<W, I, DPXI>, brl::<W, I>, sta::<W, I, SR>, // 80
        sty::<W, I, DP>, sta::<W, I, DP>, stx::<W, I, DP>, sta::<W, I, DPIL>,
        dey::<W, I>, bit::<W, I, IMM>, txa::<W, I>, phb::<W, I>,
        sty::<W, I, ABS>, sta::<W, I, ABS>, stx::<W, I, ABS>, sta::<W, I, LONG>,
        branch::<W, I, CC>, sta::<W, I, DPIY>, sta::<W, I, DPI>, sta::<W, I, SRIY>, // 90
        sty::<W, I, DPX>, sta::<W, I, DPX>, stx::<W, I, DPY>, sta::<W, I, DPILY>,
        tya::<W, I>, sta::<W, I, ABSY>, txs::<W, I>, txy::<W, I>,
        stz::<W, I, ABS>, sta::<W, I, ABSX>, stz::<W, I, ABSX>, sta::<W, I, LONGX>,
        ldy::<W, I, IMM>, lda::<W, I, DPXI>, ldx::<W, I, IMM>, lda::<W, I, SR>, // A0
        ldy::<W, I, DP>, lda::<W, I, DP>, ldx::<W, I, DP>, lda::<W, I, DPIL>,
        tay::<W, I>, lda::<W, I, IMM>, tax::<W, I>, plb::<W, I>,
        ldy::<W, I, ABS>, lda::<W, I, ABS>, ldx::<W, I, ABS>, lda::<W, I, LONG>,
        branch::<W, I, CS>, lda::<W, I, DPIY>, lda::<W, I, DPI>, lda::<W, I, SRIY>, // B0
        ldy::<W, I, DPX>, lda::<W, I, DPX>, ldx::<W, I, DPY>, lda::<W, I, DPILY>,
        flag::<W, I, V, false>, lda::<W, I, ABSY>, tsx::<W, I>, tyx::<W, I>,
        ldy::<W, I, ABSX>, lda::<W, I, ABSX>, ldx::<W, I, ABSY>, lda::<W, I, LONGX>,
        cpy::<W, I, IMM>, cmp::<W, I, DPXI>, rep::<W, I>, cmp::<W, I, SR>, // C0
        cpy::<W, I, DP>, cmp::<W, I, DP>, modify::<W, I, DP, DEC>, cmp::<W, I, DPIL>,
        iny::<W, I>, cmp::<W, I, IMM>, dex::<W, I>, plainly,
        cpy::<W, I, ABS>, cmp::<W, I, ABS>, modify::<W, I, ABS, DEC>, cmp::<W, I, LONG>,
        branch::<W, I, NE>, cmp::<W, I, DPIY>, cmp::<W, I, DPI>, cmp::<W, I, SRIY>, // D0
        pei::<W, I>, cmp::<W, I, DPX>, modify::<W, I, DPX, DEC>, cmp::<W, I, DPILY>,
        flag::<W, I, D, false>, cmp::<W, I, ABSY>, phx::<W, I>, plainly,
        plainly, cmp::<W, I, ABSX>, modify::<W, I, ABSX, DEC>, cmp::<W, I, LONGX>,
        cpx::<W, I, IMM>, sbc::<W, I, DPXI>, sep::<W, I>, sbc::<W, I, SR>, // E0
        cpx::<W, I, DP>, sbc::<W, I, DP>, modify::<W, I, DP, INC>, sbc::<W, I, DPIL>,
        inx::<W, I>, sbc::<W, I, IMM>, nop::<W, I>, xba::<W, I>,
        cpx::<W, I, ABS>, sbc::<W, I, ABS>, modify::<W, I, ABS, INC>, sbc::<W, I, LONG>,
        branch::<W, I, EQ>, sbc::<W, I, DPIY>, sbc::<W, I, DPI>, sbc::<W, I, SRIY>, // F0
        pea::<W, I>, sbc::<W, I, DPX>, modify::<W, I, DPX, INC>, sbc::<W, I, DPILY>,
        flag::<W, I, D, true>, sbc::<W, I, ABSY>, plx::<W, I>, plainly,
        jsr_table::<W, I>, sbc::<W, I, ABSX>, modify::<W, I, ABSX, INC>, sbc::<W, I, LONGX>,
    ];
    ops
}

static OPS_16_16: [Op; 256] = table::<true, true>();
static OPS_16_8: [Op; 256] = table::<true, false>();
static OPS_8_16: [Op; 256] = table::<false, true>();
static OPS_8_8: [Op; 256] = table::<false, false>();

/// Runs what instructions it can. Whether it stopped at a jump back that may be a waiting loop's
/// (`Watch::seen`).
#[inline]
pub(crate) fn run(cpu: &mut Cpu, system: &mut System, watch: &mut Watch) -> bool {
    let masked = cpu.p & I != 0 && !cpu.sei_delay;
    if cpu.e || cpu.waiting || cpu.stopped || !system.plain(masked) {
        return false;
    }
    let left = (system.plain_until() - 1).saturating_sub(system.clock);
    // Nothing takes less.
    if left < 12 {
        return false;
    }
    run_plain(cpu, system, watch, left)
}

/// Moves what bytes of a block it can before the next event, if the CPU is at a block move, in any
/// memory. Whether it moved any.
pub(crate) fn block(cpu: &mut Cpu, system: &mut System) -> bool {
    let pc = |n: u32| (cpu.pbr as u32) << 16 | (cpu.pc as u32 + n) & 0xFFFF;
    let step = match system.peek(pc(0)) {
        Some(0x54) => 1u16,
        Some(0x44) => u16::MAX,
        _ => return false,
    };
    let masked = cpu.p & I != 0 && !cpu.sei_delay;
    let (Some(dst), Some(src)) = (system.peek(pc(1)), system.peek(pc(2))) else {
        return false;
    };
    if cpu.waiting || cpu.stopped || !system.plain(masked) {
        return false;
    }
    let index = if cpu.p & X != 0 { 0xFF } else { 0xFFFF };
    let fetch: u64 = (0..3).map(|n| system.speed(pc(n)) as u64).sum();
    let maps = system.maps;
    let mut moved = false;
    loop {
        let from = (src as u32) << 16 | cpu.x as u32;
        let to = (dst as u32) << 16 | cpu.y as u32;
        // It may write over itself.
        let own = (0..3).any(|n| system.place(pc(n)) == system.place(to));
        let time = fetch + system.speed(from) as u64 + system.speed(to) as u64 + 2 * 6;
        let until = if system.memory(from) && system.is_ram(to) { system.plain_until() } else { system.horizon };
        if own || system.clock + time >= until {
            break;
        }
        moved = true;
        // As many as may go at once: within the pages and the registers, and before the horizon.
        let left = |at: u32, size: u32| if step == 1 { size - at % size } else { at % size + 1 };
        let n = left(from, 0x2000)
            .min(left(to, 0x2000))
            .min(left(cpu.x as u32, index as u32 + 1))
            .min(left(cpu.y as u32, index as u32 + 1))
            .min(cpu.a as u32 + 1)
            .min(((until - 1 - system.clock) / time) as u32);
        if n > 1 && (0..3).all(|n| system.page(pc(n)) != system.page(to)) && system.copy(from, to, n, step == 1, fetch, time) {
            let by = step.wrapping_mul(n as u16);
            cpu.x = cpu.x.wrapping_add(by) & index;
            cpu.y = cpu.y.wrapping_add(by) & index;
            cpu.a = cpu.a.wrapping_sub(n as u16);
            system.pass_events();
            if cpu.a == 0xFFFF {
                cpu.pc = cpu.pc.wrapping_add(3);
                break;
            }
            continue;
        }
        if let (Some(v), true) = (system.peek(from), system.is_ram(to)) {
            // The write is before the last two cycles, inside the CPU.
            system.clock += time - 2 * 6;
            system.store(to, v);
            system.clock += 2 * 6;
            system.pass_events();
        } else {
            system.clock += fetch;
            let v = system.access(from, false, None, src).unwrap_or(0);
            system.access(to, false, Some(v), 0);
            system.idle();
            system.idle();
        }
        cpu.x = cpu.x.wrapping_add(step) & index;
        cpu.y = cpu.y.wrapping_add(step) & index;
        cpu.a = cpu.a.wrapping_sub(1);
        if cpu.a == 0xFFFF {
            cpu.pc = cpu.pc.wrapping_add(3);
            break;
        }
        // It may have written what the time of an access goes by.
        if !system.plain(cpu.p & I != 0) || system.frame_done || system.maps != maps {
            break;
        }
    }
    if moved {
        cpu.dbr = dst;
        (cpu.cli_delay, cpu.sei_delay) = (false, false);
    }
    moved
}

fn run_plain(cpu: &mut Cpu, system: &mut System, watch: &mut Watch, left: u64) -> bool {
    let irq = system.irq_seen;
    if !irq {
        // With no IRQ to be late for, they say nothing; the next `Cpu::step` would clear them.
        (cpu.cli_delay, cpu.sei_delay) = (false, false);
    }
    // When no clocks are left.
    let mut end = system.clock + left;
    let mut given = None;
    loop {
        // Where in work RAM the code around the CPU is, and from which address on.
        let pc = (cpu.pbr as u32) << 16 | cpu.pc as u32;
        let page = system.fast[(pc >> 13) as usize];
        let near = (page & 3 == FAST_WRAM).then(|| {
            let from = (pc as usize & 0x1FFF).saturating_sub(BEFORE).min(0x2000 - NEAR);
            let own = (page & 0x1_E000) as usize | from;
            system.near.copy_from_slice(&system.wram[own..own + NEAR]);
            (own, pc & !0x1FFF | from as u32)
        });
        let mut b = Bus {
            code: &[],
            own: NOWHERE,
            byte: 0,
            // No bank's.
            origin: u32::MAX,
            d: 0,
            d_idle: 0,
            s: cpu.s as u32,
            dbr: (cpu.dbr as u32) << 16,
            fast: &system.fast,
            rom: &system.cart.rom,
            wram: &mut system.wram,
            ram: &system.cart.ram,
            windows: &mut system.windows,
            effects: system.effects,
            watch,
            irq: system.irq_seen,
            access: None,
            given,
            gsu: system.cart.chips.gsu.is_some(),
            at: 0,
            a: 0,
            x: 0,
            y: 0,
            p: 0,
            looped: None,
        };
        b.set_d(cpu.d as u32);
        if let Some((own, origin)) = near {
            // One byte short at the page's end, as a window is.
            let len = NEAR - (own & 0x1FFF == 0x2000 - NEAR) as usize;
            (b.code, b.own, b.origin) = (&system.near[..len], own, origin);
            b.byte = 1u64.wrapping_sub(clocks(page >> 4 & 0xF));
        } else if !b.enter(cpu.pbr) {
            return false;
        }
        let at = (end - system.clock) << 32 | b.place(cpu.pc as u32) as u64;
        b.at = at;
        let mut r = Regs { a: cpu.a as u32, x: cpu.x as u32, y: cpu.y as u32, nz: 0, p: 0 };
        r.set_flags(cpu.p as u32);
        go_as_p(&mut b, at, r);

        let (at, looped, effects, access) = (b.at, b.looped, b.effects, b.access);
        cpu.a = b.a as u16;
        cpu.x = b.x as u16;
        cpu.y = b.y as u16;
        cpu.p = b.p as u8;
        cpu.s = b.s as u16;
        cpu.d = b.d as u16;
        cpu.dbr = (b.dbr >> 16) as u8;
        cpu.pbr = (b.origin >> 16) as u8;
        cpu.pc = b.origin.wrapping_add(at as u32) as u16;
        system.effects = effects;
        let Some(access) = access else {
            system.clock = end - (at >> 32);
            system.pass_events();
            if let Some(last) = looped {
                system.read_last(last);
            }
            return looped.is_some();
        };
        system.clock = end - (access.at >> 32);
        if access.write.is_none() && system.cheats_soon() {
            // Its pointer may be another after the read.
            system.clock = end - (at >> 32);
            system.pass_events();
            return false;
        }
        system.pass_events();
        system.only_asked = access.addr & 0x40_FFFF == 0x3030 && system.only_asks(cpu);
        given = system.access(access.addr, access.wide, access.write, access.last);
        system.only_asked = false;
        let masked = cpu.p & I != 0;
        let goes_on = system.plain(masked) && !system.frame_done;
        if !goes_on && given.is_none() {
            return false;
        }
        // An instruction that has been given its operand ends in any case, and no other runs.
        end = if goes_on { system.clock.max(system.plain_until() - 1) } else { system.clock };
    }
}
