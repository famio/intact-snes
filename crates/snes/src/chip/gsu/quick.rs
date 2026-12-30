//! The Super FX's quick way, as `crate::quick` is the main CPU's: a function an instruction, each
//! calling the next one's, with the flags, the prefixes and the pipeline in their arguments. All
//! but STOP is done here, to the clock as `Gsu::step` does it.

use super::{ALT1, ALT2, B, CY, Gsu, Mem, OV, S, Z};

/// What the instructions share.
struct Bus<'a, 'm> {
    g: &'a mut Gsu,
    mem: Mem<'m>,
    /// The sizes of ROM and RAM, powers of two, less 1.
    rom: u32,
    ram: u32,
    /// Master clocks a chip cycle takes, and a byte of ROM or RAM, as `State::at` has them.
    cycle: i64,
    byte: i64,
    /// The bits that differ in what was written to RAM.
    changed: u32,
    /// The pixel cache's row, y above x, or `NO_ROW`, and where it is in RAM.
    row: u32,
    row_at: u32,
    /// Bits a pixel.
    bpp: u32,
    /// Where they ended.
    end: State,
}

const NO_ROW: u32 = 0x1_0000;

/// What the instructions hand on.
#[derive(Clone, Copy)]
struct State {
    /// The program counter in the low 16 bits, and the master clocks left to run from bit 32 on.
    /// Not with the pipeline: the code is read by this, and must not wait for what was read last.
    at: i64,
    pipe: u32,
    /// The prefixes, 0 without any: 1 and the ALTs in the low 3 bits, B, and the registers.
    pre: u32,
    /// Z is whether the low 16 bits are 0, S whether bit 15 or 16 is 1.
    nz: u32,
    /// `CARRY` and `OVER`.
    cv: u32,
    /// `Gsu::jumped`; only for the end.
    jumped: bool,
}

const CARRY: u32 = 1;
const OVER: u32 = 2;

const WITH: u32 = 8;
const SOURCE: u32 = 4;
const TARGET: u32 = 8;

/// `at`, then the opcode and the byte after it, `pre`, `nz` and `cv`.
type Op = for<'b, 'a, 'm> fn(&'b mut Bus<'a, 'm>, i64, u32, u32, u32, u32);

impl Bus<'_, '_> {
    #[inline(always)]
    fn r(&self, n: u32) -> u32 {
        self.g.r[n as usize & 15] as u32
    }

    #[inline(always)]
    fn at(&self, addr: u32) -> u32 {
        ((self.g.rambr as u32 & 1) << 16 | addr & 0xFFFF) & self.ram
    }

    #[inline(always)]
    fn byte(&self, addr: u32) -> u32 {
        self.mem.ram[self.at(addr) as usize] as u32
    }

    /// The two bytes at an even place in RAM.
    #[inline(always)]
    fn pair(&self, at: usize) -> u32 {
        let pair: [u8; 2] = self.mem.ram[at..at + 2].try_into().unwrap_or_default();
        u16::from_le_bytes(pair) as u32
    }

    #[inline(always)]
    fn put_pair(&mut self, at: usize, v: u32) {
        let old = self.pair(at);
        self.changed |= old ^ v;
        self.mem.log.note(at, old as u16);
        self.mem.ram[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes());
    }

    #[inline(always)]
    fn word(&self, addr: u32) -> u32 {
        let v = self.pair((self.at(addr) & !1) as usize);
        // An odd address has the bytes the other way round.
        if addr & 1 != 0 { (v as u16).swap_bytes() as u32 } else { v }
    }

    #[inline(always)]
    fn put_word(&mut self, addr: u32, v: u32) {
        let v = if addr & 1 != 0 { (v as u16).swap_bytes() as u32 } else { v & 0xFFFF };
        self.put_pair((self.at(addr) & !1) as usize, v);
    }

    #[inline(always)]
    fn put_byte(&mut self, addr: u32, v: u32) {
        let at = self.at(addr);
        let pair = self.pair(at as usize & !1);
        let shift = (at & 1) * 8;
        self.put_pair(at as usize & !1, pair & !(0xFF << shift) | (v & 0xFF) << shift);
    }

