//! The 65C816 (the 5A22's CPU core), as WDC's W65C816S datasheet describes it: every bus cycle
//! an instruction takes, in order, so the SNES's memory timing and DMA land where they do on the
//! console.

#[cfg(test)]
mod tests;

/// The CPU's view of the console: one call per bus cycle.
pub trait Bus {
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, value: u8);
    /// A cycle the CPU spends inside itself, with nothing on the bus.
    fn idle(&mut self);
    /// Whether an NMI came in time for the instruction just ended to hand over to it; taking it
    /// clears it.
    fn take_nmi(&mut self) -> bool;
    /// Whether the IRQ line was low in time for the instruction just ended to hand over to it.
    fn irq(&self) -> bool;
    /// The internal cycle that ends an instruction of one byte: with an interrupt (an IRQ only
    /// if `irq_on`) about to be taken it reads the next opcode at `next` instead, and takes as
    /// long as a read there.
    fn last_idle(&mut self, _next: u32, _irq_on: bool) {
        self.idle();
    }
    /// One of WAI's cycles while no interrupt has come: a bus that knows no interrupt can come
    /// for a while may run several at once.
    fn wait_idle(&mut self) {
        self.idle();
    }
}

pub const C: u8 = 0x01;
pub const Z: u8 = 0x02;
pub const I: u8 = 0x04;
pub const D: u8 = 0x08;
/// Index registers 8 bits wide; in emulation mode, the B flag a push writes.
pub const X: u8 = 0x10;
/// Accumulator and memory 8 bits wide.
pub const M: u8 = 0x20;
pub const V: u8 = 0x40;
pub const N: u8 = 0x80;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
    Modify,
}

/// Where an operand is: in bank 0 through the direct page or stack, whose second byte wraps
/// inside the bank, or anywhere else, whose second byte may be in the next bank.
#[derive(Clone, Copy)]
struct Ea {
    addr: u32,
    bank0: bool,
}

impl Ea {
    fn long(addr: u32) -> Self {
        Self {
            addr: addr & 0xFF_FFFF,
            bank0: false,
        }
    }

    fn bank0(addr: u16) -> Self {
        Self {
            addr: addr as u32,
            bank0: true,
        }
    }

    fn next(self) -> u32 {
        if self.bank0 {
            (self.addr + 1) & 0xFFFF
        } else {
            (self.addr + 1) & 0xFF_FFFF
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vector {
    Cop,
    Brk,
    Abort,
    Nmi,
    Irq,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub s: u16,
    pub d: u16,
    pub dbr: u8,
    pub pbr: u8,
    pub pc: u16,
    pub p: u8,
    pub e: bool,
    /// Stopped by WAI until an interrupt comes.
    pub waiting: bool,
    /// Whether WAI has waited a cycle for the interrupt: waking from that takes one more.
    pub stalled: bool,
    /// CLI just ran: the IRQ check at its end still goes by the I flag from before it
    /// (Sour's dma_irq_test).
    pub cli_delay: bool,
    /// The instruction just run set I in its last cycle, too late for the interrupt check: an IRQ
    /// can still come in before the next one.
    pub sei_delay: bool,
    /// Stopped by STP until reset.
    pub stopped: bool,
    /// A branch or jump was just taken: the CPU may be in a loop.
    pub jumped: bool,
}

crate::state::snapshot!(Cpu {
    a: u16,
    x: u16,
    y: u16,
    s: u16,
    d: u16,
    dbr: u8,
    pbr: u8,
    pc: u16,
    p: u8,
    e: bool,
    waiting: bool,
    stalled: bool,
    cli_delay: bool,
    sei_delay: bool,
    stopped: bool,
} skip { jumped });

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            s: 0x01FF,
            d: 0,
            dbr: 0,
            pbr: 0,
            pc: 0,
            p: M | X | I,
            e: true,
            waiting: false,
            stalled: false,
            cli_delay: false,
            sei_delay: false,
            stopped: false,
            jumped: false,
        }
    }

    /// The reset sequence: emulation mode, the direct page and banks at 0, and the program at
    /// the reset vector.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.e = true;
        self.p = (self.p | M | X | I) & !D;
        self.x &= 0xFF;
        self.y &= 0xFF;
        self.s = 0x0100 | (self.s & 0xFF);
        self.d = 0;
        self.dbr = 0;
        self.pbr = 0;
        self.waiting = false;
        self.stalled = false;
        self.cli_delay = false;
        self.sei_delay = false;
        self.stopped = false;
        for _ in 0..2 {
            bus.idle();
        }
        for _ in 0..3 {
            bus.read(0x0100 | self.s as u32);
            self.s = 0x0100 | (self.s.wrapping_sub(1) & 0xFF);
        }
        let lo = bus.read(0xFFFC);
        let hi = bus.read(0xFFFD);
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    fn m8(&self) -> bool {
        self.p & M != 0
    }

    fn x8(&self) -> bool {
        self.p & X != 0
    }

    fn flag(&mut self, flag: u8, on: bool) {
        if on {
            self.p |= flag;
        } else {
            self.p &= !flag;
        }
    }

    fn nz8(&mut self, v: u8) {
        self.flag(Z, v == 0);
        self.flag(N, v & 0x80 != 0);
    }

    fn nz16(&mut self, v: u16) {
        self.flag(Z, v == 0);
        self.flag(N, v & 0x8000 != 0);
    }

