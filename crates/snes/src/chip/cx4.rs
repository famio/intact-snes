//! Capcom's CX4 (a Hitachi HG51B169): a 24-bit CPU that runs 16-bit opcodes from the
//! cartridge's ROM, with 3 KiB of RAM the console shares and a 3 KiB table ROM of its own.
//! After fullsnes's "SNES Cart Capcom CX4" chapters; what they leave unknown (timings, some
//! flags) is filled in the plainest way.

/// The chip's table ROM: 1024 24-bit values, from a dump of the chip or else from the formulas
/// fullsnes gives for each table, rounded down. The byte sum is the one Rockman X2 expects.
pub fn data_rom(dump: Option<&[u8]>) -> Vec<u32> {
    if let Some(d) = dump.filter(|d| d.len() >= 3072) {
        return (0..1024).map(|i| u32::from_le_bytes([d[i * 3], d[i * 3 + 1], d[i * 3 + 2], 0])).collect();
    }
    let max = 0xFF_FFFFu32 as f64;
    // The nudge keeps a whole number whole: tan 45 degrees comes out just below 1. No other
    // entry is this close to the next whole number.
    let clamp = |v: f64| (v + 1e-6).clamp(0.0, max) as u32;
    let degrees = |i: usize| (i as f64) * 90.0 / 128.0;
    let mut t = Vec::with_capacity(1024);
    t.extend((0..256).map(|i| if i == 0 { 0xFF_FFFF } else { 0x80_0000 / i as u32 }));
    t.extend((0..256).map(|i| clamp((i as f64).sqrt() * 1_048_576.0)));
    t.extend((0..128).map(|i| clamp(degrees(i).to_radians().sin() * 16_777_216.0)));
    t.extend((0..128).map(|i| clamp(((i as f64) / 128.0).asin().to_degrees() / 90.0 * 8_388_608.0)));
    t.extend((0..128).map(|i| clamp(degrees(i).to_radians().tan() * 65_536.0)));
    t.extend((0..128).map(|i| clamp(degrees(i).to_radians().cos() * 16_777_216.0)));
    t
}

const N: u8 = 1;
const Z: u8 = 2;
const C: u8 = 4;
const V: u8 = 8;

#[derive(Clone)]
pub struct Cx4 {
    pub ram: Box<[u8; 0xC00]>,
    /// The registers at $7F40-$7FAF the console sees, R0-R15 among them.
    io: Box<[u8; 0x80]>,
    r: [u32; 16],
    a: u32,
    mh: u32,
    ml: u32,
    ext_dta: u32,
    rom_dta: u32,
    ram_dta: u32,
    ext_ptr: u32,
    ram_ptr: u32,
    pc: u8,
    page: u16,
    /// The page a far jump goes to, set by `mov prg_page`.
    prg_page: u16,
    flags: u8,
    stack: [(u16, u8); 16],
    sp: u8,
    busy: bool,
    /// Master clocks the chip has run to; ahead of `now` while a DMA is under way.
    pub clock: u64,
    /// The console's master clock as of the last `run`.
    now: u64,
    table: std::sync::Arc<[u32]>,
    /// The chip as it is once its program is over, found out ahead of time (`stays`).
    ahead: Option<Box<Cx4>>,
}

/// How far ahead the end of a program is looked for, in master clocks: past a frame.
const FAR: u64 = 400_000;

crate::state::snapshot!(Cx4 {
    ram: Box<[u8; 0xC00]>,
    io: Box<[u8; 0x80]>,
    r: [u32; 16],
    a: u32,
    mh: u32,
    ml: u32,
    ext_dta: u32,
    rom_dta: u32,
    ram_dta: u32,
    ext_ptr: u32,
    ram_ptr: u32,
    pc: u8,
    page: u16,
    prg_page: u16,
    flags: u8,
    stack: [(u16, u8); 16],
    sp: u8,
    busy: bool,
    clock: u64,
    now: u64,
} skip { table, ahead });

impl Default for Cx4 {
    fn default() -> Self {
        Self::new(data_rom(None).into())
    }
}

/// The 24-bit value of a LoROM address in the cartridge's ROM.
fn rom_byte(rom: &[u8], addr: u32) -> u8 {
    let offset = ((addr >> 16) & 0x7F) << 15 | (addr & 0x7FFF);
    if rom.is_empty() {
        return 0;
    }
    rom[crate::cart::rom_offset(rom.len(), offset) as usize]
}

impl Cx4 {
    pub fn new(table: std::sync::Arc<[u32]>) -> Self {
        Self {
            ram: Box::new([0; 0xC00]),
            io: Box::new([0; 0x80]),
            r: [0; 16],
            a: 0,
            mh: 0,
            ml: 0,
            ext_dta: 0,
            rom_dta: 0,
            ram_dta: 0,
            ext_ptr: 0,
            ram_ptr: 0,
            pc: 0,
            page: 0,
            prg_page: 0,
            flags: 0,
            stack: [(0, 0); 16],
            sp: 0,
            busy: false,
            clock: 0,
            now: 0,
            table,
            ahead: None,
        }
    }