    #[inline(always)]
    fn rom(&self, bank: u8, addr: u32) -> u32 {
        let offset = if bank & 0x40 == 0 {
            (bank as u32 & 0x3F) << 15 | addr & 0x7FFF
        } else {
            (bank as u32 & 0x1F) << 16 | addr & 0xFFFF
        };
        self.mem.rom[(offset & self.rom) as usize] as u32
    }

    #[inline(never)]
    fn fetch_far(&mut self, at: i64) -> (u32, i64) {
        self.fetch(at)
    }

    /// The code byte at `pc`, and `at` after it.
    #[inline(always)]
    fn fetch(&mut self, at: i64) -> (u32, i64) {
        let pc = at as u16 as u32;
        let near = (pc as u16).wrapping_sub(self.g.cbr) < 0x200;
        if near && self.g.cached[pc as usize & 0x1FF] {
            return (self.g.cache[pc as usize & 0x1FF] as u32, at - self.cycle);
        }
        let v = if self.g.pbr >= 0x70 {
            self.mem.ram[(((self.g.pbr as u32 & 1) << 16 | pc) & self.ram) as usize] as u32
        } else {
            self.rom(self.g.pbr, pc)
        };
        if near {
            self.g.cache[pc as usize & 0x1FF] = v as u8;
            self.g.cached[pc as usize & 0x1FF] = true;
        }
        (v, at - self.byte)
    }

    /// `Gsu::flush_pixels`: the clocks it takes, as `State::at` has them.
    #[inline(always)]
    fn flush(&mut self) -> i64 {
        let count = std::mem::take(&mut self.g.pixel_count);
        self.row = NO_ROW;
        match count {
            0 => 0,
            8 => self.bpp as i64 * self.byte,
            _ => 2 * self.bpp as i64 * self.byte,
        }
    }
}

impl State {
    #[inline(always)]
    fn pc(&self) -> u32 {
        self.at as u16 as u32
    }

    #[inline(always)]
    fn jump(&mut self, pc: u32) {
        self.at = self.at >> 32 << 32 | pc as u16 as i64;
    }

    /// The registers named by the prefixes; without any they are R0.
    #[inline(always)]
    fn source<const K: u32>(&self, b: &Bus) -> u32 {
        b.r(if K == 0 { 0 } else { self.pre >> SOURCE & 15 })
    }

    #[inline(always)]
    fn target<const K: u32>(&self) -> u32 {
        if K == 0 { 0 } else { self.pre >> TARGET & 15 }
    }

    /// `Gsu::imm`, with the next byte not (`FAR`) or surely in the cache: a call that comes back
    /// would have every instruction save registers for it.
    #[inline(always)]
    fn imm<const FAR: bool>(&mut self, b: &mut Bus) -> u32 {
        let v = self.pipe;
        self.at += 1;
        if FAR {
            (self.pipe, self.at) = b.fetch_far(self.at);
        } else {
            self.pipe = b.g.cache[self.at as usize & 0x1FF] as u32;
            self.at -= b.cycle;
        }
        v
    }

    /// Whether the code byte `n` on from `pc` is in the cache.
    #[inline(always)]
    fn near(&self, b: &Bus, n: u32) -> bool {
        let pc = self.at as u32 + n;
        (pc as u16).wrapping_sub(b.g.cbr) < 0x200 && b.g.cached[pc as usize & 0x1FF]
    }

    #[inline(always)]
    fn set_cv(&mut self, carry: bool, over: bool) {
        self.cv = carry as u32 * CARRY | over as u32 * OVER;
    }

    #[inline(always)]
    fn carry(&mut self, carry: u32) {
        self.cv = self.cv & OVER | carry;
    }

    /// N and Z of a byte.
    #[inline(always)]
    fn nz_byte(&mut self, v: u32) {
        self.nz = (v & 0xFF) << 8;
    }

    /// The end of an instruction that writes Rn, and the prefixes.
    #[inline(always)]
    fn set(mut self, b: &mut Bus, n: u32, v: u32) {
        self.pre = 0;
        if n >= 14 {
            return far(b, self.at, n | self.pipe << 8, v, self.nz, self.cv);
        }
        b.g.r[n as usize & 15] = v as u16;
        go(b, self)
    }

    /// The end of one that leaves the registers as they are.
    #[inline(always)]
    fn done(mut self, b: &mut Bus) {
        self.pre = 0;
        go(b, self)
    }
}

