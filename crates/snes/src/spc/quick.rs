//! The SPC700's quick way, as `crate::quick` is the main CPU's: a function an instruction, each
//! calling the next one's, between two of the things that `Spc::step` has to see to: the timers and
//! the DSP's registers, RAM the DSP reads or its echo writes, the boot ROM, the time running out.
//! An instruction that comes to one of those is left alone before any of it is done.

use super::{C, H, I, N, P, Spc, V, Z};
use crate::apu::dsp::Dsp;
use crate::quick::Watch;

/// What the SPC700 can reach here, and what it mustn't.
pub(crate) struct Around<'a> {
    pub ram: &'a mut [u8; 0x10000],
    pub from_cpu: &'a [u8; 4],
    pub to_cpu: &'a mut [u8; 4],
    /// Counts their changes, and whether such a write is to be left alone (`Apu::ahead`).
    pub changes: &'a mut u32,
    pub hold: bool,
    pub dsp_addr: &'a mut u8,
    /// Counts the writes.
    pub effects: &'a mut u32,
    /// The RAM the echo may write to: where from and how far.
    pub echo: (u16, u16),
    /// The pages the DSP may read or write, not 0: not for writes.
    pub pages: &'a [u8; 0x100],
    pub watch: &'a mut Watch,
    /// For what the DSP may read or write in a page.
    pub dsp: &'a Dsp,
}

/// The last cycles of an instruction that comes to a register of the DSP or a timer: they are for
/// `Apu::run_quick`. What it reads it gets in a second run (`Bus::given`).
#[derive(Clone, Copy)]
pub(crate) struct Access {
    pub addr: u16,
    /// What it writes, and whether it reads the place first.
    pub write: Option<(u8, bool)>,
    /// What it writes to the next place then.
    pub second: Option<u8>,
    /// The instruction's cycles, for the second run, and its bytes.
    cycles: u32,
    w: u32,
}

/// What the instructions share.
struct Bus<'a> {
    around: Around<'a>,
    /// Where code may be run from, and how far.
    from: u32,
    span: u32,
    sp: u32,
    /// Where they ended: the registers, and whether at a jump back that may be a waiting loop's.
    at: u64,
    a: u32,
    x: u32,
    y: u32,
    psw: u32,
    looped: bool,
    /// And `at` after the instruction with it.
    access: Option<Access>,
    end: u64,
    given: Option<u32>,
}

/// The registers an instruction gets. Z is whether the low 8 bits of `nz` are 0, N whether bit 7
/// or 8 is 1; `psw` has the other flags.
#[derive(Clone, Copy)]
struct Regs {
    a: u32,
    x: u32,
    y: u32,
    nz: u32,
    psw: u32,
}

type Op = for<'b, 'a> fn(&'b mut Bus<'a>, u64, u32, u32, u32, u32, u32, u32);

// Registers, by a name the tables can use.
const A: u8 = 0;
const X: u8 = 1;
const Y: u8 = 2;
const PSW: u8 = 3;

// The addressing modes.
const IMM: u8 = 0;
const DP: u8 = 1;
const DPX: u8 = 2;
const DPY: u8 = 3;
const ABS: u8 = 4;
const ABSX: u8 = 5;
const ABSY: u8 = 6;
/// (X)
const AT_X: u8 = 7;
/// [dp+X]
const DPXI: u8 = 8;
/// `[dp]+Y`
const DPIY: u8 = 9;

/// How long an instruction that reads its operand so is, and the cycles it takes.
const fn read_time(mode: u8) -> (u32, u32) {
    match mode {
        IMM => (2, 2),
        DP => (2, 3),
        DPX | DPY => (2, 4),
        ABS => (3, 4),
        ABSX | ABSY => (3, 5),
        AT_X => (1, 3),
        _ => (2, 6),
    }
}

// What `alu` does.
const OR: u8 = 0;
const AND: u8 = 1;
const EOR: u8 = 2;
const CMP: u8 = 3;
const ADC: u8 = 4;
const SBC: u8 = 5;

// What `modify` does.
const ASL: u8 = 0;
const ROL: u8 = 1;
const LSR: u8 = 2;
const ROR: u8 = 3;
const DEC: u8 = 4;
const INC: u8 = 5;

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

/// `at` after an instruction of `len` bytes and `cycles`, if there is time for it.
#[inline(always)]
fn after(at: u64, len: u32, cycles: u32) -> Option<u64> {
    let next = (at + len as u64).wrapping_sub((cycles as u64) << 32);
    (next as i64 >= 0).then_some(next)
}

/// `at` with the program counter moved to `pc`.
#[inline(always)]
fn jump(at: u64, pc: u32) -> u64 {
    at & !0xFFFF_FFFF | (pc & 0xFFFF) as u64
}

