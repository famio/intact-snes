//! The SPC700, the sound CPU: every bus cycle of every instruction, dummy reads included, as the
//! S-SMP runs them. After fullsnes's "SNES APU SPC700 CPU" chapters; the order of the cycles is that
//! of SingleStepTests' spc700 tests.

mod div;
pub(crate) mod quick;
#[cfg(test)]
mod tests;

pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    fn idle(&mut self);
    /// A branch was taken: where a loop's rounds can be told apart.
    fn jumped(&mut self) {}
}

const C: u8 = 0x01;
const Z: u8 = 0x02;
const I: u8 = 0x04;
const H: u8 = 0x08;
const B: u8 = 0x10;
const P: u8 = 0x20;
const V: u8 = 0x40;
const N: u8 = 0x80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spc {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub pc: u16,
    pub psw: u8,
    /// Stopped by SLEEP or STOP, for good: nothing on the console wakes it.
    pub halted: bool,
}

crate::state::snapshot!(Spc {
    a: u8,
    x: u8,
    y: u8,
    sp: u8,
    pc: u16,
    psw: u8,
    halted: bool,
});

impl Default for Spc {
    fn default() -> Self {
        Self::new()
    }
}

impl Spc {
    pub fn new() -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            sp: 0xEF,
            pc: 0xFFC0,
            psw: 0x02,
            halted: false,
        }
    }

    fn flag(&mut self, f: u8, on: bool) {
        if on {
            self.psw |= f;
        } else {
            self.psw &= !f;
        }
    }

    fn nz(&mut self, v: u8) {
        self.flag(Z, v == 0);
        self.flag(N, v & 0x80 != 0);
    }

    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    /// The read of the next opcode byte that a one-byte instruction makes and throws away.
    fn dummy(&mut self, bus: &mut impl Bus) {
        bus.read(self.pc);
    }

    fn dp(&self, offset: u8) -> u16 {
        (((self.psw & P) as u16) << 3) | offset as u16
    }

    fn push(&mut self, bus: &mut impl Bus, v: u8) {
        bus.write(0x100 | self.sp as u16, v);
        self.sp = self.sp.wrapping_sub(1);
    }

    fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        bus.read(0x100 | self.sp as u16)
    }

    // ALU.

    fn adc(&mut self, a: u8, b: u8) -> u8 {
        let c = (self.psw & C) as u16;
        let r = a as u16 + b as u16 + c;
        self.flag(H, (a & 0xF) + (b & 0xF) + c as u8 > 0xF);
        self.flag(V, !(a ^ b) & (a ^ r as u8) & 0x80 != 0);
        self.flag(C, r > 0xFF);
        self.nz(r as u8);
        r as u8
    }

    fn sbc(&mut self, a: u8, b: u8) -> u8 {
        self.adc(a, !b)
    }

    fn cmp(&mut self, a: u8, b: u8) {
        let r = a.wrapping_sub(b);
        self.flag(C, a >= b);
        self.nz(r);
    }

    fn alu(&mut self, op: u8, a: u8, b: u8) -> u8 {
        match op >> 5 {
            0 => {
                let r = a | b;
                self.nz(r);
                r
            }
            1 => {
                let r = a & b;
                self.nz(r);
                r
            }
            2 => {
                let r = a ^ b;
                self.nz(r);
                r
            }
            3 => {
                self.cmp(a, b);
                a
            }
            4 => self.adc(a, b),
            _ => self.sbc(a, b),
        }
    }

    fn shift(&mut self, op: u8, v: u8) -> u8 {
        let carry = self.psw & C;
        let r = match op >> 5 {
            0 => {
                self.flag(C, v & 0x80 != 0);
                v << 1
            }
            1 => {
                self.flag(C, v & 0x80 != 0);
                v << 1 | carry
            }
            2 => {
                self.flag(C, v & 1 != 0);
                v >> 1
            }
            3 => {
                self.flag(C, v & 1 != 0);
                v >> 1 | carry << 7
            }
            4 => v.wrapping_sub(1),
            _ => v.wrapping_add(1),
        };
        self.nz(r);
        r
    }

    fn branch(&mut self, bus: &mut impl Bus, taken: bool) {
        let offset = self.fetch(bus) as i8;
        if taken {
            bus.idle();
            bus.idle();
            self.pc = self.pc.wrapping_add(offset as u16);
            bus.jumped();
        }
    }

    fn ya(&self) -> u16 {
        u16::from_le_bytes([self.a, self.y])
    }

    fn set_ya(&mut self, v: u16) {
        self.a = v as u8;
        self.y = (v >> 8) as u8;
    }

    fn mem_bit(&mut self, bus: &mut impl Bus) -> (u16, u8) {
        let op = self.fetch16(bus);
        (op & 0x1FFF, (op >> 13) as u8)
    }

    /// Runs one instruction.
    pub fn step(&mut self, bus: &mut impl Bus) {
        if self.halted {
            bus.idle();
            return;
        }
        let op = self.fetch(bus);
        self.execute(bus, op);
    }

    pub fn execute(&mut self, bus: &mut impl Bus, op: u8) {
        match op {
            // The ALU on A, by addressing mode, in rows OR AND EOR CMP ADC SBC.
            0x04 | 0x24 | 0x44 | 0x64 | 0x84 | 0xA4 => {
                let d = self.fetch(bus);
                let v = bus.read(self.dp(d));
                self.a = self.alu(op, self.a, v);
            }
            0x14 | 0x34 | 0x54 | 0x74 | 0x94 | 0xB4 => {
                let d = self.fetch(bus);
                bus.idle();
                let v = bus.read(self.dp(d.wrapping_add(self.x)));
                self.a = self.alu(op, self.a, v);
            }
            0x05 | 0x25 | 0x45 | 0x65 | 0x85 | 0xA5 => {
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                self.a = self.alu(op, self.a, v);
            }
            0x15 | 0x35 | 0x55 | 0x75 | 0x95 | 0xB5 | 0x16 | 0x36 | 0x56 | 0x76 | 0x96 | 0xB6 => {
                let addr = self.fetch16(bus);
                bus.idle();
                let index = if op & 0x0F == 0x05 { self.x } else { self.y };
                let v = bus.read(addr.wrapping_add(index as u16));
                self.a = self.alu(op, self.a, v);
            }
            0x06 | 0x26 | 0x46 | 0x66 | 0x86 | 0xA6 => {
                self.dummy(bus);
                let v = bus.read(self.dp(self.x));
                self.a = self.alu(op, self.a, v);
            }
            0x07 | 0x27 | 0x47 | 0x67 | 0x87 | 0xA7 => {
                let d = self.fetch(bus).wrapping_add(self.x);
                bus.idle();
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let v = bus.read(u16::from_le_bytes([lo, hi]));
                self.a = self.alu(op, self.a, v);
            }
            0x17 | 0x37 | 0x57 | 0x77 | 0x97 | 0xB7 => {
                let d = self.fetch(bus);
                bus.idle();
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let v = bus.read(u16::from_le_bytes([lo, hi]).wrapping_add(self.y as u16));
                self.a = self.alu(op, self.a, v);
            }
            0x08 | 0x28 | 0x48 | 0x68 | 0x88 | 0xA8 => {
                let v = self.fetch(bus);
                self.a = self.alu(op, self.a, v);
            }
            // On memory: dp,#imm, dp,dp and (X),(Y); CMP writes nothing back.
            0x18 | 0x38 | 0x58 | 0x78 | 0x98 | 0xB8 => {
                let v = self.fetch(bus);
                let d = self.fetch(bus);
                let addr = self.dp(d);
                let m = bus.read(addr);
                let r = self.alu(op, m, v);
                if op == 0x78 {
                    bus.idle();
                } else {
                    bus.write(addr, r);
                }
            }
            0x09 | 0x29 | 0x49 | 0x69 | 0x89 | 0xA9 => {
                let s = self.fetch(bus);
                let v = bus.read(self.dp(s));
                let d = self.fetch(bus);
                let addr = self.dp(d);
                let m = bus.read(addr);
                let r = self.alu(op, m, v);
                if op == 0x69 {
                    bus.idle();
                } else {
                    bus.write(addr, r);
                }
            }
            0x19 | 0x39 | 0x59 | 0x79 | 0x99 | 0xB9 => {
                self.dummy(bus);
                let v = bus.read(self.dp(self.y));
                let addr = self.dp(self.x);
                let m = bus.read(addr);
                let r = self.alu(op, m, v);
                if op == 0x79 {
                    bus.idle();
                } else {
                    bus.write(addr, r);
                }
            }
            // Compares of X and Y.
            0xC8 | 0xAD => {
                let v = self.fetch(bus);
                let reg = if op == 0xC8 { self.x } else { self.y };
                self.cmp(reg, v);
            }
            0x3E | 0x7E => {
                let d = self.fetch(bus);
                let v = bus.read(self.dp(d));
                let reg = if op == 0x3E { self.x } else { self.y };
                self.cmp(reg, v);
            }
            0x1E | 0x5E => {
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                let reg = if op == 0x1E { self.x } else { self.y };
                self.cmp(reg, v);
            }
            // Shifts, rotates, DEC and INC: in rows ASL ROL LSR ROR DEC INC.
            0x0B | 0x2B | 0x4B | 0x6B | 0x8B | 0xAB => {
                let d = self.fetch(bus);
                let addr = self.dp(d);
                let v = bus.read(addr);
                let r = self.shift(op, v);
                bus.write(addr, r);
            }
            0x1B | 0x3B | 0x5B | 0x7B | 0x9B | 0xBB => {
                let d = self.fetch(bus);
                bus.idle();
                let addr = self.dp(d.wrapping_add(self.x));
                let v = bus.read(addr);
                let r = self.shift(op, v);
                bus.write(addr, r);
            }
            0x0C | 0x2C | 0x4C | 0x6C | 0x8C | 0xAC => {
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                let r = self.shift(op, v);
                bus.write(addr, r);
            }
            0x1C | 0x3C | 0x5C | 0x7C | 0x9C | 0xBC => {
                self.dummy(bus);
                self.a = self.shift(op, self.a);
            }
            0x1D | 0x3D | 0xDC | 0xFC => {
                self.dummy(bus);
                let r = match op {
                    0x1D => {
                        self.x = self.x.wrapping_sub(1);
                        self.x
                    }
                    0x3D => {
                        self.x = self.x.wrapping_add(1);
                        self.x
                    }
                    0xDC => {
                        self.y = self.y.wrapping_sub(1);
                        self.y
                    }
                    _ => {
                        self.y = self.y.wrapping_add(1);
                        self.y
                    }
                };
                self.nz(r);
            }
            // 16-bit.
            0x1A | 0x3A => {
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                let delta = if op == 0x3A { 1 } else { 0xFFFF };
                let low = lo.wrapping_add(delta as u8);
                bus.write(self.dp(d), low);
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let r = u16::from_le_bytes([lo, hi]).wrapping_add(delta);
                bus.write(self.dp(d.wrapping_add(1)), (r >> 8) as u8);
                self.flag(Z, r == 0);
                self.flag(N, r & 0x8000 != 0);
            }
            0x5A => {
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let v = u16::from_le_bytes([lo, hi]);
                let ya = self.ya();
                let r = ya.wrapping_sub(v);
                self.flag(C, ya >= v);
                self.flag(Z, r == 0);
                self.flag(N, r & 0x8000 != 0);
            }
            0x7A | 0x9A => {
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                bus.idle();
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let v = u16::from_le_bytes([lo, hi]);
                let ya = self.ya();
                let (a, b) = if op == 0x7A { (ya, v) } else { (ya, !v) };
                let carry = (op == 0x9A) as u32;
                let r = a as u32 + b as u32 + carry;
                self.flag(C, r > 0xFFFF);
                self.flag(H, (a & 0xFFF) as u32 + (b & 0xFFF) as u32 + carry > 0xFFF);
                self.flag(V, !(a ^ b) & (a ^ r as u16) & 0x8000 != 0);
                let r = r as u16;
                self.flag(Z, r == 0);
                self.flag(N, r & 0x8000 != 0);
                self.set_ya(r);
            }
            0xBA => {
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                bus.idle();
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let r = u16::from_le_bytes([lo, hi]);
                self.set_ya(r);
                self.flag(Z, r == 0);
                self.flag(N, r & 0x8000 != 0);
            }
            0xDA => {
                let d = self.fetch(bus);
                bus.read(self.dp(d));
                bus.write(self.dp(d), self.a);
                bus.write(self.dp(d.wrapping_add(1)), self.y);
            }
            0xCF => {
                self.dummy(bus);
                for _ in 0..7 {
                    bus.idle();
                }
                let r = self.y as u16 * self.a as u16;
                self.set_ya(r);
                self.nz(self.y);
            }
            0x9E => {
                self.dummy(bus);
                for _ in 0..10 {
                    bus.idle();
                }
                let result = div::div(self.ya(), self.x);
                (self.a, self.y) = (result.a, result.y);
                self.flag(H, result.h);
                self.flag(V, result.v);
                self.nz(self.a);
            }
            0xDF | 0xBE => {
                self.dummy(bus);
                bus.idle();
                if op == 0xDF {
                    if self.psw & C != 0 || self.a > 0x99 {
                        self.a = self.a.wrapping_add(0x60);
                        self.flag(C, true);
                    }
                    if self.psw & H != 0 || self.a & 0xF > 9 {
                        self.a = self.a.wrapping_add(6);
                    }
                } else {
                    if self.psw & C == 0 || self.a > 0x99 {
                        self.a = self.a.wrapping_sub(0x60);
                        self.flag(C, false);
                    }
                    if self.psw & H == 0 || self.a & 0xF > 9 {
                        self.a = self.a.wrapping_sub(6);
                    }
                }
                self.nz(self.a);
            }
            0x9F => {
                self.dummy(bus);
                bus.idle();
                bus.idle();
                bus.idle();
                self.a = self.a.rotate_left(4);
                self.nz(self.a);
            }
            // Moves into A, X and Y.
            0xE8 | 0xCD | 0x8D => {
                let v = self.fetch(bus);
                match op {
                    0xE8 => self.a = v,
                    0xCD => self.x = v,
                    _ => self.y = v,
                }
                self.nz(v);
            }
            0xE4 | 0xF8 | 0xEB => {
                let d = self.fetch(bus);
                let v = bus.read(self.dp(d));
                match op {
                    0xE4 => self.a = v,
                    0xF8 => self.x = v,
                    _ => self.y = v,
                }
                self.nz(v);
            }
            0xF4 | 0xF9 | 0xFB => {
                let d = self.fetch(bus);
                bus.idle();
                let index = if op == 0xF9 { self.y } else { self.x };
                let v = bus.read(self.dp(d.wrapping_add(index)));
                match op {
                    0xF4 => self.a = v,
                    0xF9 => self.x = v,
                    _ => self.y = v,
                }
                self.nz(v);
            }
            0xE5 | 0xE9 | 0xEC => {
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                match op {
                    0xE5 => self.a = v,
                    0xE9 => self.x = v,
                    _ => self.y = v,
                }
                self.nz(v);
            }
            0xF5 | 0xF6 => {
                let addr = self.fetch16(bus);
                bus.idle();
                let index = if op == 0xF5 { self.x } else { self.y };
                self.a = bus.read(addr.wrapping_add(index as u16));
                self.nz(self.a);
            }
            0xE6 => {
                self.dummy(bus);
                self.a = bus.read(self.dp(self.x));
                self.nz(self.a);
            }
            0xBF => {
                self.dummy(bus);
                self.a = bus.read(self.dp(self.x));
                bus.idle();
                self.x = self.x.wrapping_add(1);
                self.nz(self.a);
            }
            0xE7 => {
                let d = self.fetch(bus).wrapping_add(self.x);
                bus.idle();
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                self.a = bus.read(u16::from_le_bytes([lo, hi]));
                self.nz(self.a);
            }
            0xF7 => {
                let d = self.fetch(bus);
                bus.idle();
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                self.a = bus.read(u16::from_le_bytes([lo, hi]).wrapping_add(self.y as u16));
                self.nz(self.a);
            }
            0x7D | 0xDD | 0x5D | 0xFD | 0x9D => {
                self.dummy(bus);
                let v = match op {
                    0x7D => {
                        self.a = self.x;
                        self.a
                    }
                    0xDD => {
                        self.a = self.y;
                        self.a
                    }
                    0x5D => {
                        self.x = self.a;
                        self.x
                    }
                    0xFD => {
                        self.y = self.a;
                        self.y
                    }
                    _ => {
                        self.x = self.sp;
                        self.x
                    }
                };
                self.nz(v);
            }
            0xBD => {
                self.dummy(bus);
                self.sp = self.x;
            }
            // Moves into memory: each reads the place first.
            0xC4 | 0xD8 | 0xCB => {
                let d = self.fetch(bus);
                let addr = self.dp(d);
                bus.read(addr);
                let v = match op {
                    0xC4 => self.a,
                    0xD8 => self.x,
                    _ => self.y,
                };
                bus.write(addr, v);
            }
            0xD4 | 0xD9 | 0xDB => {
                let d = self.fetch(bus);
                bus.idle();
                let index = if op == 0xD9 { self.y } else { self.x };
                let addr = self.dp(d.wrapping_add(index));
                bus.read(addr);
                let v = match op {
                    0xD4 => self.a,
                    0xD9 => self.x,
                    _ => self.y,
                };
                bus.write(addr, v);
            }
            0xC5 | 0xC9 | 0xCC => {
                let addr = self.fetch16(bus);
                bus.read(addr);
                let v = match op {
                    0xC5 => self.a,
                    0xC9 => self.x,
                    _ => self.y,
                };
                bus.write(addr, v);
            }
            0xD5 | 0xD6 => {
                let addr = self.fetch16(bus);
                bus.idle();
                let index = if op == 0xD5 { self.x } else { self.y };
                let addr = addr.wrapping_add(index as u16);
                bus.read(addr);
                bus.write(addr, self.a);
            }
            0xC6 => {
                self.dummy(bus);
                let addr = self.dp(self.x);
                bus.read(addr);
                bus.write(addr, self.a);
            }
            0xAF => {
                self.dummy(bus);
                bus.idle();
                bus.write(self.dp(self.x), self.a);
                self.x = self.x.wrapping_add(1);
            }
            0xC7 => {
                let d = self.fetch(bus).wrapping_add(self.x);
                bus.idle();
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                let addr = u16::from_le_bytes([lo, hi]);
                bus.read(addr);
                bus.write(addr, self.a);
            }
            0xD7 => {
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                bus.idle();
                let addr = u16::from_le_bytes([lo, hi]).wrapping_add(self.y as u16);
                bus.read(addr);
                bus.write(addr, self.a);
            }
            0x8F => {
                let v = self.fetch(bus);
                let d = self.fetch(bus);
                let addr = self.dp(d);
                bus.read(addr);
                bus.write(addr, v);
            }
            0xFA => {
                let s = self.fetch(bus);
                let v = bus.read(self.dp(s));
                let d = self.fetch(bus);
                bus.write(self.dp(d), v);
            }
            // Bits.
            0x02 | 0x22 | 0x42 | 0x62 | 0x82 | 0xA2 | 0xC2 | 0xE2 | 0x12 | 0x32 | 0x52 | 0x72
            | 0x92 | 0xB2 | 0xD2 | 0xF2 => {
                let d = self.fetch(bus);
                let addr = self.dp(d);
                let v = bus.read(addr);
                let bit = 1 << (op >> 5);
                let r = if op & 0x10 == 0 { v | bit } else { v & !bit };
                bus.write(addr, r);
            }
            0x0E | 0x4E => {
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                self.nz(self.a.wrapping_sub(v));
                bus.read(addr);
                let r = if op == 0x0E { v | self.a } else { v & !self.a };
                bus.write(addr, r);
            }
            0x0A | 0x2A | 0x4A | 0x6A | 0x8A | 0xAA => {
                let (addr, bit) = self.mem_bit(bus);
                let m = bus.read(addr) >> bit & 1 != 0;
                let c = self.psw & C != 0;
                let r = match op {
                    0x0A => c | m,
                    0x2A => c | !m,
                    0x4A => c & m,
                    0x6A => c & !m,
                    0x8A => c ^ m,
                    _ => m,
                };
                if matches!(op, 0x0A | 0x2A | 0x8A) {
                    bus.idle();
                }
                self.flag(C, r);
            }
            0xCA => {
                let (addr, bit) = self.mem_bit(bus);
                let v = bus.read(addr);
                bus.idle();
                let r = if self.psw & C != 0 { v | 1 << bit } else { v & !(1 << bit) };
                bus.write(addr, r);
            }
            0xEA => {
                let (addr, bit) = self.mem_bit(bus);
                let v = bus.read(addr);
                bus.write(addr, v ^ 1 << bit);
            }
            // Flags.
            0x20 | 0x40 | 0x60 | 0x80 | 0xE0 => {
                self.dummy(bus);
                match op {
                    0x20 => self.psw &= !P,
                    0x40 => self.psw |= P,
                    0x60 => self.psw &= !C,
                    0x80 => self.psw |= C,
                    _ => self.psw &= !(V | H),
                }
            }
            0xA0 | 0xC0 | 0xED => {
                self.dummy(bus);
                bus.idle();
                match op {
                    0xA0 => self.psw |= I,
                    0xC0 => self.psw &= !I,
                    _ => self.psw ^= C,
                }
            }
            0x00 => self.dummy(bus),
            // Branches.
            0x10 => self.branch(bus, self.psw & N == 0),
            0x30 => self.branch(bus, self.psw & N != 0),
            0x50 => self.branch(bus, self.psw & V == 0),
            0x70 => self.branch(bus, self.psw & V != 0),
            0x90 => self.branch(bus, self.psw & C == 0),
            0xB0 => self.branch(bus, self.psw & C != 0),
            0xD0 => self.branch(bus, self.psw & Z == 0),
            0xF0 => self.branch(bus, self.psw & Z != 0),
            0x2F => self.branch(bus, true),
            0x03 | 0x23 | 0x43 | 0x63 | 0x83 | 0xA3 | 0xC3 | 0xE3 | 0x13 | 0x33 | 0x53 | 0x73
            | 0x93 | 0xB3 | 0xD3 | 0xF3 => {
                let d = self.fetch(bus);
                let v = bus.read(self.dp(d));
                bus.idle();
                let set = v >> (op >> 5) & 1 != 0;
                self.branch(bus, set == (op & 0x10 == 0));
            }
            0x2E => {
                let d = self.fetch(bus);
                let v = bus.read(self.dp(d));
                bus.idle();
                self.branch(bus, self.a != v);
            }
            0xDE => {
                let d = self.fetch(bus);
                bus.idle();
                let v = bus.read(self.dp(d.wrapping_add(self.x)));
                bus.idle();
                self.branch(bus, self.a != v);
            }
            0x6E => {
                let d = self.fetch(bus);
                let addr = self.dp(d);
                let v = bus.read(addr).wrapping_sub(1);
                bus.write(addr, v);
                self.branch(bus, v != 0);
            }
            0xFE => {
                self.dummy(bus);
                bus.idle();
                self.y = self.y.wrapping_sub(1);
                self.branch(bus, self.y != 0);
            }
            // Jumps and calls.
            0x5F => self.pc = self.fetch16(bus),
            0x1F => {
                let addr = self.fetch16(bus);
                bus.idle();
                let at = addr.wrapping_add(self.x as u16);
                let lo = bus.read(at);
                let hi = bus.read(at.wrapping_add(1));
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x3F => {
                let addr = self.fetch16(bus);
                bus.idle();
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                bus.idle();
                bus.idle();
                self.pc = addr;
            }
            0x4F => {
                let up = self.fetch(bus);
                bus.idle();
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                bus.idle();
                self.pc = 0xFF00 | up as u16;
            }
            0x01 | 0x11 | 0x21 | 0x31 | 0x41 | 0x51 | 0x61 | 0x71 | 0x81 | 0x91 | 0xA1 | 0xB1
            | 0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                self.dummy(bus);
                bus.idle();
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                bus.idle();
                let at = 0xFFDE - 2 * (op >> 4) as u16;
                let lo = bus.read(at);
                let hi = bus.read(at + 1);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x0F => {
                self.dummy(bus);
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                self.push(bus, self.psw);
                bus.idle();
                let lo = bus.read(0xFFDE);
                let hi = bus.read(0xFFDF);
                self.pc = u16::from_le_bytes([lo, hi]);
                self.psw = (self.psw | B) & !I;
            }
            0x6F => {
                self.dummy(bus);
                bus.idle();
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x7F => {
                self.dummy(bus);
                bus.idle();
                self.psw = self.pull(bus);
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            // Stack.
            0x0D | 0x2D | 0x4D | 0x6D => {
                self.dummy(bus);
                let v = match op {
                    0x0D => self.psw,
                    0x2D => self.a,
                    0x4D => self.x,
                    _ => self.y,
                };
                self.push(bus, v);
                bus.idle();
            }
            0x8E | 0xAE | 0xCE | 0xEE => {
                self.dummy(bus);
                bus.idle();
                let v = self.pull(bus);
                match op {
                    0x8E => self.psw = v,
                    0xAE => self.a = v,
                    0xCE => self.x = v,
                    _ => self.y = v,
                }
            }
            // SLEEP and STOP.
            0xEF | 0xFF => {
                self.dummy(bus);
                bus.idle();
                self.halted = true;
            }
        }
    }
}