/// The next instruction.
#[inline(always)]
fn go(b: &mut Bus, mut s: State) {
    if s.at < 1 << 32 || s.pipe == 0 {
        return stop(b, s.at, s.pipe << 8, s.pre, s.nz, s.cv);
    }
    s.at += 1;
    run(b, s)
}

/// The same after a jump to `pc`.
#[inline(always)]
fn land(b: &mut Bus, s: State) {
    if s.at < 1 << 32 || s.pipe == 0 {
        return stop_jumped(b, s.at, s.pipe << 8, s.pre, s.nz, s.cv);
    }
    run(b, s)
}

#[inline(always)]
fn run(b: &mut Bus, mut s: State) {
    let op = s.pipe;
    b.g.r[15] = s.at as u16;
    if !s.near(b, 0) {
        return missed(b, s.at, op, s.pre, s.nz, s.cv);
    }
    s.pipe = b.g.cache[s.at as usize & 0x1FF] as u32;
    s.at -= b.cycle;
    OPS[(op | (s.pre & 7) << 8) as usize % OPS.len()](b, s.at, op | s.pipe << 8, s.pre, s.nz, s.cv)
}

/// `run` from where the byte after the instruction isn't in the cache.
#[inline(never)]
fn missed(b: &mut Bus, at: i64, w: u32, pre: u32, nz: u32, cv: u32) {
    let (pipe, at) = b.fetch(at);
    OPS[(w & 0xFF | (pre & 7) << 8) as usize % OPS.len()](b, at, w | pipe << 8, pre, nz, cv)
}

/// `State::set` for R14, which loads the ROM buffer, and R15, which jumps.
#[inline(never)]
fn far(b: &mut Bus, at: i64, w: u32, v: u32, nz: u32, cv: u32) {
    let mut s = State { at, pipe: w >> 8, pre: 0, nz, cv, jumped: false };
    if w & 15 == 14 {
        b.g.r[14] = v as u16;
        b.g.rom_buffer = b.rom(b.g.rombr, v) as u8;
        return go(b, s);
    }
    s.jump(v);
    land(b, s)
}

#[inline(never)]
fn stop(b: &mut Bus, at: i64, w: u32, pre: u32, nz: u32, cv: u32) {
    b.end = State { at, pipe: w >> 8, pre, nz, cv, jumped: false };
}

#[inline(never)]
fn stop_jumped(b: &mut Bus, at: i64, w: u32, pre: u32, nz: u32, cv: u32) {
    b.end = State { at, pipe: w >> 8, pre, nz, cv, jumped: true };
}