impl Bus<'_> {
    #[inline(always)]
    fn read(&self, addr: u32) -> Option<u32> {
        let addr = addr as u16;
        if addr.wrapping_sub(0xF0) < 0x10 {
            return match addr {
                0xF2 => Some(*self.around.dsp_addr as u32),
                0xF4..=0xF7 => Some(self.around.from_cpu[addr as usize & 3] as u32),
                _ => None,
            };
        }
        if addr.wrapping_sub(self.around.echo.0) < self.around.echo.1 || addr >= 0xFFC0 {
            return None;
        }
        Some(self.around.ram[addr as usize] as u32)
    }

    /// Whether a write to `addr` in RAM is nothing to the DSP.
    #[inline(always)]
    fn open(&self, addr: u32) -> bool {
        self.around.pages[addr as usize >> 8 & 0xFF] == 0 || self.unread(addr as u16)
    }

    /// The same for an address in a page of the DSP's.
    #[inline(never)]
    fn unread(&self, addr: u16) -> bool {
        addr.wrapping_sub(self.around.echo.0) >= self.around.echo.1 && !self.around.dsp.reads(addr, self.around.ram)
    }

    #[inline(always)]
    fn put(&mut self, addr: u32, v: u32) {
        *self.around.effects = self.around.effects.wrapping_add(1);
        self.around.ram[addr as u16 as usize] = v as u8;
    }

    /// Writes, if it can: the ports and the DSP's address are in reach too, and other registers by
    /// `Access`. The last thing of an instruction, whose end `next` is; `reads` says that it reads
    /// the place in the cycle before. `at` after it: with no cycles left for others after an
    /// `Access`.
    #[inline(always)]
    fn write(&mut self, addr: u32, v: u32, next: u64, reads: bool) -> Option<u64> {
        if (addr as u16).wrapping_sub(0xF0) < 0x10 {
            return self.write_register(addr as u16, v, next, reads);
        }
        if !self.open(addr) {
            return None;
        }
        self.put(addr, v);
        Some(next)
    }

    #[inline(never)]
    fn write_register(&mut self, addr: u16, v: u32, next: u64, reads: bool) -> Option<u64> {
        match addr {
            0xF2 | 0xF4..=0xF7 if !self.open(addr as u32) => return None,
            0xF2 => *self.around.dsp_addr = v as u8,
            0xF4..=0xF7 => {
                let port = &mut self.around.to_cpu[addr as usize & 3];
                if *port != v as u8 {
                    if self.around.hold {
                        return None;
                    }
                    *port = v as u8;
                    *self.around.changes = self.around.changes.wrapping_add(1);
                }
            }
            0xF3 | 0xF8..=0xFF => {
                self.access = Some(Access { addr, write: Some((v as u8, reads)), second: None, cycles: 0, w: 0 });
                self.end = next;
                return Some(next & 0xFFFF_FFFF);
            }
            _ => return None,
        }
        self.put(addr as u32, v);
        Some(next)
    }

    /// What is in RAM at `addr`, for an instruction that writes it back.
    #[inline(always)]
    fn cell(&self, addr: u32) -> Option<u32> {
        if (addr as u16).wrapping_sub(0xF0) < 0x10 || !self.open(addr) {
            return None;
        }
        self.read(addr)
    }

    /// The word in the direct page.
    #[inline(always)]
    fn word(&self, r: &Regs, d: u32) -> Option<u32> {
        Some(self.read(r.dp(d))? | self.read(r.dp(d + 1))? << 8)
    }

    #[inline(always)]
    fn address<const MODE: u8>(&self, w: u32, r: &Regs) -> Option<u32> {
        let d = w >> 8 & 0xFF;
        let addr = w >> 8 & 0xFFFF;
        Some(match MODE {
            DP => r.dp(d),
            DPX => r.dp(d + r.x),
            DPY => r.dp(d + r.y),
            ABS => addr,
            ABSX => (addr + r.x) & 0xFFFF,
            ABSY => (addr + r.y) & 0xFFFF,
            AT_X => r.dp(r.x),
            DPXI => self.word(r, d + r.x)?,
            _ => (self.word(r, d)? + r.y) & 0xFFFF,
        })
    }

    /// The operand, and `at` after an instruction that only reads it.
    #[inline(always)]
    fn operand<const MODE: u8>(&mut self, at: u64, w: u32, r: &Regs) -> Option<(u32, u64)> {
        let (len, cycles) = read_time(MODE);
        let next = after(at, len, cycles)?;
        if MODE == IMM {
            return Some((w >> 8 & 0xFF, next));
        }
        let addr = self.address::<MODE>(w, r)?;
        match self.read(addr) {
            Some(v) => Some((v, next)),
            None if matches!(MODE, DP | ABS) => self.fetch(addr as u16, w, cycles, next),
            None => None,
        }
    }

    /// What was read at `addr` in the last cycle of an instruction, or has it read.
    #[inline(never)]
    fn fetch(&mut self, addr: u16, w: u32, cycles: u32, next: u64) -> Option<(u32, u64)> {
        if let Some(v) = self.given.take() {
            return Some((v, next));
        }
        if matches!(addr, 0xF3 | 0xF8..=0xFF) {
            self.access = Some(Access { addr, write: None, second: None, cycles, w });
            self.end = next;
        }
        None
    }

    #[inline(always)]
    fn push(&mut self, v: u32) {
        self.put(0x100 | self.sp, v);
        self.sp = self.sp.wrapping_sub(1) & 0xFF;
    }

    #[inline(always)]
    fn pull(&mut self) -> Option<u32> {
        let sp = (self.sp + 1) & 0xFF;
        let v = self.read(0x100 | sp)?;
        self.sp = sp;
        Some(v)
    }
}