    pub fn fresh(&self) -> Self {
        Self::new(self.table.clone())
    }

    /// Whether a program or a DMA is under way. ($7F48 is said to make the chip busy too, for
    /// a time nobody has measured; here it takes none.)
    pub fn busy(&self) -> bool {
        self.busy || self.clock > self.now
    }

    /// Until which master clock `busy` stays as it is, unless the console writes to the chip.
    pub fn stays(&mut self, rom: &[u8]) -> u64 {
        if !self.busy {
            return if self.clock > self.now { self.clock } else { u64::MAX };
        }
        if self.ahead.is_none() {
            let mut ahead = Box::new(self.clone());
            ahead.go(rom, self.now + FAR);
            self.ahead = Some(ahead);
        }
        self.ahead.as_ref().map_or(self.clock, |ahead| ahead.clock)
    }

    /// Whether a loaded state's chip can be run, on a console at master clock `clock`: while its
    /// program runs it is never far behind. Copies can put it ahead.
    pub fn sane(&self, clock: u64) -> bool {
        let data = [self.a, self.mh, self.ml, self.ext_dta, self.rom_dta, self.ram_dta, self.ext_ptr, self.ram_ptr];
        self.clock < 1 << 61
            && (!self.busy || clock.saturating_sub(self.clock) < 1 << 20)
            && self.sp < 16
            && data.iter().chain(&self.r).all(|&v| v <= 0xFF_FFFF)
    }

    /// Forgets what it knew ahead of time, after a state is loaded.
    pub fn loaded(&mut self) {
        self.ahead = None;
    }

    fn io16(&self, at: usize) -> u32 {
        self.io[at] as u32 | (self.io[at + 1] as u32) << 8
    }

    fn io24(&self, at: usize) -> u32 {
        self.io16(at) | (self.io[at + 2] as u32) << 16
    }

    // The console's side: $6000-$7FFF.

    pub fn read(&self, a: u16) -> u8 {
        match a {
            0x6000..=0x6BFF => self.ram[(a - 0x6000) as usize],
            0x7F5E => (self.busy() as u8) << 6,
            0x7F80..=0x7FAF => {
                let i = (a - 0x7F80) as usize;
                (self.r[i / 3] >> ((i % 3) * 8)) as u8
            }
            0x7F40..=0x7FBF => self.io[(a - 0x7F40) as usize],
            _ => 0,
        }
    }

    /// What the console reads at a vector while the chip runs: the vectors at $7F6A/$7F6E.
    pub fn vector(&self, a: u16) -> Option<u8> {
        if !self.busy() {
            return None;
        }
        match a {
            0xFFEA | 0xFFEB | 0xFFEE | 0xFFEF => Some(self.io[(a as usize - 0xFFEA) + 0x2A]),
            _ => None,
        }
    }