/// Instructions as functions of `Op`'s kind, for each `K`, the low bits of the prefixes: their body
/// goes on to the next one.
macro_rules! ops {
    ($($(#[$doc:meta])* fn $name:ident$(<$(const $g:ident: $t:ty),*>)?($k:ident, $b:ident, $op:ident, $s:ident) $body:block)*) => {$(
        $(#[$doc])*
        #[allow(unused_mut)]
        fn $name<const $k: u32, $($(const $g: $t),*)?>($b: &mut Bus, at: i64, $op: u32, pre: u32, nz: u32, cv: u32) {
            let mut $s = State { at, pipe: $op >> 8, pre, nz, cv, jumped: false };
            $body
        }
    )*};
}

/// The ALTs in `K`.
const fn alt(k: u32) -> u32 {
    if k == 0 { 0 } else { k - 1 }
}

// When `branch` does.
const ALWAYS: u8 = 0;
const GE: u8 = 1;
const LT: u8 = 2;
const NE: u8 = 3;
const EQ: u8 = 4;
const PL: u8 = 5;
const MI: u8 = 6;
const CC: u8 = 7;
const CS: u8 = 8;
const VC: u8 = 9;
const VS: u8 = 10;

// What `change` does.
const LSR: u8 = 0;
const ROL: u8 = 1;
const SWAP: u8 = 2;
const NOT: u8 = 3;
const SEX: u8 = 4;
const ASR: u8 = 5;
const ROR: u8 = 6;
const LOB: u8 = 7;
const HIB: u8 = 8;

/// The register an opcode names: `N`, for functions of their own, or by the opcode.
#[inline(always)]
fn named(n: u32, op: u32) -> u32 {
    if n < 16 { n } else { op & 15 }
}

ops! {
    /// STOP never gets here.
    fn nop(K, b, op, s) {
        s.done(b)
    }

    fn cache(K, b, op, s) {
        let base = b.r(15) as u16 & 0xFFF0;
        if b.g.cbr != base {
            b.g.cbr = base;
            b.g.flush_cache();
        }
        s.done(b)
    }

    fn change<const WHAT: u8>(K, b, op, s) {
        let v = s.source::<K>(b);
        let carry = s.cv & CARRY;
        let r = match WHAT {
            LSR => v >> 1,
            ROL => (v << 1 | carry) & 0xFFFF,
            SWAP => (v as u16).swap_bytes() as u32,
            NOT => v ^ 0xFFFF,
            SEX => v as u8 as i8 as u16 as u32,
            // DIV2 of -1 is 0.
            ASR if alt(K) & 1 != 0 && v == 0xFFFF => 0,
            ASR => (v as i16 >> 1) as u16 as u32,
            ROR => v >> 1 | carry << 15,
            LOB => v & 0xFF,
            _ => v >> 8,
        };
        match WHAT {
            LSR | ASR | ROR => s.carry(v & 1),
            ROL => s.carry(v >> 15),
            _ => {}
        }
        if WHAT == LOB || WHAT == HIB { s.nz_byte(r) } else { s.nz = r }
        s.set(b, s.target::<K>(), r)
    }

    /// They leave the prefixes as they are.
    fn branch<const WHEN: u8, const FAR: bool>(K, b, op, s) {
        if !FAR && !s.near(b, 1) {
            return branch::<K, WHEN, true>(b, s.at, op, s.pre, s.nz, s.cv);
        }
        let d = s.imm::<FAR>(b) as u8 as i8 as u32;
        let (minus, over) = (s.nz & 0x1_8000 != 0, s.cv & OVER != 0);
        let taken = match WHEN {
            ALWAYS => true,
            GE => minus == over,
            LT => minus != over,
            NE => s.nz as u16 != 0,
            EQ => s.nz as u16 == 0,
            PL => !minus,
            MI => minus,
            CC => s.cv & CARRY == 0,
            CS => s.cv & CARRY != 0,
            VC => !over,
            _ => over,
        };
        if taken {
            s.jump(s.pc().wrapping_add(d));
            return land(b, s);
        }
        go(b, s)
    }

    /// TO Rn, or MOVE Rn, Rs.
    fn to<const N: u32>(K, b, op, s) {
        let n = named(N, op);
        if K != 0 && s.pre & WITH != 0 {
            let v = s.source::<K>(b);
            return s.set(b, n, v);
        }
        s.pre = if K == 0 { 1 | n << TARGET } else { s.pre & !(15 << TARGET) | n << TARGET };
        go(b, s)
    }

    fn with<const N: u32>(K, b, op, s) {
        let n = named(N, op);
        s.pre = if K == 0 { 1 } else { K } | WITH | n << SOURCE | n << TARGET;
        go(b, s)
    }

    /// FROM Rn, or MOVES Rd, Rn.
    fn from<const N: u32>(K, b, op, s) {
        let n = named(N, op);
        if K != 0 && s.pre & WITH != 0 {
            let v = b.r(n);
            s.nz = v;
            s.cv = s.cv & CARRY | (v >> 7 & 1) * OVER;
            return s.set(b, s.target::<K>(), v);
        }
        s.pre = if K == 0 { 1 | n << SOURCE } else { s.pre & !(15 << SOURCE) | n << SOURCE };
        go(b, s)
    }

    /// ALT1, ALT2 and ALT3: each leaves the others' flags.
    fn alts<const MORE: u32>(K, b, op, s) {
        s.pre = s.pre & !7 | 1 + (alt(K) | MORE);
        go(b, s)
    }

    /// STW and STB.
    fn store<const N: u32>(K, b, op, s) {
        let (addr, v) = (b.r(named(N, op)), s.source::<K>(b));
        b.g.ram_addr = addr as u16;
        if alt(K) & 1 != 0 {
            s.at -= b.byte;
            b.put_byte(addr, v);
        } else {
            s.at -= 2 * b.byte;
            b.put_word(addr, v);
        }
        s.done(b)
    }

    /// LDW and LDB.
    fn load<const N: u32>(K, b, op, s) {
        let addr = b.r(named(N, op));
        b.g.ram_addr = addr as u16;
        let v = if alt(K) & 1 != 0 {
            s.at -= b.byte;
            b.byte(addr)
        } else {
            s.at -= 2 * b.byte;
            b.word(addr)
        };
        s.set(b, s.target::<K>(), v)
    }

    /// Back to where the last access was.
    fn sbk(K, b, op, s) {
        let v = s.source::<K>(b);
        s.at -= 2 * b.byte;
        b.put_word(b.g.ram_addr as u32, v);
        s.done(b)
    }

    /// `LOOP`.
    fn around(K, b, op, s) {
        let v = b.r(12).wrapping_sub(1) & 0xFFFF;
        b.g.r[12] = v as u16;
        s.nz = v;
        s.pre = 0;
        if v != 0 {
            s.jump(b.r(13));
            return land(b, s);
        }
        go(b, s)
    }

    fn plot(K, b, op, s) {
        let (x, y) = (b.r(1), b.r(2));
        let row = (y & 0xFF) << 8 | x & 0xF8;
        let mut color = b.g.colr as u32;
        if b.g.por & 0x02 != 0 && b.bpp != 8 && (x ^ y) & 1 != 0 {
            color >>= 4;
        }
        let visible = if b.bpp == 8 && b.g.por & 0x08 != 0 { 0x0F } else { (1 << b.bpp) - 1 };
        s.at -= b.cycle;
        if b.row != row {
            s.at -= b.flush();
            b.row = row;
            b.row_at = b.g.tile_row(x as u8, y as u8);
        }
        if b.g.por & 0x01 != 0 || color & visible != 0 {
            let bit = 0x80 >> (x & 7);
            for two in 0..b.bpp / 2 {
                let at = ((b.row_at + two * 0x10) & b.ram & !1) as usize;
                let planes = color >> (two * 2);
                let old = b.pair(at) & !(bit * 0x101);
                b.put_pair(at, old | bit * (planes & 1) | (bit * (planes >> 1 & 1)) << 8);
            }
            b.g.pixel_count += 1;
            if b.g.pixel_count == 8 {
                s.at -= b.flush();
            }
        }
        b.g.r[1] = (x as u16).wrapping_add(1);
        s.done(b)
    }

    fn rpix(K, b, op, s) {
        s.at -= b.flush() + b.bpp as i64 * b.byte;
        let x = b.r(1);
        let at = b.g.tile_row(x as u8, b.r(2) as u8);
        let mut v = 0;
        for two in 0..b.bpp / 2 {
            let planes = b.pair(((at + two * 0x10) & b.ram & !1) as usize) >> (7 - (x & 7));
            v |= (planes & 1 | planes >> 7 & 2) << (two * 2);
        }
        s.nz_byte(v);
        s.set(b, s.target::<K>(), v)
    }

    /// COLOR and CMODE.
    fn color(K, b, op, s) {
        let v = s.source::<K>(b) as u8;
        if alt(K) & 1 != 0 {
            b.g.por = v & 0x1F;
            if b.row != NO_ROW {
                b.row_at = b.g.tile_row(b.row as u8, (b.row >> 8) as u8);
            }
        } else {
            b.g.set_color(v);
        }
        s.done(b)
    }

    fn add<const N: u32>(K, b, op, s) {
        let (v, n) = (s.source::<K>(b), named(N, op));
        let with = if alt(K) & 2 != 0 { n } else { b.r(n) };
        let carry = if alt(K) & 1 != 0 { s.cv & CARRY } else { 0 };
        let r = v + with + carry;
        s.set_cv(r > 0xFFFF, (v ^ r) & (with ^ r) & 0x8000 != 0);
        s.nz = r & 0xFFFF;
        s.set(b, s.target::<K>(), r & 0xFFFF)
    }

    /// SUB, SBC, SUB #n and CMP.
    fn sub<const N: u32>(K, b, op, s) {
        let (v, n) = (s.source::<K>(b), named(N, op));
        let with = if alt(K) == 2 { n } else { b.r(n) };
        let borrow = if alt(K) == 1 { s.cv & CARRY ^ CARRY } else { 0 };
        let r = v.wrapping_sub(with + borrow);
        s.set_cv(r as i32 >= 0, (v ^ with) & (v ^ r) & 0x8000 != 0);
        s.nz = r & 0xFFFF;
        if alt(K) == 3 {
            return s.done(b);
        }
        s.set(b, s.target::<K>(), r & 0xFFFF)
    }

    fn merge(K, b, op, s) {
        let v = b.r(7) & 0xFF00 | b.r(8) >> 8;
        s.set_cv(v & 0xE0E0 != 0, v & 0xC0C0 != 0);
        // Z too is set by bits, not by their absence.
        s.nz = if v & 0xF0F0 == 0 { 1 } else { ((v & 0x8080 != 0) as u32) << 16 };
        s.set(b, s.target::<K>(), v)
    }

    /// AND and BIC, or OR and XOR.
    fn logic<const EITHER: bool, const N: u32>(K, b, op, s) {
        let (v, n) = (s.source::<K>(b), named(N, op));
        let with = if alt(K) & 2 != 0 { n } else { b.r(n) };
        let r = match (EITHER, alt(K) & 1 != 0) {
            (false, false) => v & with,
            (false, true) => v & !with,
            (true, false) => v | with,
            (true, true) => v ^ with,
        };
        s.nz = r;
        s.set(b, s.target::<K>(), r)
    }

    fn mult<const N: u32>(K, b, op, s) {
        let (v, n) = (s.source::<K>(b), named(N, op));
        let with = if alt(K) & 2 != 0 { n } else { b.r(n) };
        let r = if alt(K) & 1 != 0 {
            (v & 0xFF) * (with & 0xFF)
        } else {
            (v as i8 as i32 * with as i8 as i32) as u16 as u32
        };
        if b.g.cfgr & 0x20 == 0 {
            s.at -= b.cycle;
        }
        s.nz = r;
        s.set(b, s.target::<K>(), r)
    }

    /// FMULT and LMULT.
    fn fmult(K, b, op, s) {
        let product = s.source::<K>(b) as i16 as i32 * b.r(6) as i16 as i32;
        if alt(K) & 1 != 0 {
            b.g.r[4] = product as u16;
        }
        let r = (product >> 16) as u16 as u32;
        s.carry(product as u32 >> 15 & 1);
        s.nz = r;
        let cycles = if b.g.cfgr & 0x20 == 0 { 7 } else { 3 } + (alt(K) & 1) as i64;
        s.at -= cycles * b.cycle;
        s.set(b, s.target::<K>(), r)
    }

    fn link<const N: u32>(K, b, op, s) {
        b.g.r[11] = (s.pc() + (named(N, op))) as u16;
        s.done(b)
    }

    /// JMP and LJMP.
    fn jump<const N: u32>(K, b, op, s) {
        let n = b.r(named(N, op));
        if alt(K) & 1 != 0 {
            // Rn is the bank, Rs the address.
            let to = s.source::<K>(b);
            s.jump(to);
            b.g.pbr = n as u8 & 0x7F;
            b.g.cbr = to as u16 & 0xFFF0;
            b.g.flush_cache();
        } else {
            s.jump(n);
        }
        s.pre = 0;
        land(b, s)
    }

    /// IBT, SMS and LMS.
    fn short<const FAR: bool, const N: u32>(K, b, op, s) {
        if !FAR && !s.near(b, 1) {
            return short::<K, true, N>(b, s.at, op, s.pre, s.nz, s.cv);
        }
        let n = named(N, op);
        let d = s.imm::<FAR>(b);
        match alt(K) {
            0 => return s.set(b, n, d as u8 as i8 as u16 as u32),
            2 => {
                // R15 is on by the operand.
                let v = if n == 15 { s.pc() } else { b.r(n) };
                b.g.ram_addr = (d << 1) as u16;
                s.at -= 2 * b.byte;
                b.put_word(d << 1, v);
            }
            _ => {
                b.g.ram_addr = (d << 1) as u16;
                s.at -= 2 * b.byte;
                let v = b.word(d << 1);
                return s.set(b, n, v);
            }
        }
        s.done(b)
    }

    /// IWT, SM and LM.
    fn long<const FAR: bool, const N: u32>(K, b, op, s) {
        if !FAR && !(s.near(b, 1) && s.near(b, 2)) {
            return long::<K, true, N>(b, s.at, op, s.pre, s.nz, s.cv);
        }
        let n = named(N, op);
        let word = s.imm::<FAR>(b) | s.imm::<FAR>(b) << 8;
        match alt(K) {
            0 => return s.set(b, n, word),
            2 => {
                let v = if n == 15 { s.pc() } else { b.r(n) };
                b.g.ram_addr = word as u16;
                s.at -= 2 * b.byte;
                b.put_word(word, v);
            }
            _ => {
                b.g.ram_addr = word as u16;
                s.at -= 2 * b.byte;
                let v = b.word(word);
                return s.set(b, n, v);
            }
        }
        s.done(b)
    }

    /// INC and DEC.
    fn count<const BY: u32, const N: u32>(K, b, op, s) {
        let v = (b.r(named(N, op)) + BY) & 0xFFFF;
        s.nz = v;
        s.set(b, named(N, op), v)
    }

    /// GETC, RAMB and ROMB.
    fn getc(K, b, op, s) {
        match alt(K) {
            2 => b.g.rambr = s.source::<K>(b) as u8 & 1,
            3 => b.g.rombr = s.source::<K>(b) as u8 & 0x7F,
            _ => b.g.set_color(b.g.rom_buffer),
        }
        s.done(b)
    }

    fn getb(K, b, op, s) {
        let (byte, v) = (b.g.rom_buffer as u32, s.source::<K>(b));
        let r = match alt(K) {
            0 => byte,
            1 => byte << 8 | v & 0xFF,
            2 => v & 0xFF00 | byte,
            _ => byte as u8 as i8 as u16 as u32,
        };
        s.set(b, s.target::<K>(), r)
    }
}

/// The function for the register that `op` names: one of its own after the usual prefixes, for the
/// CPU to tell the registers' loads and stores apart.
macro_rules! each {
    ($op:ident, $name:ident, $($g:tt),*) => {{
        let own: [Op; 16] = each!(@ $name, ($($g),*), 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15);
        if K < 2 { own[$op & 15] } else { each!(@one $name, ($($g),*), 16) }
    }};
    (@ $name:ident, $g:tt, $($n:tt)*) => { [$(each!(@one $name, $g, $n)),*] };
    (@one $name:ident, ($($g:tt),*), $n:tt) => { $name::<$($g,)* $n> };
}

/// The opcodes' functions after prefixes of the kind `K`.
const fn row<const K: u32>() -> [Op; 256] {
    let mut row: [Op; 256] = [nop::<K>; 256];
    let mut op = 0;
    while op < 256 {
        row[op] = match op {
            0x02 => cache::<K>,
            0x03 => change::<K, LSR>,
            0x04 => change::<K, ROL>,
            0x05 => branch::<K, ALWAYS, false>,
            0x06 => branch::<K, GE, false>,
            0x07 => branch::<K, LT, false>,
            0x08 => branch::<K, NE, false>,
            0x09 => branch::<K, EQ, false>,
            0x0A => branch::<K, PL, false>,
            0x0B => branch::<K, MI, false>,
            0x0C => branch::<K, CC, false>,
            0x0D => branch::<K, CS, false>,
            0x0E => branch::<K, VC, false>,
            0x0F => branch::<K, VS, false>,
            0x10..=0x1F => each!(op, to, K),
            0x20..=0x2F => each!(op, with, K),
            0x30..=0x3B => each!(op, store, K),
            0x3C => around::<K>,
            0x3D => alts::<K, 1>,
            0x3E => alts::<K, 2>,
            0x3F => alts::<K, 3>,
            0x40..=0x4B => each!(op, load, K),
            0x4C if alt(K) & 1 != 0 => rpix::<K>,
            0x4C => plot::<K>,
            0x4D => change::<K, SWAP>,
            0x4E => color::<K>,
            0x4F => change::<K, NOT>,
            0x50..=0x5F => each!(op, add, K),
            0x60..=0x6F => each!(op, sub, K),
            0x70 => merge::<K>,
            0x71..=0x7F => each!(op, logic, K, false),
            0x80..=0x8F => each!(op, mult, K),
            0x90 => sbk::<K>,
            0x91..=0x94 => each!(op, link, K),
            0x95 => change::<K, SEX>,
            0x96 => change::<K, ASR>,
            0x97 => change::<K, ROR>,
            0x98..=0x9D => jump::<K, 16>,
            0x9E => change::<K, LOB>,
            0x9F => fmult::<K>,
            0xA0..=0xAF => each!(op, short, K, false),
            0xB0..=0xBF => each!(op, from, K),
            0xC0 => change::<K, HIB>,
            0xC1..=0xCF => each!(op, logic, K, true),
            0xD0..=0xDE => each!(op, count, K, 1),
            0xDF => getc::<K>,
            0xE0..=0xEE => each!(op, count, K, 0xFFFF),
            0xEF => getb::<K>,
            0xF0..=0xFF => each!(op, long, K, false),
            _ => nop::<K>,
        };
        op += 1;
    }
    row
}

/// By the opcode and, above it, `K`.
static OPS: [Op; 0x800] = {
    let rows = [row::<0>(), row::<1>(), row::<2>(), row::<3>(), row::<4>()];
    let mut all: [Op; 0x800] = [nop::<0>; 0x800];
    let mut i = 0;
    while i < 0x500 {
        all[i] = rows[i >> 8][i & 0xFF];
        i += 1;
    }
    all
};

/// The most clocks run at once: where the calls aren't made jumps they pile up on the stack.
const AT_ONCE: u64 = 1024;

/// Runs the chip up to master clock `until` or a STOP, or, with memory of an odd size, not at all.
pub(super) fn go_on(g: &mut Gsu, mem: &mut Mem, until: u64) {
    if !mem.rom.len().is_power_of_two() || !mem.ram.len().is_power_of_two() || mem.ram.len() < 2 {
        return;
    }
    while g.clock < until && g.pipe != 0 {
        some(g, mem, until.min(g.clock + AT_ONCE));
    }
}

fn some(g: &mut Gsu, mem: &mut Mem, until: u64) {
    let sfr = g.sfr;
    let alts = (sfr & (ALT1 | ALT2)) as u32 >> 8;
    let with = if sfr & B != 0 { WITH } else { 0 };
    let named = with | (g.sreg as u32) << SOURCE | (g.dreg as u32) << TARGET;
    let start = State {
        at: ((until - g.clock) as i64) << 32 | g.r[15] as i64,
        pipe: g.pipe as u32,
        pre: if alts | named == 0 { 0 } else { named | 1 + alts },
        nz: (sfr & Z == 0) as u32 | ((sfr & S != 0) as u32) << 16,
        cv: (sfr & CY != 0) as u32 * CARRY | (sfr & OV != 0) as u32 * OVER,
        jumped: false,
    };
    let row = g.pixel_row.map_or(NO_ROW, |(x, y)| (y as u32) << 8 | x as u32);
    let mut b = Bus {
        rom: mem.rom.len() as u32 - 1,
        ram: mem.ram.len() as u32 - 1,
        cycle: (g.cycle() as i64) << 32,
        byte: ((g.cycle() * g.mem_cycles()) as i64) << 32,
        changed: 0,
        row,
        row_at: g.tile_row(row as u8, (row >> 8) as u8),
        bpp: g.bpp(),
        end: start,
        mem: Mem { rom: mem.rom, ram: mem.ram, generation: mem.generation, log: mem.log },
        g,
    };
    if b.g.jumped { land(&mut b, start) } else { go(&mut b, start) }
    let State { at, pipe, pre, nz, cv, jumped } = b.end;
    *b.mem.generation += (b.changed != 0) as u64;
    let row = b.row;
    g.pixel_row = (row != NO_ROW).then_some((row as u8, (row >> 8) as u8));
    g.clock = until.wrapping_add_signed(-(at >> 32));
    g.r[15] = at as u16;
    g.pipe = pipe as u8;
    g.jumped = jumped;
    g.sreg = (pre >> SOURCE & 15) as u8;
    g.dreg = (pre >> TARGET & 15) as u8;
    let flag = |f: u16, on: bool| if on { f } else { 0 };
    g.sfr = sfr & !(Z | CY | S | OV | ALT1 | ALT2 | B)
        | flag(Z, nz as u16 == 0)
        | flag(S, nz & 0x1_8000 != 0)
        | flag(CY, cv & CARRY != 0)
        | flag(OV, cv & OVER != 0)
        | flag(B, pre & WITH != 0)
        | (alt(pre & 7) as u16) << 8;
}