impl Regs {
    #[inline(always)]
    fn dp(&self, d: u32) -> u32 {
        (self.psw & P as u32) << 3 | d & 0xFF
    }

    #[inline(always)]
    fn get<const REG: u8>(&self) -> u32 {
        match REG {
            A => self.a,
            X => self.x,
            Y => self.y,
            _ => self.flags(),
        }
    }

    #[inline(always)]
    fn set<const REG: u8>(&mut self, v: u32) {
        match REG {
            A => self.a = v,
            X => self.x = v,
            Y => self.y = v,
            _ => self.set_flags(v),
        }
    }

    #[inline(always)]
    fn ya(&self) -> u32 {
        self.y << 8 | self.a
    }

    #[inline(always)]
    fn set_ya(&mut self, v: u32) {
        self.a = v & 0xFF;
        self.y = v >> 8 & 0xFF;
    }

    /// N and Z of 16 bits.
    #[inline(always)]
    fn nz_word(&mut self, v: u32) {
        self.nz = (v as u16 != 0) as u32 | (v >> 15 & 1) << 8;
    }

    #[inline(always)]
    fn negative(&self) -> bool {
        self.nz & 0x180 != 0
    }

    #[inline(always)]
    fn flags(&self) -> u32 {
        let n = if self.negative() { N } else { 0 };
        let z = if self.nz as u8 == 0 { Z } else { 0 };
        self.psw & !((N | Z) as u32) | (n | z) as u32
    }

    #[inline(always)]
    fn set_flags(&mut self, v: u32) {
        self.psw = v;
        self.nz = (v & Z as u32 == 0) as u32 | (v & N as u32) << 1;
    }

    #[inline(always)]
    fn carry(&mut self, on: u32) {
        self.psw = self.psw & !(C as u32) | on;
    }

    #[inline(always)]
    fn alu<const WHAT: u8>(&mut self, a: u32, v: u32) -> u32 {
        let r = match WHAT {
            OR => a | v,
            AND => a & v,
            EOR => a ^ v,
            CMP => {
                self.carry((a >= v) as u32);
                self.nz = a.wrapping_sub(v) & 0xFF;
                return a;
            }
            _ => {
                let v = if WHAT == SBC { v ^ 0xFF } else { v };
                let r = a + v + (self.psw & C as u32);
                let half = (a ^ v ^ r) >> 1 & H as u32;
                let over = (!(a ^ v) & (a ^ r)) >> 1 & V as u32;
                self.psw = self.psw & !((C | H | V) as u32) | r >> 8 | half | over;
                r & 0xFF
            }
        };
        self.nz = r;
        r
    }

    #[inline(always)]
    fn change<const WHAT: u8>(&mut self, v: u32) -> u32 {
        let carry = self.psw & C as u32;
        let r = match WHAT {
            ASL | ROL => {
                self.carry(v >> 7);
                v << 1 | if WHAT == ROL { carry } else { 0 }
            }
            LSR | ROR => {
                self.carry(v & 1);
                v >> 1 | if WHAT == ROR { carry << 7 } else { 0 }
            }
            DEC => v.wrapping_sub(1),
            _ => v + 1,
        } & 0xFF;
        self.nz = r;
        r
    }
}

/// The next instruction.
#[inline(always)]
fn go(b: &mut Bus, at: u64, r: Regs) {
    let pc = at as u32;
    let bytes = b.around.ram.get(pc as usize..pc as usize + 4);
    let Some(&[w0, w1, w2, w3]) = bytes.filter(|_| pc.wrapping_sub(b.from) < b.span) else {
        return leave(b, at, 0, r.a, r.x, r.y, r.nz, r.psw);
    };
    let w = u32::from_le_bytes([w0, w1, w2, w3]);
    OPS[w0 as usize](b, at, w, r.a, r.x, r.y, r.nz, r.psw)
}

/// The end: the instruction at `at` is for `Spc::step`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn leave(b: &mut Bus, at: u64, _w: u32, a: u32, x: u32, y: u32, nz: u32, psw: u32) {
    let r = Regs { a, x, y, nz, psw };
    b.at = at;
    b.a = a;
    b.x = x;
    b.y = y;
    b.psw = r.flags();
}