    pub fn write(&mut self, rom: &[u8], a: u16, v: u8) {
        self.ahead = None;
        match a {
            0x6000..=0x6BFF => self.ram[(a - 0x6000) as usize] = v,
            0x7F80..=0x7FAF => {
                let i = (a - 0x7F80) as usize;
                let shift = (i % 3) * 8;
                let r = &mut self.r[i / 3];
                *r = (*r & !(0xFF << shift)) | (v as u32) << shift;
            }
            0x7F40..=0x7FBF => {
                self.io[(a - 0x7F40) as usize] = v;
                match a {
                    0x7F47 => self.dma(rom),
                    0x7F4F => {
                        // Starts the program at page:pc.
                        self.page = self.io16(0x0D) as u16;
                        self.pc = v;
                        self.busy = true;
                        self.sp = 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Copies from the cartridge's ROM (or anything LoROM) into the chip's RAM.
    fn dma(&mut self, rom: &[u8]) {
        let source = self.io24(0x00);
        let len = self.io16(0x03);
        let dest = self.io16(0x05);
        for i in 0..len {
            let d = dest.wrapping_add(i) as u16;
            if (0x6000..0x6C00).contains(&d) {
                self.ram[(d - 0x6000) as usize] = rom_byte(rom, source.wrapping_add(i));
            }
        }
        // A byte a ROM access (8 master clocks).
        self.clock += len as u64 * 8;
    }

    /// Runs the chip up to master clock `until`.
    pub fn run(&mut self, rom: &[u8], until: u64) {
        if let Some(ahead) = self.ahead.take_if(|ahead| ahead.clock <= until) {
            *self = *ahead;
        }
        self.now = until;
        self.go(rom, until);
        if !self.busy {
            self.clock = self.clock.max(until);
        }
    }

    /// Runs its program up to master clock `until`, or its end.
    fn go(&mut self, rom: &[u8], until: u64) {
        let base = self.io24(0x09);
        while self.busy && self.clock < until {
            // Base is a LoROM address; the program steps through it in 16-bit words.
            let page = self.page;
            let from = lorom_add(base, page as u32 * 512);
            let whole = rom.len() % 0x8000 == 0 && from & 0x7FFF <= 0x7E00;
            let at = crate::cart::rom_offset(rom.len(), (from >> 16 & 0x7F) << 15 | from & 0x7FFF) as usize;
            let code: Option<&[u8; 512]> = rom.get(at..at + 512).filter(|_| whole).and_then(|c| c.try_into().ok());
            while self.busy && self.clock < until && self.page == page {
                let n = self.pc as usize * 2;
                let op = if let Some(code) = code {
                    u16::from_le_bytes([code[n], code[n + 1]])
                } else {
                    let at = page as u32 * 512 + n as u32;
                    u16::from_le_bytes([rom_byte(rom, lorom_add(base, at)), rom_byte(rom, lorom_add(base, at + 1))])
                };
                self.pc = self.pc.wrapping_add(1);
                if self.pc == 0 {
                    self.page = self.page.wrapping_add(1);
                }
                self.execute(rom, op);
                // About one opcode a cycle at 20 MHz.
                self.clock += 1;
            }
        }
    }

    fn operand(&self, rom: &[u8], o: u8) -> u32 {
        match o {
            0x00 => self.a,
            0x01 => self.mh,
            0x02 => self.ml,
            0x03 => self.ext_dta,
            0x08 => self.rom_dta,
            0x0C => self.ram_dta,
            0x13 => self.ext_ptr,
            0x1C => self.ram_ptr,
            0x2E => rom_byte(rom, self.ext_ptr) as u32,
            0x50 => 0x00_0000,
            0x51 => 0xFF_FFFF,
            0x52 => 0x00_FF00,
            0x53 => 0xFF_0000,
            0x54 => 0x00_FFFF,
            0x55 => 0xFF_FF00,
            0x56 => 0x80_0000,
            0x57 => 0x7F_FFFF,
            0x58 => 0x00_8000,
            0x59 => 0x00_7FFF,
            0x5A => 0xFF_7FFF,
            0x5B => 0xFF_FF7F,
            0x5C => 0x01_0000,
            0x5D => 0xFE_FFFF,
            0x5E => 0x00_0100,
            0x5F => 0x00_FEFF,
            0x60..=0x6F => self.r[(o & 0xF) as usize],
            _ => 0,
        }
    }

    fn set_register(&mut self, o: u8, v: u32) {
        let v = v & 0xFF_FFFF;
        match o {
            0x00 => self.a = v,
            0x01 => self.mh = v,
            0x02 => self.ml = v,
            0x03 => self.ext_dta = v,
            0x08 => self.rom_dta = v,
            0x0C => self.ram_dta = v,
            0x13 => self.ext_ptr = v,
            0x1C => self.ram_ptr = v,
            0x60..=0x6F => self.r[(o & 0xF) as usize] = v,
            _ => {}
        }
    }

    fn shifted_a(&self, ss: u16) -> u32 {
        (self.a << [0, 1, 8, 16][ss as usize]) & 0xFF_FFFF
    }

    fn nz(&mut self, v: u32) {
        self.flags &= !(N | Z);
        if v & 0x80_0000 != 0 {
            self.flags |= N;
        }
        if v & 0xFF_FFFF == 0 {
            self.flags |= Z;
        }
    }

    fn add(&mut self, x: u32, y: u32) -> u32 {
        let r = x + y;
        let v = r & 0xFF_FFFF;
        self.nz(v);
        self.flags &= !(C | V);
        if r > 0xFF_FFFF {
            self.flags |= C;
        }
        if !(x ^ y) & (x ^ v) & 0x80_0000 != 0 {
            self.flags |= V;
        }
        v
    }

    /// x - y; the carry is set when there's no borrow.
    fn sub(&mut self, x: u32, y: u32) -> u32 {
        let v = x.wrapping_sub(y) & 0xFF_FFFF;
        self.nz(v);
        self.flags &= !(C | V);
        if x >= y {
            self.flags |= C;
        }
        if (x ^ y) & (x ^ v) & 0x80_0000 != 0 {
            self.flags |= V;
        }
        v
    }

    fn ram_at(&self, addr: u32) -> usize {
        (addr as usize & 0xFFF) % 0xC00
    }

    fn jump(&mut self, op: u16, call: bool) {
        if call {
            self.stack[self.sp as usize & 15] = (self.page, self.pc);
            self.sp = (self.sp + 1) & 15;
        }
        if op & 0x200 != 0 {
            self.page = self.prg_page;
        }
        self.pc = op as u8;
    }

    #[inline]
    fn execute(&mut self, rom: &[u8], op: u16) {
        let o = op as u8;
        let ss = (op >> 8) & 3;
        let imm = o as u32;
        let cond = |cx4: &Self, kind: u16| match kind {
            0x0C | 0x2C => cx4.flags & Z != 0,
            0x10 | 0x30 => cx4.flags & C != 0,
            0x14 | 0x34 => cx4.flags & N != 0,
            _ => true,
        };
        match op >> 10 {
            0x00 => {}
            0x02 | 0x03 | 0x04 | 0x05 => {
                if cond(self, (op >> 8) & 0xFC) {
                    self.jump(op, false);
                }
            }
            0x07 => {}
            0x09 => {
                let flag = match ss {
                    // A guess: no document says which 0 is.
                    0 => V,
                    1 => C,
                    2 => Z,
                    _ => N,
                };
                let set = self.flags & flag != 0;
                if set == (op & 1 != 0) {
                    self.pc = self.pc.wrapping_add(1);
                    if self.pc == 0 {
                        self.page = self.page.wrapping_add(1);
                    }
                }
            }
            0x0A | 0x0B | 0x0C | 0x0D => {
                if cond(self, (op >> 8) & 0xFC) {
                    self.jump(op, true);
                }
            }
            0x0F => {
                self.sp = self.sp.wrapping_sub(1) & 15;
                let (page, pc) = self.stack[self.sp as usize];
                self.page = page;
                self.pc = pc;
            }
            0x10 => self.ext_ptr = (self.ext_ptr + 1) & 0xFF_FFFF,
            0x12 | 0x13 => {
                let x = if op >> 10 == 0x12 { self.operand(rom, o) } else { imm };
                let y = self.shifted_a(ss);
                self.sub(x, y);
            }
            0x14 | 0x15 => {
                let y = if op >> 10 == 0x14 { self.operand(rom, o) } else { imm };
                let x = self.shifted_a(ss);
                self.sub(x, y);
            }
            0x16 => {
                self.a = match ss {
                    1 => self.a as u8 as i8 as i32 as u32,
                    2 => self.a as u16 as i16 as i32 as u32,
                    _ => self.a,
                } & 0xFF_FFFF;
                let a = self.a;
                self.nz(a);
            }
            0x18 | 0x19 => {
                let v = if op >> 10 == 0x18 { self.operand(rom, o) } else { imm };
                match ss {
                    0 => self.a = v & 0xFF_FFFF,
                    1 => self.ext_dta = v & 0xFF_FFFF,
                    3 => self.prg_page = v as u16,
                    _ => {}
                }
            }
            0x1A | 0x1B => {
                let addr = if op >> 10 == 0x1A { self.operand(rom, o) } else { self.ram_ptr + imm };
                let byte = self.ram[self.ram_at(addr)] as u32;
                let shift = (ss.min(2) * 8) as u32;
                self.ram_dta = (self.ram_dta & !(0xFF << shift)) | byte << shift;
            }
            0x1C => {
                let i = (self.operand(rom, o) & 0x3FF) as usize;
                self.rom_dta = self.table[i];
            }
            0x1E | 0x1F => {
                let v = if op >> 10 == 0x1E { self.operand(rom, o) } else { imm } as u16 & 0xFF;
                self.prg_page = if op & 0x100 != 0 { (self.prg_page & 0x00FF) | v << 8 } else { (self.prg_page & 0xFF00) | v };
            }
            0x20 | 0x21 => {
                let y = if op >> 10 == 0x20 { self.operand(rom, o) } else { imm };
                let x = self.shifted_a(ss);
                self.a = self.add(x, y);
            }
            0x22 | 0x23 => {
                let x = if op >> 10 == 0x22 { self.operand(rom, o) } else { imm };
                let y = self.shifted_a(ss);
                self.a = self.sub(x, y);
            }
            0x24 | 0x25 => {
                let y = if op >> 10 == 0x24 { self.operand(rom, o) } else { imm };
                let x = self.shifted_a(ss);
                self.a = self.sub(x, y);
            }
            0x26 | 0x27 => {
                let y = if op >> 10 == 0x26 { self.operand(rom, o) } else { imm };
                let x = ((self.a << 8) as i32 >> 8) as i64;
                let y = ((y << 8) as i32 >> 8) as i64;
                let p = (x * y) as u64;
                self.mh = ((p >> 24) & 0xFF_FFFF) as u32;
                self.ml = (p & 0xFF_FFFF) as u32;
            }
            0x2A..=0x2F => {
                let y = if op >> 10 & 1 == 0 { self.operand(rom, o) } else { imm };
                let x = self.shifted_a(ss);
                let v = match op >> 11 {
                    0x15 => x ^ y,
                    0x16 => x & y,
                    _ => x | y,
                } & 0xFF_FFFF;
                self.a = v;
                self.nz(v);
            }
            0x30..=0x37 => {
                let n = (if op >> 10 & 1 == 0 { self.operand(rom, o) } else { imm }) & 0x1F;
                let a = self.a;
                let v = match op >> 11 {
                    0x18 => a >> n.min(24),
                    0x19 => (((a << 8) as i32) >> (8 + n.min(23))) as u32,
                    0x1A => {
                        let n = n % 24;
                        (a >> n | a << ((24 - n) % 24)) & 0xFF_FFFF
                    }
                    _ => a.checked_shl(n).unwrap_or(0),
                } & 0xFF_FFFF;
                self.a = v;
                self.nz(v);
            }
            0x38 => {
                let a = self.a;
                self.set_register(o, a);
            }
            0x3A | 0x3B => {
                let addr = if op >> 10 == 0x3A { self.operand(rom, o) } else { self.ram_ptr + imm };
                let shift = (ss.min(2) * 8) as u32;
                let i = self.ram_at(addr);
                self.ram[i] = (self.ram_dta >> shift) as u8;
            }
            0x3C => {
                let v = self.operand(rom, o);
                let a = self.a;
                self.set_register(o, a);
                self.a = v & 0xFF_FFFF;
            }
            0x3F => self.busy = false,
            // `finish ext_dta`: the ROM byte was read at once.
            _ => {}
        }
    }
}

/// A LoROM address `offset` bytes past `base`, skipping the banks' lower halves.
fn lorom_add(base: u32, offset: u32) -> u32 {
    let linear = ((base >> 16) & 0xFF) * 0x8000 + (base & 0x7FFF) + offset;
    (linear / 0x8000) << 16 | 0x8000 | (linear % 0x8000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_with_registers_out_of_range_is_refused() {
        assert!(Cx4::default().sane(0));
        assert!(!Cx4 { sp: 16, ..Cx4::default() }.sane(0));
        assert!(!Cx4 { ext_ptr: 0x100_0000, ..Cx4::default() }.sane(0));
    }

    #[test]
    fn the_formula_tables_match_fullsnes_end_points() {
        let t = data_rom(None);
        assert_eq!(t[0x000], 0xFF_FFFF);
        assert_eq!(t[0x0FF], 0x00_8080);
        assert_eq!(t[0x1FF], 0xFF_7FDF);
        assert_eq!(t[0x27F], 0xFF_FB10);
        assert_eq!(t[0x2FF], 0x75_CEB4);
        assert_eq!(t[0x340], 0x01_0000);
        assert_eq!(t[0x37F], 0x51_7BB5);
        assert_eq!(t[0x380], 0xFF_FFFF);
        assert_eq!(t[0x3FF], 0x03_243A);
    }

    /// Rockman X2 adds up the table's bytes when it starts and stops on any other sum.
    #[test]
    fn the_formula_tables_have_the_sum_the_games_check() {
        let sum: u32 = data_rom(None).iter().flat_map(|v| v.to_le_bytes()).map(u32::from).sum();
        assert_eq!(sum, 0x05_4336);
    }

    #[test]
    fn a_program_adds_and_stops() {
        // At $00:8000: mov A,#5 ; add A,A,#3 ; mov R0,A ; stop
        let mut rom = vec![0u8; 0x10000];
        let code: [u16; 4] = [0x6405, 0x8403, 0xE060, 0xFC00];
        for (i, op) in code.iter().enumerate() {
            rom[i * 2..i * 2 + 2].copy_from_slice(&op.to_le_bytes());
        }
        let mut cx4 = Cx4::default();
        cx4.write(&rom, 0x7F49, 0x00);
        cx4.write(&rom, 0x7F4A, 0x80);
        cx4.write(&rom, 0x7F4B, 0x00);
        cx4.write(&rom, 0x7F4D, 0);
        cx4.write(&rom, 0x7F4E, 0);
        cx4.write(&rom, 0x7F4F, 0);
        assert_eq!(cx4.read(0x7F5E), 0x40);
        cx4.run(&rom, 100);
        assert_eq!(cx4.read(0x7F5E), 0);
        assert_eq!(cx4.read(0x7F80), 8);
    }

    const VALUES: [u32; 12] =
        [0, 1, 0x7F, 0x80, 0xFF, 0x100, 0x8000, 0x12_3456, 0x7F_FFFF, 0x80_0000, 0xED_CBA9, 0xFF_FFFF];
    const ALL: u8 = N | Z | C | V;

    /// Runs one opcode with A, R1 and the flags given.
    fn one(op: u16, a: u32, r1: u32, flags: u8) -> Cx4 {
        let mut cx4 = Cx4 { a, flags, ..Cx4::default() };
        cx4.r[1] = r1;
        cx4.execute(&[], op);
        cx4
    }

    fn nz_of(v: u32) -> u8 {
        (if v >= 0x80_0000 { N } else { 0 }) | (if v == 0 { Z } else { 0 })
    }

    fn signed(v: u32) -> i64 {
        if v < 0x80_0000 { v as i64 } else { v as i64 - 0x100_0000 }
    }

    /// The opcode at `base` in its two forms, on R1 and on an immediate, with every A shift.
    fn both_forms(base: u16, mut check: impl FnMut(u16, u32, u32, u32)) {
        for a in VALUES {
            for y in VALUES {
                for ss in 0..4u16 {
                    let shifted = ((a as u64 * [1, 2, 0x100, 0x1_0000][ss as usize]) % 0x100_0000) as u32;
                    check(base | ss << 8 | 0x61, a, y, shifted);
                    if y < 0x100 {
                        check(base | 0x400 | ss << 8 | y as u16, a, y, shifted);
                    }
                }
            }
        }
    }

    #[test]
    fn every_add_subtract_and_compare() {
        // Opcode, whether it subtracts, whether A is what's taken away, whether A gets the result.
        for (base, subtract, a_last, keeps) in [
            (0x4800, true, true, false),
            (0x5000, true, false, false),
            (0x8000, false, false, true),
            (0x8800, true, true, true),
            (0x9000, true, false, true),
        ] {
            both_forms(base, |op, a, y, shifted| {
                let (left, right) = if a_last { (y, shifted) } else { (shifted, y) };
                let sign = if subtract { -1 } else { 1 };
                let v = (left as i64 + sign * right as i64).rem_euclid(0x100_0000) as u32;
                let whole = signed(left) + sign * signed(right);
                let carry = if subtract { left >= right } else { left + right > 0xFF_FFFF };
                let flags = nz_of(v)
                    | (if carry { C } else { 0 })
                    | (if whole != signed(v) { V } else { 0 });
                for was in [0, ALL] {
                    let cx4 = one(op, a, y, was);
                    assert_eq!(cx4.a, if keeps { v } else { a }, "{op:04X} {a:06X} {y:06X}");
                    assert_eq!(cx4.flags, flags, "{op:04X} {a:06X} {y:06X}");
                }
            });
        }
    }

    #[test]
    fn every_logic_opcode() {
        for (base, table) in [(0xA800, [0, 1, 1, 0]), (0xB000, [0, 0, 0, 1]), (0xB800, [0, 1, 1, 1])] {
            both_forms(base, |op, a, y, shifted| {
                let v = (0..24).map(|i| table[((shifted >> i & 1) * 2 + (y >> i & 1)) as usize] << i).sum::<u32>();
                let cx4 = one(op, a, y, C | V);
                assert_eq!((cx4.a, cx4.flags), (v, nz_of(v) | C | V), "{op:04X} {a:06X} {y:06X}");
            });
        }
    }

    #[test]
    fn every_shift_a_bit_at_a_time() {
        for (base, step) in [
            (0xC000, (|a| a / 2) as fn(u32) -> u32),
            (0xC800, |a| a / 2 + (a & 0x80_0000)),
            (0xD000, |a| a / 2 + (a & 1) * 0x80_0000),
            (0xD800, |a| a * 2 % 0x100_0000),
        ] {
            for a in VALUES {
                for n in 0..32u16 {
                    let v = (0..n).fold(a, |a, _| step(a));
                    for (op, r1) in [(base | 0x61, n as u32), (base | 0x400 | n, 0)] {
                        let cx4 = one(op, a, r1, C | V);
                        assert_eq!((cx4.a, cx4.flags), (v, nz_of(v) | C | V), "{op:04X} {a:06X} by {n}");
                    }
                }
            }
        }
    }

    #[test]
    fn multiplies_are_signed_and_leave_the_flags() {
        for a in VALUES {
            for y in VALUES {
                let p = signed(a) * signed(y);
                let parts = (p.div_euclid(0x100_0000).rem_euclid(0x100_0000) as u32, p.rem_euclid(0x100_0000) as u32);
                let cx4 = one(0x9861, a, y, C);
                assert_eq!((cx4.mh, cx4.ml, cx4.a, cx4.flags), (parts.0, parts.1, a, C), "{a:06X} {y:06X}");
                if y < 0x100 {
                    let cx4 = one(0x9C00 | y as u16, a, 0, C);
                    assert_eq!((cx4.mh, cx4.ml), parts, "{a:06X} {y:06X}");
                }
            }
        }
    }

    /// Rockman X2 tests N after moves, and C after moves and sign extensions, that follow an
    /// addition. (Whether a sign extension sets N and Z isn't known.)
    #[test]
    fn moves_reach_every_register_and_leave_n_and_c() {
        let registers = [0x01, 0x02, 0x03, 0x08, 0x0C, 0x13, 0x1C].into_iter().chain(0x60..0x70);
        for o in registers {
            let mut cx4 = Cx4 { a: 0x12_3456, flags: N | C, ..Cx4::default() };
            cx4.execute(&[], 0xE000 | o);
            cx4.a = 0;
            cx4.execute(&[], 0x6000 | o);
            assert_eq!(cx4.a, 0x12_3456, "{o:02X}");
            cx4.a = 0x65_4321;
            cx4.execute(&[], 0xF000 | o);
            assert_eq!(cx4.a, 0x12_3456, "{o:02X}");
            cx4.execute(&[], 0x6000 | o);
            assert_eq!((cx4.a, cx4.flags), (0x65_4321, N | C), "{o:02X}");
        }
        let constants = [
            0x00_0000, 0xFF_FFFF, 0x00_FF00, 0xFF_0000, 0x00_FFFF, 0xFF_FF00, 0x80_0000, 0x7F_FFFF, 0x00_8000,
            0x00_7FFF, 0xFF_7FFF, 0xFF_FF7F, 0x01_0000, 0xFE_FFFF, 0x00_0100, 0x00_FEFF,
        ];
        for (i, v) in constants.into_iter().enumerate() {
            assert_eq!(one(0x6050 | i as u16, 0x55_5555, 0, 0).a, v);
        }
        assert_eq!(one(0x64AB, 0x12_3456, 0, 0).a, 0xAB);
        assert_eq!(one(0x6161, 0, 0x12_3456, 0).ext_dta, 0x12_3456);
        // A as the operand, of a move and of an addition.
        assert_eq!(one(0x6100, 0x12_3456, 0, 0).ext_dta, 0x12_3456);
        assert_eq!(one(0x8000, 0x12_3456, 0, 0).a, 0x24_68AC);
        for a in VALUES {
            for (op, bits) in [(0x5900, 8), (0x5A00, 16)] {
                let low = a % (1 << bits);
                let v = if low >> (bits - 1) == 1 { low + 0x100_0000 - (1 << bits) } else { low };
                let cx4 = one(op, a, 0, C | V);
                assert_eq!((cx4.a, cx4.flags & (C | V)), (v, C | V), "{op:04X} {a:06X}");
            }
        }
    }

    #[test]
    fn bytes_go_to_and_from_the_ram_and_the_tables() {
        for (ss, v) in [(0, 0x12_34AB), (1, 0x12_AB56), (2, 0xAB_3456)] {
            // On R1 as the address, then ram_ptr and an immediate.
            for (load, store) in [(0x6861, 0xE861), (0x6C04, 0xEC04)] {
                let mut cx4 = Cx4 { ram_dta: 0x12_3456, ram_ptr: 0xBFB, ..Cx4::default() };
                cx4.r[1] = 0xBFF;
                cx4.ram[0xBFF] = 0xAB;
                cx4.execute(&[], load | ss << 8);
                assert_eq!(cx4.ram_dta, v);
                cx4.ram[0xBFF] = 0;
                cx4.execute(&[], store | ss << 8);
                assert_eq!(cx4.ram[0xBFF], 0xAB);
                assert_eq!(cx4.ram.iter().filter(|&&b| b != 0).count(), 1);
            }
        }
        for i in [0, 1, 0x1FF, 0x3FF] {
            assert_eq!(one(0x7061, 0, i, 0).rom_dta, data_rom(None)[i as usize]);
        }
        let rom: Vec<u8> = (0..0x10000u32).map(|i| (i ^ i >> 8) as u8).collect();
        let mut cx4 = Cx4 { ext_ptr: 0x01_8123, ..Cx4::default() };
        for op in [0x612E, 0x4000, 0x1C00] {
            cx4.execute(&rom, op);
        }
        assert_eq!((cx4.ext_dta, cx4.ext_ptr), (rom[0x8123] as u32, 0x01_8124));
    }

    #[test]
    fn every_jump_call_and_skip_goes_by_its_flag() {
        for flags in 0..=ALL {
            for (kind, flag) in [(0x0800, 0), (0x0C00, Z), (0x1000, C), (0x1400, N)] {
                let taken = flag == 0 || flags & flag != 0;
                for far in [0, 0x200] {
                    for call in [0, 0x2000] {
                        let mut cx4 = Cx4 { page: 3, pc: 0x21, prg_page: 0x105, flags, ..Cx4::default() };
                        cx4.execute(&[], kind + call | far | 0x80);
                        let to = (if far != 0 { 0x105 } else { 3 }, 0x80);
                        assert_eq!((cx4.page, cx4.pc), if taken { to } else { (3, 0x21) });
                        if taken && call != 0 {
                            cx4.execute(&[], 0x3C00);
                            assert_eq!((cx4.page, cx4.pc), (3, 0x21));
                        }
                    }
                }
            }
            for (ss, flag) in [(1, C), (2, Z), (3, N)] {
                for wanted in 0..2 {
                    let mut cx4 = Cx4 { pc: 0x10, flags, ..Cx4::default() };
                    cx4.execute(&[], 0x2400 | ss << 8 | wanted);
                    let skips = (flags & flag != 0) == (wanted == 1);
                    assert_eq!(cx4.pc, 0x10 + skips as u8);
                }
            }
        }
        // A skip over a page's last opcode goes on in the next page.
        let mut cx4 = Cx4 { page: 3, pc: 0xFF, flags: C, ..Cx4::default() };
        cx4.execute(&[], 0x2501);
        assert_eq!((cx4.page, cx4.pc), (4, 0));
        assert_eq!(one(0x670D, 0, 0, 0).prg_page, 0x0D);
        assert_eq!(one(0x6361, 0, 0x123, 0).prg_page, 0x123);
        let mut cx4 = Cx4::default();
        cx4.r[1] = 0x02;
        for op in [0x7C34, 0x7D12] {
            cx4.execute(&[], op);
        }
        assert_eq!(cx4.prg_page, 0x1234);
        cx4.execute(&[], 0x7861);
        assert_eq!(cx4.prg_page, 0x1202);
        cx4.execute(&[], 0x7961);
        assert_eq!(cx4.prg_page, 0x0202);
        // Eight calls deep and back.
        let mut cx4 = Cx4::default();
        for i in 0..8 {
            cx4.pc = i;
            cx4.execute(&[], 0x2880);
        }
        for i in (0..8).rev() {
            cx4.execute(&[], 0x3C00);
            assert_eq!(cx4.pc, i);
        }
    }

    #[test]
    fn programs_start_at_base_page_and_pointer_and_dma_fills_the_ram() {
        let mut rom = vec![0u8; 0x10_0000];
        // Base $02:8000, page $101, pointer $FF, running on into the next page: mov A,#$5A ; mov R2,A ; stop
        for (i, op) in [0x645A_u16, 0xE062, 0xFC00].iter().enumerate() {
            let at = 0x1_0000 + (0x1_01FF + i) * 2;
            rom[at..at + 2].copy_from_slice(&op.to_le_bytes());
        }
        rom[0x1_8000..0x1_8004].copy_from_slice(&[1, 2, 3, 4]);
        let mut cx4 = Cx4::default();
        for (a, v) in [(0x49, 0), (0x4A, 0x80), (0x4B, 2), (0x4D, 1), (0x4E, 1), (0x4F, 0xFF)] {
            cx4.write(&rom, 0x7F00 | a, v);
        }
        cx4.run(&rom, 10);
        assert_eq!((cx4.busy(), cx4.r[2]), (false, 0x5A));
        // DMA of 3 bytes from $03:8000 to $6100.
        for (a, v) in [(0x40, 0), (0x41, 0x80), (0x42, 3), (0x43, 3), (0x44, 0), (0x45, 0), (0x46, 0x61), (0x47, 0)] {
            cx4.write(&rom, 0x7F00 | a, v);
        }
        assert_eq!(cx4.ram[0xFF..0x104], [0, 1, 2, 3, 0]);
        // Busy for as long as the bytes take, from clock 10.
        cx4.run(&rom, 33);
        assert_eq!(cx4.read(0x7F5E), 0x40);
        cx4.run(&rom, 34);
        assert_eq!(cx4.read(0x7F5E), 0);
    }

    #[test]
    fn the_console_reaches_the_ram_the_registers_and_the_vectors() {
        let mut cx4 = Cx4::default();
        for (a, v) in [(0x6000, 0x11), (0x6BFF, 0x22), (0x7F49, 0x33), (0x7F6A, 0x44), (0x7F6B, 0x45), (0x7F6E, 0x46), (0x7F6F, 0x47)] {
            cx4.write(&[], a, v);
            assert_eq!(cx4.read(a), v, "{a:04X}");
        }
        assert_eq!((cx4.ram[0], cx4.ram[0xBFF]), (0x11, 0x22));
        for i in 0..48 {
            cx4.write(&[], 0x7F80 + i, i as u8 + 1);
        }
        for i in 0..16u32 {
            assert_eq!(cx4.r[i as usize], (i * 3 + 1) | (i * 3 + 2) << 8 | (i * 3 + 3) << 16);
        }
        for i in 0..48 {
            assert_eq!(cx4.read(0x7F80 + i), i as u8 + 1);
        }
        assert_eq!(cx4.vector(0xFFEA), None);
        cx4.busy = true;
        let vectors = [0xFFEA, 0xFFEB, 0xFFEE, 0xFFEF, 0xFFFC].map(|a| cx4.vector(a));
        assert_eq!(vectors, [Some(0x44), Some(0x45), Some(0x46), Some(0x47), None]);
    }
}