    fn nz_m(&mut self, v: u16) {
        if self.m8() {
            self.nz8(v as u8);
        } else {
            self.nz16(v);
        }
    }

    fn nz_x(&mut self, v: u16) {
        if self.x8() {
            self.nz8(v as u8);
        } else {
            self.nz16(v);
        }
    }

    /// Sets P, keeping what emulation mode and 8-bit index registers force.
    fn set_p(&mut self, p: u8) {
        self.p = if self.e { p | M | X } else { p };
        if self.p & X != 0 {
            self.x &= 0xFF;
            self.y &= 0xFF;
        }
    }

    fn set_a_m(&mut self, v: u16) {
        if self.m8() {
            self.a = (self.a & 0xFF00) | (v & 0xFF);
        } else {
            self.a = v;
        }
    }

    fn a_m(&self) -> u16 {
        if self.m8() { self.a & 0xFF } else { self.a }
    }

    fn set_index(&self, v: u16) -> u16 {
        if self.x8() { v & 0xFF } else { v }
    }

    #[inline(always)]
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read((self.pbr as u32) << 16 | self.pc as u32);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline(always)]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn read_m(&mut self, bus: &mut impl Bus, ea: Ea) -> u16 {
        let lo = bus.read(ea.addr) as u16;
        if self.m8() {
            return lo;
        }
        lo | (bus.read(ea.next()) as u16) << 8
    }

    #[inline(always)]
    fn read_x(&mut self, bus: &mut impl Bus, ea: Ea) -> u16 {
        let lo = bus.read(ea.addr) as u16;
        if self.x8() {
            return lo;
        }
        lo | (bus.read(ea.next()) as u16) << 8
    }

    #[inline(always)]
    fn write_m(&mut self, bus: &mut impl Bus, ea: Ea, v: u16) {
        bus.write(ea.addr, v as u8);
        if !self.m8() {
            bus.write(ea.next(), (v >> 8) as u8);
        }
    }

    #[inline(always)]
    fn write_x(&mut self, bus: &mut impl Bus, ea: Ea, v: u16) {
        bus.write(ea.addr, v as u8);
        if !self.x8() {
            bus.write(ea.next(), (v >> 8) as u8);
        }
    }

    // The stack: in emulation mode the instructions the 6502 has keep S in page 1; the 65C816's
    // own run on past it, and S is put back in page 1 once they end.

    #[inline(always)]
    fn push(&mut self, bus: &mut impl Bus, v: u8) {
        bus.write(self.s as u32, v);
        self.s = if self.e {
            0x0100 | (self.s.wrapping_sub(1) & 0xFF)
        } else {
            self.s.wrapping_sub(1)
        };
    }

    #[inline(always)]
    fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.s = if self.e {
            0x0100 | (self.s.wrapping_add(1) & 0xFF)
        } else {
            self.s.wrapping_add(1)
        };
        bus.read(self.s as u32)
    }

    fn push_new(&mut self, bus: &mut impl Bus, v: u8) {
        bus.write(self.s as u32, v);
        self.s = self.s.wrapping_sub(1);
    }

    fn pull_new(&mut self, bus: &mut impl Bus) -> u8 {
        self.s = self.s.wrapping_add(1);
        bus.read(self.s as u32)
    }

    fn fix_s(&mut self) {
        if self.e {
            self.s = 0x0100 | (self.s & 0xFF);
        }
    }

    // Addressing.

    /// The direct page at `offset`: in emulation mode with the page on a page boundary, the
    /// offset wraps in that page, as the 6502's zero page.
    fn dp(&self, offset: u16) -> u16 {
        if self.e && self.d & 0xFF == 0 {
            self.d | (offset & 0xFF)
        } else {
            self.d.wrapping_add(offset)
        }
    }

    #[inline(always)]
    fn dp_operand(&mut self, bus: &mut impl Bus) -> u16 {
        let op = self.fetch(bus) as u16;
        if self.d & 0xFF != 0 {
            bus.idle();
        }
        op
    }

    #[inline(always)]
    fn pointer(&mut self, bus: &mut impl Bus, at: u16) -> u16 {
        let lo = bus.read(self.dp(at) as u32);
        let hi = bus.read(self.dp(at.wrapping_add(1)) as u32);
        u16::from_le_bytes([lo, hi])
    }

    /// A pointer the 65C816 added, which runs on through the bank whatever the mode.
    fn pointer_new(&mut self, bus: &mut impl Bus, at: u16) -> u32 {
        let base = self.d.wrapping_add(at);
        let lo = bus.read(base as u32);
        let hi = bus.read(base.wrapping_add(1) as u32);
        let bank = bus.read(base.wrapping_add(2) as u32);
        u32::from_le_bytes([lo, hi, bank, 0])
    }

    #[inline(always)]
    fn indexed(&mut self, bus: &mut impl Bus, base: u32, index: u16, kind: Kind) -> Ea {
        let addr = (base + index as u32) & 0xFF_FFFF;
        if kind != Kind::Read || !self.x8() || (base ^ addr) & 0xFF00 != 0 {
            bus.idle();
        }
        Ea::long(addr)
    }

    #[inline(always)]
    fn ea(&mut self, bus: &mut impl Bus, mode: Mode, kind: Kind) -> Ea {
        let dbr = (self.dbr as u32) << 16;
        match mode {
            Mode::Dp => {
                let op = self.dp_operand(bus);
                Ea::bank0(self.dp(op))
            }
            Mode::DpX | Mode::DpY => {
                let op = self.dp_operand(bus);
                bus.idle();
                let index = if mode == Mode::DpX { self.x } else { self.y };
                Ea::bank0(self.dp(op.wrapping_add(index)))
            }
            Mode::DpInd => {
                let op = self.dp_operand(bus);
                let ptr = self.pointer(bus, op);
                Ea::long(dbr | ptr as u32)
            }
            Mode::DpIndX => {
                let op = self.dp_operand(bus);
                bus.idle();
                let at = op.wrapping_add(self.x);
                let ptr = if self.e && self.d & 0xFF != 0 {
                    // Emulation mode with the direct page off a page boundary: the pointer's
                    // low byte is past the page as usual, but its high byte is the next byte in
                    // the same page (seen on hardware; the 65C816's manual doesn't say).
                    let lo_at = self.d.wrapping_add(at);
                    let hi_at = (lo_at & 0xFF00) | (lo_at.wrapping_add(1) & 0xFF);
                    let lo = bus.read(lo_at as u32);
                    let hi = bus.read(hi_at as u32);
                    u16::from_le_bytes([lo, hi])
                } else {
                    self.pointer(bus, at)
                };
                Ea::long(dbr | ptr as u32)
            }
            Mode::DpIndY => {
                let op = self.dp_operand(bus);
                let ptr = self.pointer(bus, op);
                self.indexed(bus, dbr | ptr as u32, self.y, kind)
            }
            Mode::DpIndLong => {
                let op = self.dp_operand(bus);
                Ea::long(self.pointer_new(bus, op))
            }
            Mode::DpIndLongY => {
                let op = self.dp_operand(bus);
                let ptr = self.pointer_new(bus, op);
                Ea::long(ptr + self.y as u32)
            }
            Mode::Abs => {
                let addr = self.fetch16(bus);
                Ea::long(dbr | addr as u32)
            }
            Mode::AbsX | Mode::AbsY => {
                let addr = self.fetch16(bus);
                let index = if mode == Mode::AbsX { self.x } else { self.y };
                self.indexed(bus, dbr | addr as u32, index, kind)
            }
            Mode::Long | Mode::LongX => {
                let addr = self.fetch16(bus) as u32;
                let bank = self.fetch(bus) as u32;
                let index = if mode == Mode::LongX { self.x as u32 } else { 0 };
                Ea::long((bank << 16 | addr) + index)
            }
            Mode::Sr => {
                let op = self.fetch(bus) as u16;
                bus.idle();
                Ea::bank0(self.s.wrapping_add(op))
            }
            Mode::SrIndY => {
                let op = self.fetch(bus) as u16;
                bus.idle();
                let at = self.s.wrapping_add(op);
                let lo = bus.read(at as u32);
                let hi = bus.read(at.wrapping_add(1) as u32);
                bus.idle();
                Ea::long((dbr | u16::from_le_bytes([lo, hi]) as u32) + self.y as u32)
            }
        }
    }

    /// The operand of an instruction on A: immediate, or read from memory.
    #[inline(always)]
    fn operand_m(&mut self, bus: &mut impl Bus, mode: Option<Mode>) -> u16 {
        match mode {
            None => {
                if self.m8() {
                    self.fetch(bus) as u16
                } else {
                    self.fetch16(bus)
                }
            }
            Some(mode) => {
                let ea = self.ea(bus, mode, Kind::Read);
                self.read_m(bus, ea)
            }
        }
    }

    #[inline(always)]
    fn operand_x(&mut self, bus: &mut impl Bus, mode: Option<Mode>) -> u16 {
        match mode {
            None => {
                if self.x8() {
                    self.fetch(bus) as u16
                } else {
                    self.fetch16(bus)
                }
            }
            Some(mode) => {
                let ea = self.ea(bus, mode, Kind::Read);
                self.read_x(bus, ea)
            }
        }
    }

    /// Reads, changes and writes back memory: the 16-bit value's high byte first on the way
    /// back, and in emulation mode the 6502's write of the old value in the cycle between.
    #[inline(always)]
    fn modify(&mut self, bus: &mut impl Bus, mode: Mode, f: fn(&mut Self, u16) -> u16) {
        let ea = self.ea(bus, mode, Kind::Modify);
        let v = self.read_m(bus, ea);
        if self.e {
            bus.write(ea.addr, v as u8);
        } else {
            bus.idle();
        }
        let r = f(self, v);
        if !self.m8() {
            bus.write(ea.next(), (r >> 8) as u8);
        }
        bus.write(ea.addr, r as u8);
    }

    #[inline(always)]
    fn store_m(&mut self, bus: &mut impl Bus, mode: Mode, v: u16) {
        let ea = self.ea(bus, mode, Kind::Write);
        self.write_m(bus, ea, v);
    }

    #[inline(always)]
    fn store_x(&mut self, bus: &mut impl Bus, mode: Mode, v: u16) {
        let ea = self.ea(bus, mode, Kind::Write);
        self.write_x(bus, ea, v);
    }

    // Arithmetic.

    fn adc(&mut self, v: u16) {
        let carry = (self.p & C) as u32;
        let (bits, a) = if self.m8() { (8, self.a & 0xFF) } else { (16, self.a) };
        let sign = 1u32 << (bits - 1);
        let (a, b) = (a as u32, v as u32);
        let r = if self.p & D == 0 {
            let r = a + b + carry;
            self.flag(V, !(a ^ b) & (a ^ r) & sign != 0);
            self.flag(C, r >> bits != 0);
            r
        } else {
            let mut r = 0;
            let mut c = carry;
            let mut unadjusted = 0;
            for shift in (0..bits).step_by(4) {
                let mut n = (a >> shift & 0xF) + (b >> shift & 0xF) + c;
                unadjusted = r | (n & 0xF) << shift;
                if n > 9 {
                    n += 6;
                }
                c = (n > 0xF) as u32;
                r |= (n & 0xF) << shift;
            }
            self.flag(V, !(a ^ b) & (a ^ unadjusted) & sign != 0);
            self.flag(C, c != 0);
            r
        };
        self.set_a_m(r as u16);
        self.nz_m(r as u16);
    }

    fn sbc(&mut self, v: u16) {
        let carry = (self.p & C) as u32;
        let (bits, a) = if self.m8() { (8, self.a & 0xFF) } else { (16, self.a) };
        let mask = (1u32 << bits) - 1;
        let sign = 1u32 << (bits - 1);
        let (a, b) = (a as u32, !v as u32 & mask);
        let r = if self.p & D == 0 {
            let r = a + b + carry;
            self.flag(V, !(a ^ b) & (a ^ r) & sign != 0);
            self.flag(C, r >> bits != 0);
            r
        } else {
            let mut r = 0;
            let mut c = carry;
            let mut unadjusted = 0;
            for shift in (0..bits).step_by(4) {
                let mut n = (a >> shift & 0xF) + (b >> shift & 0xF) + c;
                unadjusted = r | (n & 0xF) << shift;
                c = (n > 0xF) as u32;
                if c == 0 {
                    n = n.wrapping_sub(6);
                }
                r |= (n & 0xF) << shift;
            }
            self.flag(V, !(a ^ b) & (a ^ unadjusted) & sign != 0);
            self.flag(C, c != 0);
            r
        };
        self.set_a_m(r as u16);
        self.nz_m(r as u16);
    }

    fn compare(&mut self, reg: u16, v: u16, wide: bool) {
        if wide {
            self.flag(C, reg >= v);
            self.nz16(reg.wrapping_sub(v));
        } else {
            let (reg, v) = (reg as u8, v as u8);
            self.flag(C, reg >= v);
            self.nz8(reg.wrapping_sub(v));
        }
    }

    fn bit(&mut self, v: u16, immediate: bool) {
        let a = self.a_m();
        self.flag(Z, a & v == 0);
        if !immediate {
            if self.m8() {
                self.flag(N, v & 0x80 != 0);
                self.flag(V, v & 0x40 != 0);
            } else {
                self.flag(N, v & 0x8000 != 0);
                self.flag(V, v & 0x4000 != 0);
            }
        }
    }

    fn sign_m(&self) -> u16 {
        if self.m8() { 0x80 } else { 0x8000 }
    }

    fn asl(&mut self, v: u16) -> u16 {
        self.flag(C, v & self.sign_m() != 0);
        let r = v << 1;
        self.nz_m(r);
        r
    }

    fn lsr(&mut self, v: u16) -> u16 {
        self.flag(C, v & 1 != 0);
        let r = v >> 1;
        self.nz_m(r);
        r
    }

    fn rol(&mut self, v: u16) -> u16 {
        let carry = (self.p & C) as u16;
        self.flag(C, v & self.sign_m() != 0);
        let r = v << 1 | carry;
        self.nz_m(r);
        r
    }

    fn ror(&mut self, v: u16) -> u16 {
        let carry = if self.p & C != 0 { self.sign_m() } else { 0 };
        self.flag(C, v & 1 != 0);
        let r = v >> 1 | carry;
        self.nz_m(r);
        r
    }

    fn inc(&mut self, v: u16) -> u16 {
        let r = v.wrapping_add(1);
        self.nz_m(r);
        r
    }

    fn dec(&mut self, v: u16) -> u16 {
        let r = v.wrapping_sub(1);
        self.nz_m(r);
        r
    }

    fn tsb(&mut self, v: u16) -> u16 {
        let a = self.a_m();
        self.flag(Z, a & v == 0);
        v | a
    }

    fn trb(&mut self, v: u16) -> u16 {
        let a = self.a_m();
        self.flag(Z, a & v == 0);
        v & !a
    }

    fn accumulator(&mut self, bus: &mut impl Bus, f: fn(&mut Self, u16) -> u16) {
        self.last_idle(bus);
        let r = f(self, self.a_m());
        self.set_a_m(r);
    }

    fn at_pc(&self) -> u32 {
        (self.pbr as u32) << 16 | self.pc as u32
    }

    /// I was changed from what it is in `was` in an instruction's last cycle: the check for an
    /// IRQ before the next one still goes by the old value (byuu's test_irq).
    fn i_late(&mut self, was: u8) {
        self.cli_delay = was & !self.p & I != 0;
        self.sei_delay = !was & self.p & I != 0;
    }

    fn last_idle(&mut self, bus: &mut impl Bus) {
        bus.last_idle(self.at_pc(), self.p & I == 0);
    }

    fn branch(&mut self, bus: &mut impl Bus, taken: bool) {
        let offset = self.fetch(bus) as i8;
        if !taken {
            return;
        }
        bus.idle();
        let target = self.pc.wrapping_add(offset as u16);
        if self.e && (target ^ self.pc) & 0xFF00 != 0 {
            bus.idle();
        }
        self.pc = target;
        self.jumped = true;
    }

    fn transfer_x(&mut self, bus: &mut impl Bus, v: u16) -> u16 {
        self.last_idle(bus);
        let r = self.set_index(v);
        self.nz_x(r);
        r
    }

    /// An interrupt or BRK/COP: the return address and P on the stack, then the vector.
    pub fn interrupt(&mut self, bus: &mut impl Bus, vector: Vector) {
        let software = matches!(vector, Vector::Brk | Vector::Cop);
        if !self.e {
            self.push(bus, self.pbr);
        }
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        let p = if self.e && !software && vector != Vector::Abort {
            self.p & !X
        } else {
            self.p
        };
        self.push(bus, p);
        self.p = (self.p | I) & !D;
        self.pbr = 0;
        let at: u32 = match (vector, self.e) {
            (Vector::Cop, false) => 0xFFE4,
            (Vector::Brk, false) => 0xFFE6,
            (Vector::Abort, false) => 0xFFE8,
            (Vector::Nmi, false) => 0xFFEA,
            (Vector::Irq, false) => 0xFFEE,
            (Vector::Cop, true) => 0xFFF4,
            (Vector::Abort, true) => 0xFFF8,
            (Vector::Nmi, true) => 0xFFFA,
            (Vector::Brk | Vector::Irq, true) => 0xFFFE,
        };
        let lo = bus.read(at);
        let hi = bus.read(at + 1);
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    /// Runs one instruction, or hands over to an interrupt, or waits a cycle while stopped.
    pub fn step(&mut self, bus: &mut impl Bus) {
        if self.stopped {
            bus.idle();
            return;
        }
        if self.waiting {
            let nmi = bus.take_nmi();
            if nmi || bus.irq() {
                self.waiting = false;
                if std::mem::take(&mut self.stalled) {
                    bus.idle();
                }
                let vector = if nmi { Vector::Nmi } else { Vector::Irq };
                if nmi || self.p & I == 0 {
                    self.hardware_interrupt(bus, vector);
                }
                return;
            }
            self.stalled = true;
            bus.wait_idle();
            return;
        }
        let masked = if self.p & I == 0 {
            std::mem::take(&mut self.cli_delay)
        } else {
            !std::mem::take(&mut self.sei_delay)
        };
        if bus.take_nmi() {
            self.hardware_interrupt(bus, Vector::Nmi);
            return;
        }
        if !masked && bus.irq() {
            self.hardware_interrupt(bus, Vector::Irq);
            return;
        }
        let op = self.fetch(bus);
        self.execute(bus, op);
    }

    /// The opcode at the program counter is read and thrown away, then a cycle inside the CPU.
    fn hardware_interrupt(&mut self, bus: &mut impl Bus, vector: Vector) {
        bus.read(self.at_pc());
        bus.idle();
        self.interrupt(bus, vector);
    }

    /// Runs the instruction whose opcode was just fetched.
    pub fn execute(&mut self, bus: &mut impl Bus, op: u8) {
        use Mode::*;
        // The addressing mode of the eight ALU groups' opcodes ending in 1, 3, 5, 7, 9, D, F
        // (and 2 for (dp)), by the opcode's low five bits.
        const ALU: [Option<Mode>; 32] = [
            None,
            Some(DpIndX),
            None,
            Some(Sr),
            None,
            Some(Dp),
            None,
            Some(DpIndLong),
            None,
            None, // immediate
            None,
            None,
            None,
            Some(Abs),
            None,
            Some(Long),
            None,
            Some(DpIndY),
            Some(DpInd),
            Some(SrIndY),
            None,
            Some(DpX),
            None,
            Some(DpIndLongY),
            None,
            Some(AbsY),
            None,
            None,
            None,
            Some(AbsX),
            None,
            Some(LongX),
        ];
        let alu = |op: u8| ALU[(op & 0x1F) as usize];
        match op {
            // ORA, AND, EOR, ADC, LDA, CMP, SBC
            0x01 | 0x03 | 0x05 | 0x07 | 0x09 | 0x0D | 0x0F | 0x11 | 0x12 | 0x13 | 0x15 | 0x17
            | 0x19 | 0x1D | 0x1F => {
                let v = self.operand_m(bus, alu(op));
                let r = self.a_m() | v;
                self.set_a_m(r);
                self.nz_m(r);
            }
            0x21 | 0x23 | 0x25 | 0x27 | 0x29 | 0x2D | 0x2F | 0x31 | 0x32 | 0x33 | 0x35 | 0x37
            | 0x39 | 0x3D | 0x3F => {
                let v = self.operand_m(bus, alu(op));
                let r = self.a_m() & v;
                self.set_a_m(r);
                self.nz_m(r);
            }
            0x41 | 0x43 | 0x45 | 0x47 | 0x49 | 0x4D | 0x4F | 0x51 | 0x52 | 0x53 | 0x55 | 0x57
            | 0x59 | 0x5D | 0x5F => {
                let v = self.operand_m(bus, alu(op));
                let r = self.a_m() ^ v;
                self.set_a_m(r);
                self.nz_m(r);
            }
            0x61 | 0x63 | 0x65 | 0x67 | 0x69 | 0x6D | 0x6F | 0x71 | 0x72 | 0x73 | 0x75 | 0x77
            | 0x79 | 0x7D | 0x7F => {
                let v = self.operand_m(bus, alu(op));
                self.adc(v);
            }
            0xA1 | 0xA3 | 0xA5 | 0xA7 | 0xA9 | 0xAD | 0xAF | 0xB1 | 0xB2 | 0xB3 | 0xB5 | 0xB7
            | 0xB9 | 0xBD | 0xBF => {
                let v = self.operand_m(bus, alu(op));
                self.set_a_m(v);
                self.nz_m(v);
            }
            0xC1 | 0xC3 | 0xC5 | 0xC7 | 0xC9 | 0xCD | 0xCF | 0xD1 | 0xD2 | 0xD3 | 0xD5 | 0xD7
            | 0xD9 | 0xDD | 0xDF => {
                let v = self.operand_m(bus, alu(op));
                self.compare(self.a, v, !self.m8());
            }
            0xE1 | 0xE3 | 0xE5 | 0xE7 | 0xE9 | 0xED | 0xEF | 0xF1 | 0xF2 | 0xF3 | 0xF5 | 0xF7
            | 0xF9 | 0xFD | 0xFF => {
                let v = self.operand_m(bus, alu(op));
                self.sbc(v);
            }
            // STA
            0x81 | 0x83 | 0x85 | 0x87 | 0x8D | 0x8F | 0x91 | 0x92 | 0x93 | 0x95 | 0x97 | 0x99
            | 0x9D | 0x9F => {
                let mode = alu(op).unwrap();
                self.store_m(bus, mode, self.a);
            }
            // STZ
            0x64 => self.store_m(bus, Dp, 0),
            0x74 => self.store_m(bus, DpX, 0),
            0x9C => self.store_m(bus, Abs, 0),
            0x9E => self.store_m(bus, AbsX, 0),
            // STX, STY
            0x86 => self.store_x(bus, Dp, self.x),
            0x96 => self.store_x(bus, DpY, self.x),
            0x8E => self.store_x(bus, Abs, self.x),
            0x84 => self.store_x(bus, Dp, self.y),
            0x94 => self.store_x(bus, DpX, self.y),
            0x8C => self.store_x(bus, Abs, self.y),
            // LDX, LDY
            0xA2 | 0xA6 | 0xB6 | 0xAE | 0xBE => {
                let mode = match op {
                    0xA2 => None,
                    0xA6 => Some(Dp),
                    0xB6 => Some(DpY),
                    0xAE => Some(Abs),
                    _ => Some(AbsY),
                };
                self.x = self.operand_x(bus, mode);
                self.nz_x(self.x);
            }
            0xA0 | 0xA4 | 0xB4 | 0xAC | 0xBC => {
                let mode = match op {
                    0xA0 => None,
                    0xA4 => Some(Dp),
                    0xB4 => Some(DpX),
                    0xAC => Some(Abs),
                    _ => Some(AbsX),
                };
                self.y = self.operand_x(bus, mode);
                self.nz_x(self.y);
            }
            // CPX, CPY
            0xE0 | 0xE4 | 0xEC => {
                let mode = match op {
                    0xE0 => None,
                    0xE4 => Some(Dp),
                    _ => Some(Abs),
                };
                let v = self.operand_x(bus, mode);
                self.compare(self.x, v, !self.x8());
            }
            0xC0 | 0xC4 | 0xCC => {
                let mode = match op {
                    0xC0 => None,
                    0xC4 => Some(Dp),
                    _ => Some(Abs),
                };
                let v = self.operand_x(bus, mode);
                self.compare(self.y, v, !self.x8());
            }
            // BIT
            0x89 => {
                let v = self.operand_m(bus, None);
                self.bit(v, true);
            }
            0x24 | 0x34 | 0x2C | 0x3C => {
                let mode = match op {
                    0x24 => Dp,
                    0x34 => DpX,
                    0x2C => Abs,
                    _ => AbsX,
                };
                let v = self.operand_m(bus, Some(mode));
                self.bit(v, false);
            }
            // Read-modify-write on memory.
            0x06 | 0x16 | 0x0E | 0x1E | 0x26 | 0x36 | 0x2E | 0x3E | 0x46 | 0x56 | 0x4E | 0x5E
            | 0x66 | 0x76 | 0x6E | 0x7E | 0xC6 | 0xD6 | 0xCE | 0xDE | 0xE6 | 0xF6 | 0xEE | 0xFE
            | 0x04 | 0x0C | 0x14 | 0x1C => {
                let mode = match op & 0x1F {
                    0x06 | 0x04 => Dp,
                    0x16 => DpX,
                    0x0E | 0x0C => Abs,
                    0x14 => Dp,
                    0x1C => Abs,
                    _ => AbsX,
                };
                let f: fn(&mut Self, u16) -> u16 = match op {
                    0x06 | 0x16 | 0x0E | 0x1E => Self::asl,
                    0x26 | 0x36 | 0x2E | 0x3E => Self::rol,
                    0x46 | 0x56 | 0x4E | 0x5E => Self::lsr,
                    0x66 | 0x76 | 0x6E | 0x7E => Self::ror,
                    0xC6 | 0xD6 | 0xCE | 0xDE => Self::dec,
                    0xE6 | 0xF6 | 0xEE | 0xFE => Self::inc,
                    0x04 | 0x0C => Self::tsb,
                    _ => Self::trb,
                };
                self.modify(bus, mode, f);
            }
            0x0A => self.accumulator(bus, Self::asl),
            0x2A => self.accumulator(bus, Self::rol),
            0x4A => self.accumulator(bus, Self::lsr),
            0x6A => self.accumulator(bus, Self::ror),
            0x1A => self.accumulator(bus, Self::inc),
            0x3A => self.accumulator(bus, Self::dec),
            // INX, INY, DEX, DEY
            0xE8 => self.x = self.transfer_x(bus, self.x.wrapping_add(1)),
            0xC8 => self.y = self.transfer_x(bus, self.y.wrapping_add(1)),
            0xCA => self.x = self.transfer_x(bus, self.x.wrapping_sub(1)),
            0x88 => self.y = self.transfer_x(bus, self.y.wrapping_sub(1)),
            // Transfers.
            0xAA => self.x = self.transfer_x(bus, self.a),
            0xA8 => self.y = self.transfer_x(bus, self.a),
            0xBA => self.x = self.transfer_x(bus, self.s),
            0x9B => self.y = self.transfer_x(bus, self.x),
            0xBB => self.x = self.transfer_x(bus, self.y),
            0x8A | 0x98 => {
                self.last_idle(bus);
                let v = if op == 0x8A { self.x } else { self.y };
                self.set_a_m(v);
                self.nz_m(v);
            }
            0x9A => {
                self.last_idle(bus);
                self.s = if self.e { 0x0100 | (self.x & 0xFF) } else { self.x };
            }
            0x5B => {
                self.last_idle(bus);
                self.d = self.a;
                self.nz16(self.a);
            }
            0x7B => {
                self.last_idle(bus);
                self.a = self.d;
                self.nz16(self.a);
            }
            0x1B => {
                self.last_idle(bus);
                self.s = if self.e { 0x0100 | (self.a & 0xFF) } else { self.a };
            }
            0x3B => {
                self.last_idle(bus);
                self.a = self.s;
                self.nz16(self.a);
            }
            0xEB => {
                bus.idle();
                bus.idle();
                self.a = self.a.swap_bytes();
                self.nz8(self.a as u8);
            }
            // Flags.
            0x18 | 0x38 | 0x58 | 0x78 | 0xB8 | 0xD8 | 0xF8 => {
                self.last_idle(bus);
                let (flag, on) = match op {
                    0x18 => (C, false),
                    0x38 => (C, true),
                    0x58 => (I, false),
                    0x78 => (I, true),
                    0xB8 => (V, false),
                    0xD8 => (D, false),
                    _ => (D, true),
                };
                let was = self.p;
                self.flag(flag, on);
                self.i_late(was);
            }
            0xC2 | 0xE2 => {
                let mask = self.fetch(bus);
                bus.idle();
                let was = self.p;
                self.set_p(if op == 0xC2 { was & !mask } else { was | mask });
                self.i_late(was);
            }
            0xFB => {
                self.last_idle(bus);
                let carry = self.p & C != 0;
                self.flag(C, self.e);
                self.e = carry;
                if self.e {
                    self.set_p(self.p | M | X);
                    self.s = 0x0100 | (self.s & 0xFF);
                }
            }
            // Branches.
            0x10 => self.branch(bus, self.p & N == 0),
            0x30 => self.branch(bus, self.p & N != 0),
            0x50 => self.branch(bus, self.p & V == 0),
            0x70 => self.branch(bus, self.p & V != 0),
            0x90 => self.branch(bus, self.p & C == 0),
            0xB0 => self.branch(bus, self.p & C != 0),
            0xD0 => self.branch(bus, self.p & Z == 0),
            0xF0 => self.branch(bus, self.p & Z != 0),
            0x80 => self.branch(bus, true),
            0x82 => {
                let offset = self.fetch16(bus);
                bus.idle();
                self.pc = self.pc.wrapping_add(offset);
                self.jumped = true;
            }
            // Jumps and calls.
            0x4C => {
                self.pc = self.fetch16(bus);
                self.jumped = true;
            }
            0x5C => {
                let addr = self.fetch16(bus);
                self.pbr = self.fetch(bus);
                self.pc = addr;
            }
            0x6C => {
                let at = self.fetch16(bus);
                let lo = bus.read(at as u32);
                let hi = bus.read(at.wrapping_add(1) as u32);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x7C => {
                let base = self.fetch16(bus);
                bus.idle();
                let at = base.wrapping_add(self.x);
                let bank = (self.pbr as u32) << 16;
                let lo = bus.read(bank | at as u32);
                let hi = bus.read(bank | at.wrapping_add(1) as u32);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0xDC => {
                let at = self.fetch16(bus);
                let lo = bus.read(at as u32);
                let hi = bus.read(at.wrapping_add(1) as u32);
                let bank = bus.read(at.wrapping_add(2) as u32);
                self.pc = u16::from_le_bytes([lo, hi]);
                self.pbr = bank;
            }
            0x20 => {
                let addr = self.fetch16(bus);
                bus.idle();
                let ret = self.pc.wrapping_sub(1);
                self.push(bus, (ret >> 8) as u8);
                self.push(bus, ret as u8);
                self.pc = addr;
            }
            0xFC => {
                let lo = self.fetch(bus);
                self.push_new(bus, (self.pc >> 8) as u8);
                self.push_new(bus, self.pc as u8);
                let hi = self.fetch(bus);
                bus.idle();
                let at = u16::from_le_bytes([lo, hi]).wrapping_add(self.x);
                let bank = (self.pbr as u32) << 16;
                let lo = bus.read(bank | at as u32);
                let hi = bus.read(bank | at.wrapping_add(1) as u32);
                self.pc = u16::from_le_bytes([lo, hi]);
                self.fix_s();
            }
            0x22 => {
                let addr = self.fetch16(bus);
                self.push_new(bus, self.pbr);
                bus.idle();
                let bank = self.fetch(bus);
                let ret = self.pc.wrapping_sub(1);
                self.push_new(bus, (ret >> 8) as u8);
                self.push_new(bus, ret as u8);
                self.pc = addr;
                self.pbr = bank;
                self.fix_s();
            }
            0x60 => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                bus.idle();
                self.pc = u16::from_le_bytes([lo, hi]).wrapping_add(1);
            }
            0x6B => {
                bus.idle();
                bus.idle();
                let lo = self.pull_new(bus);
                let hi = self.pull_new(bus);
                self.pbr = self.pull_new(bus);
                self.pc = u16::from_le_bytes([lo, hi]).wrapping_add(1);
                self.fix_s();
            }
            0x40 => {
                bus.idle();
                bus.idle();
                let p = self.pull(bus);
                self.set_p(p);
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
                if !self.e {
                    self.pbr = self.pull(bus);
                }
            }
            0x00 | 0x02 => {
                self.fetch(bus);
                let vector = if op == 0x00 { Vector::Brk } else { Vector::Cop };
                self.interrupt(bus, vector);
            }
            // Stack.
            0x48 => {
                bus.idle();
                if !self.m8() {
                    self.push(bus, (self.a >> 8) as u8);
                }
                self.push(bus, self.a as u8);
            }
            0xDA | 0x5A => {
                bus.idle();
                let v = if op == 0xDA { self.x } else { self.y };
                if !self.x8() {
                    self.push(bus, (v >> 8) as u8);
                }
                self.push(bus, v as u8);
            }
            0x08 => {
                bus.idle();
                self.push(bus, self.p);
            }
            0x8B => {
                bus.idle();
                self.push(bus, self.dbr);
            }
            0x4B => {
                bus.idle();
                self.push(bus, self.pbr);
            }
            0x0B => {
                bus.idle();
                self.push_new(bus, (self.d >> 8) as u8);
                self.push_new(bus, self.d as u8);
                self.fix_s();
            }
            0x68 => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus) as u16;
                let v = if self.m8() {
                    lo
                } else {
                    lo | (self.pull(bus) as u16) << 8
                };
                self.set_a_m(v);
                self.nz_m(v);
            }
            0xFA | 0x7A => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus) as u16;
                let v = if self.x8() {
                    lo
                } else {
                    lo | (self.pull(bus) as u16) << 8
                };
                self.nz_x(v);
                if op == 0xFA {
                    self.x = v;
                } else {
                    self.y = v;
                }
            }
            0x28 => {
                bus.idle();
                bus.idle();
                let p = self.pull(bus);
                let was = self.p;
                self.set_p(p);
                self.i_late(was);
            }
            0xAB => {
                bus.idle();
                bus.idle();
                self.dbr = self.pull_new(bus);
                self.nz8(self.dbr);
                self.fix_s();
            }
            0x2B => {
                bus.idle();
                bus.idle();
                let lo = self.pull_new(bus);
                let hi = self.pull_new(bus);
                self.d = u16::from_le_bytes([lo, hi]);
                self.nz16(self.d);
                self.fix_s();
            }
            0xF4 => {
                let v = self.fetch16(bus);
                self.push_new(bus, (v >> 8) as u8);
                self.push_new(bus, v as u8);
                self.fix_s();
            }
            0xD4 => {
                let op = self.dp_operand(bus);
                let base = self.d.wrapping_add(op);
                let lo = bus.read(base as u32);
                let hi = bus.read(base.wrapping_add(1) as u32);
                self.push_new(bus, hi);
                self.push_new(bus, lo);
                self.fix_s();
            }
            0x62 => {
                let offset = self.fetch16(bus);
                bus.idle();
                let v = self.pc.wrapping_add(offset);
                self.push_new(bus, (v >> 8) as u8);
                self.push_new(bus, v as u8);
                self.fix_s();
            }
            // Block moves: one byte per run, the instruction run again until A wraps.
            0x54 | 0x44 => {
                let dst = self.fetch(bus);
                let src = self.fetch(bus);
                self.dbr = dst;
                let v = bus.read((src as u32) << 16 | self.x as u32);
                bus.write((dst as u32) << 16 | self.y as u32, v);
                bus.idle();
                bus.idle();
                if op == 0x54 {
                    self.x = self.set_index(self.x.wrapping_add(1));
                    self.y = self.set_index(self.y.wrapping_add(1));
                } else {
                    self.x = self.set_index(self.x.wrapping_sub(1));
                    self.y = self.set_index(self.y.wrapping_sub(1));
                }
                self.a = self.a.wrapping_sub(1);
                if self.a != 0xFFFF {
                    self.pc = self.pc.wrapping_sub(3);
                }
            }
            // Others.
            0xEA => self.last_idle(bus),
            // WDM reads its operand byte, which does nothing: it takes a read's time (byuu's
            // test_hdmatiming, checked on hardware).
            0x42 => {
                self.fetch(bus);
            }
            0xCB => {
                bus.idle();
                bus.idle();
                self.waiting = true;
            }
            0xDB => {
                bus.idle();
                bus.idle();
                self.stopped = true;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Dp,
    DpX,
    DpY,
    DpInd,
    DpIndX,
    DpIndY,
    DpIndLong,
    DpIndLongY,
    Abs,
    AbsX,
    AbsY,
    Long,
    LongX,
    Sr,
    SrIndY,
}