/// Goes on at `to`, a jump taken from `from`: at once back in a loop that may only wait, the end.
#[inline(always)]
fn land(b: &mut Bus, at: u64, from: u64, r: Regs) {
    if (at as u32) < from as u32 && b.around.watch.seen(at as u32, *b.around.effects, r.a, r.x, r.y) {
        b.looped = true;
        return leave(b, at, 0, r.a, r.x, r.y, r.nz, r.psw);
    }
    go(b, at, r)
}

/// Instructions as functions of `Op`'s kind. The body moves on the registers it is given and says
/// where `at` is after it, or has touched nothing and says `None`, for `Spc::step` to do it.
macro_rules! ops {
    ($($(#[$doc:meta])* fn $name:ident$(<$(const $g:ident: $t:ty),*>)?($b:ident, $at:ident, $w:ident, $r:ident) $body:block)*) => {$(
        $(#[$doc])*
        #[allow(clippy::too_many_arguments)]
        fn $name$(<$(const $g: $t),*>)?(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, psw: u32) {
            #[allow(unused_variables)]
            #[inline(always)]
            fn body$(<$(const $g: $t),*>)?($b: &mut Bus, $at: u64, $w: u32, $r: &mut Regs) -> Option<u64> $body
            let mut r = Regs { a, x, y, nz, psw };
            match body$(::<$($g),*>)?(b, at, w, &mut r) {
                Some(next) => go(b, next, r),
                None => leave(b, at, w, a, x, y, nz, psw),
            }
        }
    )*};
}

/// The same for branches: the body says where `at` is after it, taken or not, and whether it is.
macro_rules! branches {
    ($($(#[$doc:meta])* fn $name:ident$(<$(const $g:ident: $t:ty),*>)?($b:ident, $at:ident, $w:ident, $r:ident) $body:block)*) => {$(
        $(#[$doc])*
        #[allow(clippy::too_many_arguments)]
        fn $name$(<$(const $g: $t),*>)?(b: &mut Bus, at: u64, w: u32, a: u32, x: u32, y: u32, nz: u32, psw: u32) {
            #[allow(unused_variables)]
            #[inline(always)]
            fn body$(<$(const $g: $t),*>)?($b: &mut Bus, $at: u64, $w: u32, $r: &mut Regs) -> Option<(u64, bool)> $body
            let mut r = Regs { a, x, y, nz, psw };
            match body$(::<$($g),*>)?(b, at, w, &mut r) {
                Some((next, false)) => go(b, next, r),
                Some((next, true)) => land(b, next, at, r),
                None => leave(b, at, w, a, x, y, nz, psw),
            }
        }
    )*};
}

/// Where a branch of `len` bytes whose offset is `offset` goes on: 2 more cycles if it is taken.
#[inline(always)]
fn branch_to(at: u64, len: u32, cycles: u32, offset: u32, taken: bool) -> Option<(u64, bool)> {
    let next = after(at, len, cycles + 2 * taken as u32)?;
    let next = if taken { jump(next, (next as u32).wrapping_add(offset as i8 as u32)) } else { next };
    Some((next, taken))
}

/// Not for here: `Spc::step` does it.
use leave as plainly;

ops! {
    fn alu<const WHAT: u8, const MODE: u8>(b, at, w, r) {
        let (v, next) = b.operand::<MODE>(at, w, r)?;
        r.a = r.alu::<WHAT>(r.a, v);
        Some(next)
    }

    /// dp, #imm
    fn alu_immediate<const WHAT: u8>(b, at, w, r) {
        let next = after(at, 3, 5)?;
        let addr = r.dp(w >> 16);
        if WHAT == CMP {
            let m = b.read(addr)?;
            r.alu::<CMP>(m, w >> 8 & 0xFF);
        } else {
            let m = b.cell(addr)?;
            let v = r.alu::<WHAT>(m, w >> 8 & 0xFF);
            b.put(addr, v);
        }
        Some(next)
    }

    /// dp, dp
    fn alu_direct<const WHAT: u8>(b, at, w, r) {
        let next = after(at, 3, 6)?;
        let v = b.read(r.dp(w >> 8))?;
        let addr = r.dp(w >> 16);
        if WHAT == CMP {
            let m = b.read(addr)?;
            r.alu::<CMP>(m, v);
        } else {
            let m = b.cell(addr)?;
            let v = r.alu::<WHAT>(m, v);
            b.put(addr, v);
        }
        Some(next)
    }

    fn compare<const REG: u8, const MODE: u8>(b, at, w, r) {
        let (v, next) = b.operand::<MODE>(at, w, r)?;
        r.alu::<CMP>(r.get::<REG>(), v);
        Some(next)
    }

    fn modify<const WHAT: u8, const MODE: u8>(b, at, w, r) {
        let (len, cycles) = read_time(MODE);
        let next = after(at, len, cycles + 1)?;
        let addr = b.address::<MODE>(w, r)?;
        let v = b.cell(addr)?;
        let v = r.change::<WHAT>(v);
        b.put(addr, v);
        Some(next)
    }

    fn accumulator<const WHAT: u8>(b, at, w, r) {
        let next = after(at, 1, 2)?;
        r.a = r.change::<WHAT>(r.a);
        Some(next)
    }

    fn load<const REG: u8, const MODE: u8>(b, at, w, r) {
        let (v, next) = b.operand::<MODE>(at, w, r)?;
        r.set::<REG>(v);
        r.nz = v;
        Some(next)
    }

    /// Reads the place first.
    fn store<const REG: u8, const MODE: u8>(b, at, w, r) {
        let (len, cycles) = read_time(MODE);
        let next = after(at, len, cycles + 1)?;
        let addr = b.address::<MODE>(w, r)?;
        b.write(addr, r.get::<REG>(), next, true)
    }

    /// A, (X)+
    fn load_on(b, at, w, r) {
        let next = after(at, 1, 4)?;
        r.a = b.read(r.dp(r.x))?;
        r.x = (r.x + 1) & 0xFF;
        r.nz = r.a;
        Some(next)
    }

    /// (X)+, A
    fn store_on(b, at, w, r) {
        let next = after(at, 1, 4)?;
        let addr = r.dp(r.x);
        if addr.wrapping_sub(0xF0) < 0x10 {
            return None;
        }
        let next = b.write(addr, r.a, next, false)?;
        r.x = (r.x + 1) & 0xFF;
        Some(next)
    }

    fn store_immediate(b, at, w, r) {
        let next = after(at, 3, 5)?;
        b.write(r.dp(w >> 16), w >> 8, next, true)
    }

    fn move_direct(b, at, w, r) {
        let next = after(at, 3, 5)?;
        let v = b.read(r.dp(w >> 8))?;
        b.write(r.dp(w >> 16), v, next, false)
    }

    fn nop(b, at, w, r) {
        after(at, 1, 2)
    }

    fn dec_x(b, at, w, r) {
        r.x = r.change::<DEC>(r.x);
        after(at, 1, 2)
    }

    fn inc_x(b, at, w, r) {
        r.x = r.change::<INC>(r.x);
        after(at, 1, 2)
    }

    fn dec_y(b, at, w, r) {
        r.y = r.change::<DEC>(r.y);
        after(at, 1, 2)
    }

    fn inc_y(b, at, w, r) {
        r.y = r.change::<INC>(r.y);
        after(at, 1, 2)
    }

    fn a_x(b, at, w, r) {
        r.a = r.x;
        r.nz = r.a;
        after(at, 1, 2)
    }

    fn a_y(b, at, w, r) {
        r.a = r.y;
        r.nz = r.a;
        after(at, 1, 2)
    }

    fn x_a(b, at, w, r) {
        r.x = r.a;
        r.nz = r.a;
        after(at, 1, 2)
    }

    fn y_a(b, at, w, r) {
        r.y = r.a;
        r.nz = r.a;
        after(at, 1, 2)
    }

    fn x_sp(b, at, w, r) {
        r.x = b.sp;
        r.nz = r.x;
        after(at, 1, 2)
    }

    fn sp_x(b, at, w, r) {
        let next = after(at, 1, 2)?;
        b.sp = r.x;
        Some(next)
    }

    fn flags<const KEEP: u8, const SET: u8, const CYCLES: u32>(b, at, w, r) {
        r.psw = r.psw & KEEP as u32 | SET as u32;
        after(at, 1, CYCLES)
    }

    fn notc(b, at, w, r) {
        r.psw ^= C as u32;
        after(at, 1, 3)
    }

    /// INCW and DECW.
    fn step_word<const BY: u32>(b, at, w, r) {
        let next = after(at, 2, 6)?;
        let (lo, hi) = (r.dp(w >> 8), r.dp((w >> 8) + 1));
        let v = ((b.cell(lo)? | b.cell(hi)? << 8) + BY) & 0xFFFF;
        b.put(lo, v);
        b.put(hi, v >> 8);
        r.nz_word(v);
        Some(next)
    }

    fn cmpw(b, at, w, r) {
        let next = after(at, 2, 4)?;
        let v = b.word(r, w >> 8)?;
        let ya = r.ya();
        r.carry((ya >= v) as u32);
        r.nz_word(ya.wrapping_sub(v));
        Some(next)
    }

    /// ADDW and SUBW.
    fn add_word<const SUBTRACT: bool>(b, at, w, r) {
        let next = after(at, 2, 5)?;
        let v = b.word(r, w >> 8)? ^ if SUBTRACT { 0xFFFF } else { 0 };
        let ya = r.ya();
        let sum = ya + v + SUBTRACT as u32;
        let half = (ya ^ v ^ sum) >> 9 & H as u32;
        let over = (!(ya ^ v) & (ya ^ sum)) >> 9 & V as u32;
        r.psw = r.psw & !((C | H | V) as u32) | sum >> 16 | half | over;
        r.set_ya(sum);
        r.nz_word(sum);
        Some(next)
    }

    fn movw_load(b, at, w, r) {
        let next = after(at, 2, 5)?;
        let v = b.word(r, w >> 8)?;
        r.set_ya(v);
        r.nz_word(v);
        Some(next)
    }

    fn movw_store(b, at, w, r) {
        let next = after(at, 2, 5)?;
        let (lo, hi) = (r.dp(w >> 8), r.dp((w >> 8) + 1));
        // One of them may be to a register that isn't for here.
        let within = |addr: u32| b.open(addr) && ((addr as u16).wrapping_sub(0xF0) >= 0x10 || matches!(addr, 0xF2 | 0xF4..=0xF7));
        if (lo, hi) == (0xF2, 0xF3) {
            // The DSP's address and what goes there.
            b.write(hi, r.y, next, true)?;
            b.access = b.access.map(|access| Access { addr: 0xF2, write: Some((r.a as u8, true)), second: Some(r.y as u8), ..access });
            return Some(next & 0xFFFF_FFFF);
        }
        if !within(lo) || !within(hi) {
            return None;
        }
        b.write(lo, r.a, next, false)?;
        b.write(hi, r.y, next, false)
    }

    fn mul(b, at, w, r) {
        let next = after(at, 1, 9)?;
        r.set_ya(r.y * r.a);
        r.nz = r.y;
        Some(next)
    }

    fn xcn(b, at, w, r) {
        r.a = (r.a as u8).rotate_left(4) as u32;
        r.nz = r.a;
        after(at, 1, 5)
    }

    fn set_bit<const BIT: u32, const ON: bool>(b, at, w, r) {
        let next = after(at, 2, 4)?;
        let addr = r.dp(w >> 8);
        let v = b.cell(addr)?;
        b.put(addr, if ON { v | 1 << BIT } else { v & !(1 << BIT) });
        Some(next)
    }

    /// Carry from a bit of memory.
    fn mov1(b, at, w, r) {
        let next = after(at, 3, 4)?;
        let v = b.read(w >> 8 & 0x1FFF)?;
        r.carry(v >> (w >> 21 & 7) & 1);
        Some(next)
    }

    fn push<const REG: u8>(b, at, w, r) {
        let next = after(at, 1, 4)?;
        if !b.open(0x100 | b.sp) {
            return None;
        }
        b.push(r.get::<REG>());
        Some(next)
    }

    fn pop<const REG: u8>(b, at, w, r) {
        let next = after(at, 1, 4)?;
        let v = b.pull()?;
        r.set::<REG>(v);
        Some(next)
    }

    fn jmp_table(b, at, w, r) {
        let next = after(at, 3, 6)?;
        let entry = (w >> 8) + r.x;
        Some(jump(next, b.read(entry)? | b.read(entry + 1)? << 8))
    }

    fn call(b, at, w, r) {
        let next = after(at, 3, 8)?;
        if !b.open(0x100 | b.sp) || !b.open(0x100 | b.sp.wrapping_sub(1) & 0xFF) {
            return None;
        }
        b.push(next as u32 >> 8);
        b.push(next as u32);
        Some(jump(next, w >> 8))
    }

    fn ret(b, at, w, r) {
        let next = after(at, 1, 5)?;
        let sp = b.sp;
        let pc = b.read(0x100 | (sp + 1) & 0xFF)? | b.read(0x100 | (sp + 2) & 0xFF)? << 8;
        b.sp = (sp + 2) & 0xFF;
        Some(jump(next, pc))
    }
}

branches! {
    fn branch<const WHEN: u8>(b, at, w, r) {
        let taken = match WHEN {
            PL => !r.negative(),
            MI => r.negative(),
            VC => r.psw & V as u32 == 0,
            VS => r.psw & V as u32 != 0,
            CC => r.psw & C as u32 == 0,
            CS => r.psw & C as u32 != 0,
            NE => r.nz as u8 != 0,
            EQ => r.nz as u8 == 0,
            _ => true,
        };
        branch_to(at, 2, 2, w >> 8, taken)
    }

    fn branch_bit<const BIT: u32, const ON: bool>(b, at, w, r) {
        let v = b.read(r.dp(w >> 8))?;
        branch_to(at, 3, 5, w >> 16, (v >> BIT & 1 != 0) == ON)
    }

    fn cbne<const MODE: u8>(b, at, w, r) {
        let v = b.read(b.address::<MODE>(w, r)?)?;
        branch_to(at, 3, if MODE == DP { 5 } else { 6 }, w >> 16, v != r.a)
    }

    fn dbnz_direct(b, at, w, r) {
        let addr = r.dp(w >> 8);
        if addr == at as u32 + 2 & 0xFFFF {
            // Its own offset, read after the write.
            return None;
        }
        let v = b.cell(addr)?.wrapping_sub(1) & 0xFF;
        let next = branch_to(at, 3, 5, w >> 16, v != 0)?;
        b.put(addr, v);
        Some(next)
    }

    fn dbnz_y(b, at, w, r) {
        r.y = r.y.wrapping_sub(1) & 0xFF;
        branch_to(at, 2, 4, w >> 8, r.y != 0)
    }

    fn jmp(b, at, w, r) {
        Some((jump(after(at, 3, 3)?, w >> 8), true))
    }
}

/// Every opcode's function.
#[rustfmt::skip]
static OPS: [Op; 256] = [
    nop, plainly, set_bit::<0, true>, branch_bit::<0, true>, alu::<OR, DP>, alu::<OR, ABS>, alu::<OR, AT_X>, alu::<OR, DPXI>, // 00
    alu::<OR, IMM>, alu_direct::<OR>, plainly, modify::<ASL, DP>, modify::<ASL, ABS>, push::<PSW>, plainly, plainly,
    branch::<PL>, plainly, set_bit::<0, false>, branch_bit::<0, false>, alu::<OR, DPX>, alu::<OR, ABSX>, alu::<OR, ABSY>, alu::<OR, DPIY>, // 10
    alu_immediate::<OR>, plainly, step_word::<0xFFFF>, modify::<ASL, DPX>, accumulator::<ASL>, dec_x, compare::<X, ABS>, jmp_table,
    flags::<{ !P }, 0, 2>, plainly, set_bit::<1, true>, branch_bit::<1, true>, alu::<AND, DP>, alu::<AND, ABS>, alu::<AND, AT_X>, alu::<AND, DPXI>, // 20
    alu::<AND, IMM>, alu_direct::<AND>, plainly, modify::<ROL, DP>, modify::<ROL, ABS>, push::<A>, cbne::<DP>, branch::<ALWAYS>,
    branch::<MI>, plainly, set_bit::<1, false>, branch_bit::<1, false>, alu::<AND, DPX>, alu::<AND, ABSX>, alu::<AND, ABSY>, alu::<AND, DPIY>, // 30
    alu_immediate::<AND>, plainly, step_word::<1>, modify::<ROL, DPX>, accumulator::<ROL>, inc_x, compare::<X, DP>, call,
    flags::<0xFF, P, 2>, plainly, set_bit::<2, true>, branch_bit::<2, true>, alu::<EOR, DP>, alu::<EOR, ABS>, alu::<EOR, AT_X>, alu::<EOR, DPXI>, // 40
    alu::<EOR, IMM>, alu_direct::<EOR>, plainly, modify::<LSR, DP>, modify::<LSR, ABS>, push::<X>, plainly, plainly,
    branch::<VC>, plainly, set_bit::<2, false>, branch_bit::<2, false>, alu::<EOR, DPX>, alu::<EOR, ABSX>, alu::<EOR, ABSY>, alu::<EOR, DPIY>, // 50
    alu_immediate::<EOR>, plainly, cmpw, modify::<LSR, DPX>, accumulator::<LSR>, x_a, compare::<Y, ABS>, jmp,
    flags::<{ !C }, 0, 2>, plainly, set_bit::<3, true>, branch_bit::<3, true>, alu::<CMP, DP>, alu::<CMP, ABS>, alu::<CMP, AT_X>, alu::<CMP, DPXI>, // 60
    alu::<CMP, IMM>, alu_direct::<CMP>, plainly, modify::<ROR, DP>, modify::<ROR, ABS>, push::<Y>, dbnz_direct, ret,
    branch::<VS>, plainly, set_bit::<3, false>, branch_bit::<3, false>, alu::<CMP, DPX>, alu::<CMP, ABSX>, alu::<CMP, ABSY>, alu::<CMP, DPIY>, // 70
    alu_immediate::<CMP>, plainly, add_word::<false>, modify::<ROR, DPX>, accumulator::<ROR>, a_x, compare::<Y, DP>, plainly,
    flags::<0xFF, C, 2>, plainly, set_bit::<4, true>, branch_bit::<4, true>, alu::<ADC, DP>, alu::<ADC, ABS>, alu::<ADC, AT_X>, alu::<ADC, DPXI>, // 80
    alu::<ADC, IMM>, alu_direct::<ADC>, plainly, modify::<DEC, DP>, modify::<DEC, ABS>, load::<Y, IMM>, pop::<PSW>, store_immediate,
    branch::<CC>, plainly, set_bit::<4, false>, branch_bit::<4, false>, alu::<ADC, DPX>, alu::<ADC, ABSX>, alu::<ADC, ABSY>, alu::<ADC, DPIY>, // 90
    alu_immediate::<ADC>, plainly, add_word::<true>, modify::<DEC, DPX>, accumulator::<DEC>, x_sp, plainly, xcn,
    flags::<0xFF, I, 3>, plainly, set_bit::<5, true>, branch_bit::<5, true>, alu::<SBC, DP>, alu::<SBC, ABS>, alu::<SBC, AT_X>, alu::<SBC, DPXI>, // A0
    alu::<SBC, IMM>, alu_direct::<SBC>, mov1, modify::<INC, DP>, modify::<INC, ABS>, compare::<Y, IMM>, pop::<A>, store_on,
    branch::<CS>, plainly, set_bit::<5, false>, branch_bit::<5, false>, alu::<SBC, DPX>, alu::<SBC, ABSX>, alu::<SBC, ABSY>, alu::<SBC, DPIY>, // B0
    alu_immediate::<SBC>, plainly, movw_load, modify::<INC, DPX>, accumulator::<INC>, sp_x, plainly, load_on,
    flags::<{ !I }, 0, 3>, plainly, set_bit::<6, true>, branch_bit::<6, true>, store::<A, DP>, store::<A, ABS>, store::<A, AT_X>, store::<A, DPXI>, // C0
    compare::<X, IMM>, store::<X, ABS>, plainly, store::<Y, DP>, store::<Y, ABS>, load::<X, IMM>, pop::<X>, mul,
    branch::<NE>, plainly, set_bit::<6, false>, branch_bit::<6, false>, store::<A, DPX>, store::<A, ABSX>, store::<A, ABSY>, store::<A, DPIY>, // D0
    store::<X, DP>, store::<X, DPY>, movw_store, store::<Y, DPX>, dec_y, a_y, cbne::<DPX>, plainly,
    flags::<{ !(V | H) }, 0, 2>, plainly, set_bit::<7, true>, branch_bit::<7, true>, load::<A, DP>, load::<A, ABS>, load::<A, AT_X>, load::<A, DPXI>, // E0
    load::<A, IMM>, load::<X, ABS>, plainly, load::<Y, DP>, load::<Y, ABS>, notc, pop::<Y>, plainly,
    branch::<EQ>, plainly, set_bit::<7, false>, branch_bit::<7, false>, load::<A, DPX>, load::<A, ABSX>, load::<A, ABSY>, load::<A, DPIY>, // F0
    load::<X, DP>, load::<X, DPY>, move_direct, load::<Y, DPX>, inc_y, y_a, dbnz_y, plainly,
];

/// Runs what instructions it can in `left` cycles. The cycles run, whether it stopped at a jump back
/// that may be a waiting loop's (`Watch::seen`), and what the last instruction needs to end: with
/// one that reads, `again` runs it with what it read.
pub(crate) fn run(spc: &mut Spc, around: Around, left: u32, again: Option<(Access, u8)>) -> (u32, bool, Option<Access>) {
    // The code may be anywhere but in the first page, with its registers, and what the echo
    // writes, and not at the boot ROM.
    let (from, len) = (around.echo.0 as u32, around.echo.1 as u32);
    let end = from + len;
    let pc = spc.pc as u32;
    let mut span = 0x100..0xFFC0;
    if len != 0 {
        if pc < from {
            span = span.start.max(end.saturating_sub(0x10000))..span.end.min(from);
        } else if pc >= end {
            span.start = span.start.max(end);
        } else {
            span = 0..0;
        }
    }
    // Four bytes are read at once.
    span.end = span.end.saturating_sub(3);
    if !span.contains(&pc) {
        span = 0..0;
        if again.is_none() {
            return (0, false, None);
        }
    }
    let mut b = Bus {
        around,
        from: span.start,
        span: span.end - span.start,
        sp: spc.sp as u32,
        at: 0,
        a: 0,
        x: 0,
        y: 0,
        psw: 0,
        looped: false,
        access: None,
        end: 0,
        given: again.map(|(_, v)| v as u32),
    };
    let mut r = Regs { a: spc.a as u32, x: spc.x as u32, y: spc.y as u32, nz: 0, psw: 0 };
    r.set_flags(spc.psw as u32);
    if let Some((Access { w, cycles, .. }, _)) = again {
        // Its cycles are over: it gets them on top.
        let at = ((left + cycles) as u64) << 32 | pc as u64;
        OPS[w as usize & 0xFF](&mut b, at, w, r.a, r.x, r.y, r.nz, r.psw);
    } else {
        go(&mut b, (left as u64) << 32 | pc as u64, r);
    }
    spc.a = b.a as u8;
    spc.x = b.x as u8;
    spc.y = b.y as u8;
    spc.sp = b.sp as u8;
    spc.psw = b.psw as u8;
    spc.pc = b.at as u16;
    let ran = match b.access {
        // Up to the cycles it needs.
        Some(access) => left - (b.end >> 32) as u32 - access.cycles_left(),
        None => left - (b.at >> 32) as u32,
    };
    (ran, b.looped, b.access)
}

impl Access {
    /// How many cycles it takes.
    fn cycles_left(&self) -> u32 {
        1 + self.write.is_some_and(|(_, reads)| reads) as u32 + self.second.is_some() as u32
    }
}
