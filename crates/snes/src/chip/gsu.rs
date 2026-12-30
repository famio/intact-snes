//! The Super FX (Mario Chip 1, GSU-1, GSU-2): a 16-bit RISC CPU on the cartridge that draws
//! into the cartridge's RAM as SNES tiles, with a 512-byte code cache, a one-byte ROM read
//! buffer and a pixel cache. After fullsnes's "SNES Cart GSU-n" chapters.

mod quick;

const Z: u16 = 0x0002;
const CY: u16 = 0x0004;
const S: u16 = 0x0008;
const OV: u16 = 0x0010;
const GO: u16 = 0x0020;
const ALT1: u16 = 0x0100;
const ALT2: u16 = 0x0200;
const B: u16 = 0x1000;
const IRQ: u16 = 0x8000;

#[derive(Clone)]
pub struct Gsu {
    pub r: [u16; 16],
    pub sfr: u16,
    pbr: u8,
    rombr: u8,
    rambr: u8,
    cbr: u16,
    scbr: u8,
    scmr: u8,
    colr: u8,
    por: u8,
    cfgr: u8,
    clsr: u8,
    bramr: u8,
    /// The byte after the opcode being run, already fetched.
    pipe: u8,
    /// R15 was written by the instruction just run: the next fetch is from it, not past it.
    jumped: bool,
    /// The low byte the console last wrote to an even register address.
    latch: u8,
    sreg: u8,
    dreg: u8,
    rom_buffer: u8,
    /// The RAM address the last load or store used, for SBK.
    ram_addr: u16,
    cache: Box<[u8; 512]>,
    cached: Box<[bool; 512]>,
    /// The pixel cache: which 8-pixel row it holds, and how many of its pixels are set.
    pixel_row: Option<(u8, u8)>,
    pixel_count: u8,
    /// Master clocks the chip has run to.
    pub clock: u64,
    /// The chip's version code: 1 for the Mario Chip and GSU-1, 4 for the GSU-2.
    version: u8,
}

/// The chip run ahead of the console (`Gsu::go_ahead`), and how to have it back where it was.
#[derive(Default)]
pub struct Ahead {
    on: bool,
    /// The chip as it was, and the RAM it has written since, two bytes each, in order.
    before: Gsu,
    log: Log,
    /// Till when it was to run, unless a STOP came first.
    until: u64,
    /// How far to go next: less for a while when it had to come back.
    chunk: u64,
}

/// Writes to RAM, by pairs of bytes: where, and what was there before.
pub struct Log {
    writes: Box<[(u32, u16); LOG]>,
    /// How many there were: the oldest are written over when they are more than fit.
    count: usize,
}

impl Default for Log {
    fn default() -> Self {
        Self { writes: Box::new([(0, 0); LOG]), count: 0 }
    }
}

impl Ahead {
    pub fn on(&self) -> bool {
        self.on
    }

    /// For the chip's writes when it isn't ahead.
    pub fn log(&mut self) -> &mut Log {
        &mut self.log
    }
}

impl Log {
    #[inline(always)]
    fn note(&mut self, at: usize, old: u16) {
        self.writes[self.count % LOG] = (at as u32, old);
        self.count += 1;
    }
}

/// The least and the most clocks to run ahead.
const LEAST_AHEAD: u64 = 64;
const MOST_AHEAD: u64 = 0xFF0;
/// As many writes as that takes at most, and some more for `Gsu::go_further`: no instruction makes
/// more than two a clock.
const LOG: usize = 0x4000;

crate::state::snapshot!(Gsu {
    r: [u16; 16],
    sfr: u16,
    pbr: u8,
    rombr: u8,
    rambr: u8,
    cbr: u16,
    scbr: u8,
    scmr: u8,
    colr: u8,
    por: u8,
    cfgr: u8,
    clsr: u8,
    bramr: u8,
    pipe: u8,
    jumped: bool,
    latch: u8,
    sreg: u8,
    dreg: u8,
    rom_buffer: u8,
    ram_addr: u16,
    cache: Box<[u8; 512]>,
    cached: Box<[bool; 512]>,
    pixel_count: u8,
    clock: u64,
} skip { pixel_row, version });

impl Default for Gsu {
    fn default() -> Self {
        Self::new(4)
    }
}

/// The cartridge's memory as the chip sees it.
pub struct Mem<'a> {
    pub rom: &'a [u8],
    pub ram: &'a mut [u8],
    pub generation: &'a mut u64,
    pub log: &'a mut Log,
}

impl Mem<'_> {
    fn ram_read(&self, offset: u32) -> u8 {
        if self.ram.is_empty() {
            return 0;
        }
        self.ram[offset as usize % self.ram.len()]
    }

    fn ram_write(&mut self, offset: u32, v: u8) {
        if self.ram.is_empty() {
            return;
        }
        let i = offset as usize % self.ram.len();
        if self.ram[i] != v {
            let other = self.ram.get(i ^ 1).copied().unwrap_or_default();
            let pair = if i & 1 == 0 { [self.ram[i], other] } else { [other, self.ram[i]] };
            self.log.note(i & !1, u16::from_le_bytes(pair));
            self.ram[i] = v;
            *self.generation += 1;
        }
    }

    /// A ROM byte by the chip's map: banks $00-$3F in LoROM fashion, $40-$5F as HiROM.
    fn rom_read(&self, bank: u8, addr: u16) -> u8 {
        let offset = if bank & 0x40 == 0 {
            ((bank & 0x3F) as u32) << 15 | (addr & 0x7FFF) as u32
        } else {
            ((bank & 0x1F) as u32) << 16 | addr as u32
        };
        if self.rom.is_empty() {
            return 0;
        }
        self.rom[crate::cart::rom_offset(self.rom.len(), offset) as usize]
    }
}

impl Gsu {
    pub fn new(version: u8) -> Self {
        Self {
            r: [0; 16],
            sfr: 0,
            pbr: 0,
            rombr: 0,
            rambr: 0,
            cbr: 0,
            scbr: 0,
            scmr: 0,
            colr: 0,
            por: 0,
            cfgr: 0,
            clsr: 0,
            bramr: 0,
            pipe: 0x01,
            jumped: false,
            latch: 0,
            sreg: 0,
            dreg: 0,
            rom_buffer: 0,
            ram_addr: 0,
            cache: Box::new([0; 512]),
            cached: Box::new([false; 512]),
            pixel_row: None,
            pixel_count: 0,
            clock: 0,
            version,
        }
    }

    /// Whether a STOP makes an IRQ.
    pub fn may_irq(&self) -> bool {
        self.cfgr & 0x80 == 0
    }

    pub fn running(&self) -> bool {
        self.sfr & GO != 0
    }

    /// The console's IRQ line: up from STOP until the console reads SFR, unless masked.
    pub fn irq_line(&self) -> bool {
        self.sfr & IRQ != 0 && self.cfgr & 0x80 == 0
    }

    /// Master clocks a chip cycle takes.
    fn cycle(&self) -> u64 {
        if self.clsr & 1 != 0 { 1 } else { 2 }
    }

    /// Chip cycles a ROM or RAM byte takes.
    fn mem_cycles(&self) -> u64 {
        if self.clsr & 1 != 0 { 5 } else { 3 }
    }

    fn spend(&mut self, cycles: u64) {
        self.clock += cycles * self.cycle();
    }

    // The console's side.

    /// Whether the console sees ROM: not while the chip runs and owns the ROM bus.
    pub fn snes_owns_rom(&self) -> bool {
        !(self.running() && self.scmr & 0x10 != 0)
    }

    pub fn snes_owns_ram(&self) -> bool {
        !(self.running() && self.scmr & 0x08 != 0)
    }

    /// What the console reads at a ROM address while the chip has the ROM: fixed vectors.
    pub fn rom_while_running(addr: u16) -> u8 {
        let v: u16 = match addr & 0xE {
            0x4 => 0x0104,
            0xA => 0x0108,
            0xE => 0x010C,
            _ => 0x0100,
        };
        (v >> ((addr & 1) * 8)) as u8
    }

    pub fn read_io(&mut self, a: u16, open: u8) -> u8 {
        if (0x3100..0x3300).contains(&a) {
            return self.cache[(a - 0x3100) as usize];
        }
        let reg = a & 0x3F;
        match reg {
            0x00..=0x1F => {
                let r = self.r[(reg >> 1) as usize];
                if reg & 1 == 0 { r as u8 } else { (r >> 8) as u8 }
            }
            0x30 => self.sfr as u8,
            0x31 => {
                let v = (self.sfr >> 8) as u8;
                self.sfr &= !IRQ;
                v
            }
            0x34 => self.pbr,
            0x36 => self.rombr,
            0x3B => self.version,
            0x3C => self.rambr,
            0x3E => self.cbr as u8,
            0x3F => (self.cbr >> 8) as u8,
            0x20..=0x2F => self.read_io(0x3030 | (reg & 0xF), open),
            _ => 0,
        }
    }

    pub fn write_io(&mut self, mem: &mut Mem, a: u16, v: u8) {
        if (0x3100..0x3300).contains(&a) {
            let i = (a - 0x3100) as usize;
            self.cache[i] = v;
            // Writing a line's last byte marks the line as loaded.
            if i & 15 == 15 {
                for c in &mut self.cached[i & !15..=i] {
                    *c = true;
                }
            }
            return;
        }
        let reg = a & 0x3F;
        match reg {
            0x00..=0x1F => {
                let n = (reg >> 1) as usize;
                if reg & 1 == 0 {
                    self.latch = v;
                } else {
                    self.r[n] = u16::from_le_bytes([self.latch, v]);
                    if n == 14 {
                        self.load_rom_buffer(mem);
                    }
                    if n == 15 {
                        self.sfr |= GO;
                        self.start(mem);
                    }
                }
            }
            0x30 => {
                let was = self.running();
                self.sfr = (self.sfr & 0xFF00) | (v as u16 & 0x3E);
                if !self.running() {
                    // Also after STOP, which leaves the cache as it is.
                    self.cbr = 0;
                    self.flush_cache();
                } else if !was {
                    self.start(mem);
                }
            }
            0x31 => self.sfr = (self.sfr & 0x00FF) | ((v as u16) << 8 & 0x9F00),
            0x33 => self.bramr = v & 1,
            0x34 => {
                self.pbr = v & 0x7F;
                self.flush_cache();
            }
            0x37 => self.cfgr = v,
            0x38 => self.scbr = v,
            0x39 => self.clsr = v & 1,
            0x3A => self.scmr = v,
            0x20..=0x2F => self.write_io(mem, 0x3030 | (reg & 0xF), v),
            _ => {}
        }
    }

    fn flush_cache(&mut self) {
        self.cached.fill(false);
    }

    /// GO went up: the pipeline loads the byte at R15.
    fn start(&mut self, mem: &mut Mem) {
        let pc = self.r[15];
        self.pipe = self.fetch(mem, pc);
        self.jumped = false;
    }

    /// Whether a loaded state's chip can be run, on a console at master clock `clock`: while its
    /// program runs it is never far behind.
    pub fn sane(&self, clock: u64) -> bool {
        self.clock < 1 << 61
            && (!self.running() || clock.saturating_sub(self.clock) < 1 << 20)
            && self.sreg < 16
            && self.dreg < 16
    }

    /// Runs the chip up to master clock `until`.
    pub fn run(&mut self, mem: &mut Mem, until: u64) {
        while self.clock < until {
            if !self.running() {
                self.clock = until;
                return;
            }
            quick::go_on(self, mem, until);
            if self.clock < until {
                self.step(mem);
            }
        }
    }

    /// Runs the running chip on past now, the console's master clock, but not to the end of a STOP:
    /// till then the console sees nothing of it but through its ports, before which it has to come
    /// back (`settle`). When the console has to look at it again.
    pub fn go_ahead(&mut self, rom: &[u8], ram: &mut [u8], generation: &mut u64, ahead: &mut Ahead, now: u64) -> u64 {
        ahead.on = true;
        ahead.before.clone_from(self);
        ahead.log.count = 0;
        self.go_further(rom, ram, generation, ahead, now + ahead.chunk.clamp(LEAST_AHEAD, MOST_AHEAD)).max(now + 1)
    }

    /// The same for one that is ahead already, to master clock `until`: not much further, for as
    /// long as it hasn't been caught up with.
    pub fn go_further(&mut self, rom: &[u8], ram: &mut [u8], generation: &mut u64, ahead: &mut Ahead, until: u64) -> u64 {
        ahead.until = until;
        let mut mem = Mem { rom, ram, generation, log: &mut ahead.log };
        // The STOP is run by the first look after it began.
        self.run_to_stop(&mut mem, until).map_or(until, |stop| stop + 1)
    }

    /// The chip isn't ahead of `now` any more.
    pub fn settle(&mut self, ram: &mut [u8], ahead: &mut Ahead, now: u64) {
        if !std::mem::take(&mut ahead.on) {
            return;
        }
        // It would come by where it is now.
        if now >= ahead.until || (self.pipe == 0 && self.clock < now) {
            ahead.chunk = (ahead.chunk * 2).clamp(LEAST_AHEAD, MOST_AHEAD);
            return;
        }
        ahead.chunk /= 4;
        for &(i, v) in ahead.log.writes[..ahead.log.count.min(LOG)].iter().rev() {
            for (byte, old) in ram[i as usize..].iter_mut().zip(v.to_le_bytes()) {
                *byte = old;
            }
        }
        std::mem::swap(self, &mut ahead.before);
    }

    /// Runs the chip up to master clock `until`, but no further than to a STOP: when that is, if
    /// it comes to one.
    pub fn run_to_stop(&mut self, mem: &mut Mem, until: u64) -> Option<u64> {
        while self.clock < until {
            if self.pipe == 0 {
                return Some(self.clock);
            }
            quick::go_on(self, mem, until);
            if self.clock < until && self.pipe != 0 {
                self.step(mem);
            }
        }
        None
    }

    // Memory.

    /// An opcode byte at `pc` in PBR, through the code cache.
    fn fetch(&mut self, mem: &mut Mem, pc: u16) -> u8 {
        let offset = pc.wrapping_sub(self.cbr);
        if offset < 0x200 {
            let i = (pc & 0x1FF) as usize;
            if self.cached[i] {
                self.spend(1);
                return self.cache[i];
            }
            let v = self.read_program(mem, pc);
            self.cache[i] = v;
            self.cached[i] = true;
            return v;
        }
        self.read_program(mem, pc)
    }

    fn read_program(&mut self, mem: &mut Mem, pc: u16) -> u8 {
        let cycles = self.mem_cycles();
        self.spend(cycles);
        if self.pbr >= 0x70 {
            mem.ram_read(((self.pbr & 1) as u32) << 16 | pc as u32)
        } else {
            mem.rom_read(self.pbr, pc)
        }
    }

    fn load_rom_buffer(&mut self, mem: &mut Mem) {
        self.rom_buffer = mem.rom_read(self.rombr, self.r[14]);
    }

    fn ram_offset(&self, addr: u16) -> u32 {
        ((self.rambr & 1) as u32) << 16 | addr as u32
    }

    fn load_byte(&mut self, mem: &mut Mem, addr: u16) -> u8 {
        self.ram_addr = addr;
        let cycles = self.mem_cycles();
        self.spend(cycles);
        mem.ram_read(self.ram_offset(addr))
    }

    /// A word at `addr`; an odd address reads `addr` and `addr - 1` as low and high byte.
    fn load_word(&mut self, mem: &mut Mem, addr: u16) -> u16 {
        self.ram_addr = addr;
        let cycles = self.mem_cycles() * 2;
        self.spend(cycles);
        let lo = mem.ram_read(self.ram_offset(addr));
        let hi = mem.ram_read(self.ram_offset(addr ^ 1));
        u16::from_le_bytes([lo, hi])
    }

    fn store_byte(&mut self, mem: &mut Mem, addr: u16, v: u8) {
        self.ram_addr = addr;
        let cycles = self.mem_cycles();
        self.spend(cycles);
        mem.ram_write(self.ram_offset(addr), v);
    }

    fn store_word(&mut self, mem: &mut Mem, addr: u16, v: u16) {
        self.ram_addr = addr;
        let cycles = self.mem_cycles() * 2;
        self.spend(cycles);
        mem.ram_write(self.ram_offset(addr), v as u8);
        mem.ram_write(self.ram_offset(addr ^ 1), (v >> 8) as u8);
    }

    // Registers and flags.

    fn sr(&self) -> u16 {
        self.r[self.sreg as usize]
    }

    /// Writes Rn; R14 reloads the ROM buffer and R15 jumps.
    fn set(&mut self, mem: &mut Mem, n: usize, v: u16) {
        self.r[n] = v;
        if n == 14 {
            self.load_rom_buffer(mem);
        } else if n == 15 {
            self.jumped = true;
        }
    }

    fn set_dr(&mut self, mem: &mut Mem, v: u16) {
        let n = self.dreg as usize;
        self.set(mem, n, v);
    }

    fn flag(&mut self, f: u16, on: bool) {
        if on {
            self.sfr |= f;
        } else {
            self.sfr &= !f;
        }
    }

    fn sz(&mut self, v: u16) {
        self.flag(S, v & 0x8000 != 0);
        self.flag(Z, v == 0);
    }

    fn reset_prefix(&mut self) {
        self.sfr &= !(B | ALT1 | ALT2);
        self.sreg = 0;
        self.dreg = 0;
    }

    /// Takes the byte in the pipeline as an operand, loading the next.
    fn imm(&mut self, mem: &mut Mem) -> u8 {
        let v = self.pipe;
        self.r[15] = self.r[15].wrapping_add(1);
        let pc = self.r[15];
        self.pipe = self.fetch(mem, pc);
        v
    }

    fn step(&mut self, mem: &mut Mem) {
        let op = self.pipe;
        if !std::mem::take(&mut self.jumped) {
            self.r[15] = self.r[15].wrapping_add(1);
        }
        let pc = self.r[15];
        self.pipe = self.fetch(mem, pc);
        self.execute(mem, op);
    }

    fn alt(&self) -> u8 {
        ((self.sfr >> 8) & 3) as u8
    }

    fn execute(&mut self, mem: &mut Mem, op: u8) {
        let n = (op & 0x0F) as usize;
        let alt = self.alt();
        match op {
            0x00 => {
                // STOP: the pipeline's byte is fetched but not run.
                self.sfr &= !GO;
                self.sfr |= IRQ;
                self.r[15] = self.r[15].wrapping_add(1);
                self.flush_pixels(mem);
                self.reset_prefix();
            }
            0x01 => self.reset_prefix(),
            0x02 => {
                let base = self.r[15] & 0xFFF0;
                if self.cbr != base {
                    self.cbr = base;
                    self.flush_cache();
                }
                self.reset_prefix();
            }
            0x03 => {
                let s = self.sr();
                let v = s >> 1;
                self.flag(CY, s & 1 != 0);
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x04 => {
                let s = self.sr();
                let v = s << 1 | (self.sfr & CY != 0) as u16;
                self.flag(CY, s & 0x8000 != 0);
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x05..=0x0F => {
                let d = self.imm(mem) as i8 as i16 as u16;
                let s = self.sfr & S != 0;
                let v = self.sfr & OV != 0;
                let taken = match op {
                    0x05 => true,
                    0x06 => s == v,
                    0x07 => s != v,
                    0x08 => self.sfr & Z == 0,
                    0x09 => self.sfr & Z != 0,
                    0x0A => !s,
                    0x0B => s,
                    0x0C => self.sfr & CY == 0,
                    0x0D => self.sfr & CY != 0,
                    0x0E => !v,
                    _ => v,
                };
                if taken {
                    self.r[15] = self.r[15].wrapping_add(d);
                    self.jumped = true;
                }
                // Branches leave the prefixes as they are.
            }
            0x10..=0x1F => {
                if self.sfr & B != 0 {
                    // MOVE Rn, Rs.
                    let v = self.sr();
                    self.set(mem, n, v);
                    self.reset_prefix();
                } else {
                    self.dreg = n as u8;
                }
            }
            0x20..=0x2F => {
                self.sreg = n as u8;
                self.dreg = n as u8;
                self.sfr |= B;
            }
            0x30..=0x3B => {
                let addr = self.r[n];
                let s = self.sr();
                if alt & 1 != 0 {
                    self.store_byte(mem, addr, s as u8);
                } else {
                    self.store_word(mem, addr, s);
                }
                self.reset_prefix();
            }
            0x3C => {
                let v = self.r[12].wrapping_sub(1);
                self.r[12] = v;
                self.sz(v);
                if v != 0 {
                    self.r[15] = self.r[13];
                    self.jumped = true;
                }
                self.reset_prefix();
            }
            // Each leaves the other's flag: one after the other makes ALT3.
            0x3D => self.sfr |= ALT1,
            0x3E => self.sfr |= ALT2,
            0x3F => self.sfr |= ALT1 | ALT2,
            0x40..=0x4B => {
                let addr = self.r[n];
                let v = if alt & 1 != 0 {
                    self.load_byte(mem, addr) as u16
                } else {
                    self.load_word(mem, addr)
                };
                self.set_dr(mem, v);
                self.reset_prefix();
            }
            0x4C => {
                if alt & 1 != 0 {
                    let v = self.rpix(mem);
                    self.set_dr(mem, v as u16);
                    self.flag(S, v & 0x80 != 0);
                    self.flag(Z, v == 0);
                } else {
                    self.plot(mem);
                }
                self.reset_prefix();
            }
            0x4D => {
                let v = self.sr().rotate_right(8);
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x4E => {
                if alt & 1 != 0 {
                    self.por = self.sr() as u8 & 0x1F;
                } else {
                    let v = self.sr() as u8;
                    self.set_color(v);
                }
                self.reset_prefix();
            }
            0x4F => {
                let v = !self.sr();
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x50..=0x6F => {
                let s = self.sr();
                let sub = op >= 0x60;
                // ALT3 is ADC #n for ADD but CMP Rn for SUB.
                let immediate = alt == 2 || (alt == 3 && !sub);
                let operand = if immediate { n as u16 } else { self.r[n] };
                let carry = alt & 1 != 0 && self.sfr & CY != 0;
                let (v, cy, ov) = if sub {
                    let borrow = alt == 1 && self.sfr & CY == 0;
                    let r = s as i32 - operand as i32 - borrow as i32;
                    let v = r as u16;
                    (v, r >= 0, (s ^ operand) & (s ^ v) & 0x8000 != 0)
                } else {
                    let r = s as u32 + operand as u32 + carry as u32;
                    let v = r as u16;
                    (v, r > 0xFFFF, (s ^ v) & (operand ^ v) & 0x8000 != 0)
                };
                self.flag(CY, cy);
                self.flag(OV, ov);
                self.sz(v);
                // CMP (ALT3 SUB) keeps only the flags.
                if !(sub && alt == 3) {
                    self.set_dr(mem, v);
                }
                self.reset_prefix();
            }
            0x70 => {
                let v = (self.r[7] & 0xFF00) | (self.r[8] >> 8);
                self.set_dr(mem, v);
                // Z too is set by bits, not by their absence.
                self.flag(S, v & 0x8080 != 0);
                self.flag(OV, v & 0xC0C0 != 0);
                self.flag(CY, v & 0xE0E0 != 0);
                self.flag(Z, v & 0xF0F0 != 0);
                self.reset_prefix();
            }
            0x71..=0x7F | 0xC1..=0xCF => {
                let s = self.sr();
                let operand = if alt & 2 != 0 { n as u16 } else { self.r[n] };
                let v = match (op >= 0xC0, alt & 1 != 0) {
                    (false, false) => s & operand,
                    (false, true) => s & !operand,
                    (true, false) => s | operand,
                    (true, true) => s ^ operand,
                };
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x80..=0x8F => {
                let s = self.sr() as u8;
                let operand = if alt & 2 != 0 { n as u8 } else { self.r[n] as u8 };
                let v = if alt & 1 != 0 {
                    s as u16 * operand as u16
                } else {
                    (s as i8 as i16 * operand as i8 as i16) as u16
                };
                self.set_dr(mem, v);
                self.sz(v);
                let slow = self.cfgr & 0x20 == 0;
                self.spend(slow as u64);
                self.reset_prefix();
            }
            0x90 => {
                let addr = self.ram_addr;
                let s = self.sr();
                self.store_word(mem, addr, s);
                self.reset_prefix();
            }
            0x91..=0x94 => {
                self.r[11] = self.r[15].wrapping_add(n as u16);
                self.reset_prefix();
            }
            0x95 => {
                let v = self.sr() as u8 as i8 as i16 as u16;
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x96 => {
                let s = self.sr();
                let v = if alt & 1 != 0 && s == 0xFFFF { 0 } else { ((s as i16) >> 1) as u16 };
                self.flag(CY, s & 1 != 0);
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x97 => {
                let s = self.sr();
                let v = s >> 1 | ((self.sfr & CY != 0) as u16) << 15;
                self.flag(CY, s & 1 != 0);
                self.set_dr(mem, v);
                self.sz(v);
                self.reset_prefix();
            }
            0x98..=0x9D => {
                if alt & 1 != 0 {
                    // LJMP: Rn is the bank, Rs the address.
                    self.pbr = self.r[n] as u8 & 0x7F;
                    self.r[15] = self.sr();
                    self.cbr = self.r[15] & 0xFFF0;
                    self.flush_cache();
                } else {
                    self.r[15] = self.r[n];
                }
                self.jumped = true;
                self.reset_prefix();
            }
            0x9E => {
                let v = self.sr() & 0xFF;
                self.set_dr(mem, v);
                self.flag(S, v & 0x80 != 0);
                self.flag(Z, v == 0);
                self.reset_prefix();
            }
            0x9F => {
                let product = self.sr() as i16 as i32 * self.r[6] as i16 as i32;
                if alt & 1 != 0 {
                    self.r[4] = product as u16;
                }
                let v = (product >> 16) as u16;
                // After R4: LMULT to it leaves the high word there. FMULT to it writes it as well,
                // which krom's GSUFMULT expects, though fullsnes has heard otherwise.
                self.set_dr(mem, v);
                self.flag(CY, product & 0x8000 != 0);
                self.sz(v);
                let slow = self.cfgr & 0x20 == 0;
                self.spend(if slow { 7 } else { 3 } + (alt & 1) as u64);
                self.reset_prefix();
            }
            0xA0..=0xAF => {
                match alt {
                    0 => {
                        let v = self.imm(mem) as i8 as i16 as u16;
                        self.set(mem, n, v);
                    }
                    2 => {
                        let addr = (self.imm(mem) as u16) << 1;
                        let v = self.r[n];
                        self.store_word(mem, addr, v);
                    }
                    _ => {
                        let addr = (self.imm(mem) as u16) << 1;
                        let v = self.load_word(mem, addr);
                        self.set(mem, n, v);
                    }
                }
                self.reset_prefix();
            }
            0xB0..=0xBF => {
                if self.sfr & B != 0 {
                    // MOVES Rd, Rn.
                    let v = self.r[n];
                    self.set_dr(mem, v);
                    self.flag(OV, v & 0x80 != 0);
                    self.sz(v);
                    self.reset_prefix();
                } else {
                    self.sreg = n as u8;
                }
            }
            0xC0 => {
                let v = self.sr() >> 8;
                self.set_dr(mem, v);
                self.flag(S, v & 0x80 != 0);
                self.flag(Z, v == 0);
                self.reset_prefix();
            }
            0xD0..=0xDE => {
                let v = self.r[n].wrapping_add(1);
                self.set(mem, n, v);
                self.sz(v);
                self.reset_prefix();
            }
            0xDF => {
                match alt {
                    2 => self.rambr = self.sr() as u8 & 1,
                    3 => self.rombr = self.sr() as u8 & 0x7F,
                    _ => {
                        let v = self.rom_buffer;
                        self.set_color(v);
                    }
                }
                self.reset_prefix();
            }
            0xE0..=0xEE => {
                let v = self.r[n].wrapping_sub(1);
                self.set(mem, n, v);
                self.sz(v);
                self.reset_prefix();
            }
            0xEF => {
                let b = self.rom_buffer as u16;
                let s = self.sr();
                let v = match alt {
                    0 => b,
                    1 => (b << 8) | (s & 0xFF),
                    2 => (s & 0xFF00) | b,
                    _ => b as u8 as i8 as i16 as u16,
                };
                self.set_dr(mem, v);
                self.reset_prefix();
            }
            0xF0..=0xFF => {
                let lo = self.imm(mem);
                let hi = self.imm(mem);
                let word = u16::from_le_bytes([lo, hi]);
                match alt {
                    0 => self.set(mem, n, word),
                    2 => {
                        let v = self.r[n];
                        self.store_word(mem, word, v);
                    }
                    _ => {
                        let v = self.load_word(mem, word);
                        self.set(mem, n, v);
                    }
                }
                self.reset_prefix();
            }
        }
    }

    // Bitmaps.

    #[inline(always)]
    fn set_color(&mut self, mut v: u8) {
        if self.por & 0x04 != 0 {
            v = (v & 0xF0) | (v >> 4);
        }
        self.colr = if self.por & 0x08 != 0 { (self.colr & 0xF0) | (v & 0x0F) } else { v };
    }

    fn bpp(&self) -> u32 {
        match self.scmr & 3 {
            0 => 2,
            3 => 8,
            _ => 4,
        }
    }

    /// The address in RAM of the tile row holding pixel (x, y).
    #[inline(always)]
    fn tile_row(&self, x: u8, y: u8) -> u32 {
        let (x, y) = (x as u32, y as u32);
        let height = (self.scmr >> 2 & 1) | (self.scmr >> 4 & 2);
        let tile = if self.por & 0x10 != 0 || height == 3 {
            (y >> 7) * 0x200 + (x >> 7) * 0x100 + ((y >> 3) & 0x0F) * 0x10 + ((x >> 3) & 0x0F)
        } else {
            let column = [0x10, 0x14, 0x18][height as usize];
            (x >> 3) * column + (y >> 3)
        };
        self.scbr as u32 * 0x400 + tile * 8 * self.bpp() + (y & 7) * 2
    }

    fn plot(&mut self, mem: &mut Mem) {
        let x = self.r[1] as u8;
        let y = self.r[2] as u8;
        let bpp = self.bpp();
        let mut color = self.colr;
        if self.por & 0x02 != 0 && bpp != 8 && (x ^ y) & 1 != 0 {
            color >>= 4;
        }
        let visible_bits = if bpp == 8 && self.por & 0x08 != 0 { 0x0F } else { ((1u16 << bpp) - 1) as u8 };
        let opaque = self.por & 0x01 != 0 || color & visible_bits != 0;
        self.spend(1);
        // The pixel cache: a new row goes out, with a read first when it wasn't all set.
        let row = (x & 0xF8, y);
        if self.pixel_row != Some(row) {
            self.flush_pixels(mem);
            self.pixel_row = Some(row);
        }
        if opaque {
            let addr = self.tile_row(x, y);
            let bit = 7 - (x & 7);
            for plane in 0..bpp {
                let at = addr + (plane >> 1) * 0x10 + (plane & 1);
                let old = mem.ram_read(at);
                let new = if color >> plane & 1 != 0 { old | 1 << bit } else { old & !(1 << bit) };
                mem.ram_write(at, new);
            }
            self.pixel_count += 1;
            if self.pixel_count == 8 {
                self.flush_pixels(mem);
            }
        }
        self.r[1] = self.r[1].wrapping_add(1);
    }

    /// The pixel cache's row goes to RAM: the time it takes.
    fn flush_pixels(&mut self, _mem: &mut Mem) {
        if self.pixel_count > 0 {
            let bytes = self.bpp() as u64;
            let reads = if self.pixel_count < 8 { bytes } else { 0 };
            let cycles = (bytes + reads) * self.mem_cycles();
            self.spend(cycles);
        }
        self.pixel_count = 0;
        self.pixel_row = None;
    }

    fn rpix(&mut self, mem: &mut Mem) -> u8 {
        self.flush_pixels(mem);
        let x = self.r[1] as u8;
        let y = self.r[2] as u8;
        let addr = self.tile_row(x, y);
        let bit = 7 - (x & 7);
        let mut v = 0u8;
        for plane in 0..self.bpp() {
            let at = addr + (plane >> 1) * 0x10 + (plane & 1);
            if mem.ram_read(at) >> bit & 1 != 0 {
                v |= 1 << plane;
            }
        }
        let cycles = self.bpp() as u64 * self.mem_cycles();
        self.spend(cycles);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_code(code: &[u8]) -> (Gsu, Vec<u8>) {
        let mut rom = vec![0u8; 0x8000];
        rom[..code.len()].copy_from_slice(code);
        let mut ram = vec![0u8; 0x8000];
        let mut generation = 0;
        let mut gsu = Gsu::new(4);
        {
            let mut mem = Mem { rom: &rom, ram: &mut ram, generation: &mut generation, log: &mut Log::default() };
            gsu.write_io(&mut mem, 0x303A, 0x18);
            gsu.write_io(&mut mem, 0x301E, 0x00);
            gsu.write_io(&mut mem, 0x301F, 0x00);
            gsu.run(&mut mem, 100_000);
        }
        (gsu, ram)
    }

    #[test]
    fn iwt_add_and_stop() {
        // IWT R1,#$1234 ; IWT R2,#$0101 ; FROM R1 ; TO R3 ; ADD R2 ; STOP ; NOP
        let (gsu, _) = run_code(&[0xF1, 0x34, 0x12, 0xF2, 0x01, 0x01, 0xB1, 0x13, 0x52, 0x00, 0x01]);
        assert_eq!(gsu.r[3], 0x1335);
        assert!(!gsu.running());
        assert!(gsu.irq_line());
        assert_eq!(gsu.r[15], 11);
    }

    #[test]
    fn a_branch_runs_the_byte_after_it_first() {
        // BRA +2 ; INC R1 ; INC R2 ; INC R3 ; STOP ; NOP
        let (gsu, _) = run_code(&[0x05, 0x02, 0xD1, 0xD2, 0xD3, 0x00, 0x01]);
        assert_eq!(gsu.r[1], 1);
        assert_eq!(gsu.r[2], 0);
        assert_eq!(gsu.r[3], 1);
    }

    #[test]
    fn merge_sets_every_flag_by_the_bits_it_finds() {
        // IWT R7,#hi ; IWT R8,#lo ; MERGE ; STOP ; NOP
        let flags = |r7: u8, r8: u8| {
            let (gsu, _) = run_code(&[0xF7, 0x55, r7, 0xF8, 0x55, r8, 0x70, 0x00, 0x01]);
            assert_eq!(gsu.r[0], u16::from_be_bytes([r7, r8]));
            gsu.sfr & (S | OV | CY | Z)
        };
        assert_eq!(flags(0x0F, 0x0F), 0);
        assert_eq!(flags(0x10, 0x00), Z);
        assert_eq!(flags(0x00, 0x20), Z | CY);
        assert_eq!(flags(0x40, 0x00), Z | CY | OV);
        assert_eq!(flags(0x00, 0x80), Z | CY | OV | S);
    }

    #[test]
    fn clearing_go_after_a_stop_empties_the_cache() {
        let (mut gsu, _) = run_code(&[0x02, 0x00, 0x01]);
        assert!(gsu.cached.iter().any(|&c| c));
        let mut generation = 0;
        gsu.write_io(&mut Mem { rom: &[], ram: &mut [], generation: &mut generation, log: &mut Log::default() }, 0x3030, 0);
        assert!(!gsu.cached.iter().any(|&c| c));
    }

    #[test]
    fn stw_and_ldw_reach_ram() {
        // IWT R0,#$BEEF ; IWT R1,#$0010 ; STW (R1) ; TO R5 ; LDW (R1) ; STOP ; NOP
        let (gsu, ram) = run_code(&[0xF0, 0xEF, 0xBE, 0xF1, 0x10, 0x00, 0x31, 0x15, 0x41, 0x00, 0x01]);
        assert_eq!(ram[0x10], 0xEF);
        assert_eq!(ram[0x11], 0xBE);
        assert_eq!(gsu.r[5], 0xBEEF);
    }

    /// Runs `code` and a STOP at ROM $8000 with R1-R14 and SFR's flags set, over 64 KiB each of
    /// ROM ($8000 up: the code, then a byte's own address, folded) and RAM (likewise).
    fn run_with(code: &[u8], regs: &[(usize, u16)], flags: u16) -> (Gsu, Vec<u8>) {
        let own = |i: usize| (i ^ i >> 8) as u8;
        let mut rom: Vec<u8> = (0..0x10000).map(own).collect();
        rom[..code.len()].copy_from_slice(code);
        rom[code.len()..code.len() + 2].copy_from_slice(&[0x00, 0x01]);
        let mut ram: Vec<u8> = (0..0x10000).map(own).collect();
        (run_in(&rom, &mut ram, code, regs, flags), ram)
    }

    /// The same for code already in `rom`.
    fn run_in(rom: &[u8], ram: &mut [u8], code: &[u8], regs: &[(usize, u16)], flags: u16) -> Gsu {
        let mut generation = 0;
        let mut gsu = Gsu::new(4);
        let mut mem = Mem { rom, ram, generation: &mut generation, log: &mut Log::default() };
        gsu.write_io(&mut mem, 0x303A, 0x18);
        for &(n, v) in regs {
            gsu.r[n] = v;
            if n == 14 {
                gsu.load_rom_buffer(&mut mem);
            }
        }
        gsu.r[15] = 0x8000;
        gsu.sfr = flags | GO;
        gsu.start(&mut mem);
        gsu.run(&mut mem, 100_000);
        assert!(!gsu.running(), "{code:02x?} stops");
        assert_eq!(gsu.sfr & (ALT1 | ALT2 | B), 0, "{code:02x?} drops the prefixes");
        gsu
    }

    /// What fullsnes's tables say each ALU opcode does: the result, if it is kept, and the flags.
    fn alu(alt: u8, op: u8, s: u16, r: &[u16; 16], was: u16) -> (Option<u16>, u16) {
        let n = (op & 15) as usize;
        let cy = (was & CY != 0) as i32;
        let bit = |f: u16, on: bool| if on { f } else { 0 };
        let sz = |v: u16| bit(S, v >= 0x8000) | bit(Z, v == 0);
        let low = |v: u16| bit(S, v & 0x80 != 0) | bit(Z, v == 0);
        // Flags a table shows as "-" stay.
        let keep = |mask: u16| was & mask;
        let rn = r[n];
        let imm = n as u16;
        match (op, alt) {
            (0x03, _) => (Some(s / 2), sz(s / 2) | bit(CY, s % 2 == 1) | keep(OV)),
            (0x04, _) => {
                let v = (s as i32 * 2 + cy) as u16;
                (Some(v), sz(v) | bit(CY, s >= 0x8000) | keep(OV))
            }
            (0x4D, _) => (Some(s.swap_bytes()), sz(s.swap_bytes()) | keep(OV | CY)),
            (0x4F, _) => (Some(s ^ 0xFFFF), sz(s ^ 0xFFFF) | keep(OV | CY)),
            (0x50..=0x6F, _) => {
                let sub = op >= 0x60;
                let (b, carry, kept) = match (sub, alt) {
                    (false, 0) => (rn, 0, true),
                    (false, 1) => (rn, cy, true),
                    (false, 2) => (imm, 0, true),
                    (false, _) => (imm, cy, true),
                    (true, 0) => (rn, 0, true),
                    (true, 1) => (rn, 1 - cy, true),
                    (true, 2) => (imm, 0, true),
                    (true, _) => (rn, 0, false),
                };
                let sign = if sub { -1 } else { 1 };
                let wide = s as i32 + sign * (b as i32 + carry);
                let signed = s as i16 as i32 + sign * (b as i16 as i32 + carry);
                let v = wide as u16;
                let cy = if sub { wide >= 0 } else { wide > 0xFFFF };
                (kept.then_some(v), sz(v) | bit(CY, cy) | bit(OV, signed != v as i16 as i32))
            }
            (0x70, _) => {
                let v = r[7] / 0x100 * 0x100 + r[8] / 0x100;
                let any = |mask: u16| v & mask != 0;
                (Some(v), bit(S, any(0x8080)) | bit(OV, any(0xC0C0)) | bit(CY, any(0xE0E0)) | bit(Z, any(0xF0F0)))
            }
            (0x71..=0x7F | 0xC1..=0xCF, _) => {
                let b = if alt >= 2 { imm } else { rn };
                let v = match (op >> 4, alt & 1) {
                    (7, 0) => s & b,
                    (7, _) => s & (b ^ 0xFFFF),
                    (_, 0) => s | b,
                    _ => s ^ b,
                };
                (Some(v), sz(v) | keep(OV | CY))
            }
            (0x80..=0x8F, _) => {
                let b = if alt >= 2 { imm } else { rn } as u8;
                let v = if alt & 1 == 0 { s as i8 as i32 * b as i8 as i32 } else { s as u8 as i32 * b as i32 } as u16;
                (Some(v), sz(v) | keep(OV | CY))
            }
            (0x95, _) => (Some(s as i8 as u16), sz(s as i8 as u16) | keep(OV | CY)),
            (0x96, _) => {
                let v = if alt & 1 != 0 && s == 0xFFFF { 0 } else { (s as i16 as i32).div_euclid(2) as u16 };
                (Some(v), sz(v) | bit(CY, s % 2 == 1) | keep(OV))
            }
            (0x97, _) => {
                let v = s / 2 + 0x8000 * cy as u16;
                (Some(v), sz(v) | bit(CY, s % 2 == 1) | keep(OV))
            }
            (0x9E, _) => (Some(s % 0x100), low(s % 0x100) | keep(OV | CY)),
            (0xC0, _) => (Some(s / 0x100), low(s / 0x100) | keep(OV | CY)),
            (0x9F, _) => {
                let product = s as i16 as i32 * r[6] as i16 as i32;
                let v = (product >> 16) as u16;
                (Some(v), sz(v) | bit(CY, product & 0x8000 != 0) | keep(OV))
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn every_alu_opcode_gives_its_result_and_flags() {
        let values = [0, 1, 0x0F, 0x7F, 0x80, 0xFF, 0x1234, 0x7FFF, 0x8000, 0x80FF, 0xEDCC, 0xFFFF];
        let prefixes: [&[u8]; 5] = [&[], &[0x3D], &[0x3E], &[0x3F], &[0x3D, 0x3E]];
        let ops = [0x03, 0x04, 0x4D, 0x4F, 0x95, 0x96, 0x97, 0x9E, 0x9F, 0xC0].into_iter();
        let mut rom = [0u8; 0x8000];
        for op in ops.chain(0x50..=0x8F).chain(0xC1..=0xCF) {
            for (prefix, alt) in prefixes.iter().zip([0, 1, 2, 3, 3]) {
                for (i, &s) in values.iter().enumerate() {
                    for (j, &b) in values.iter().enumerate() {
                        let mut r = [0u16; 16];
                        for (n, r) in r.iter_mut().enumerate().take(15) {
                            // The operand in each register it can come from; the others differ.
                            *r = if n == (op & 15) as usize || n == 6 || n == 8 { b } else { values[(i + j + n) % 12] };
                        }
                        // FROM R9 ; TO R10, unless the operand is there.
                        let (from, to) = if (9..=10).contains(&(op & 15)) { (11, 12) } else { (9, 10) };
                        r[from] = s;
                        let was = if (i + j) % 2 == 0 { OV | CY } else { 0 };
                        let regs: Vec<_> = r.into_iter().enumerate().take(15).collect();
                        let code = [&[0xB0 | from as u8, 0x10 | to as u8], *prefix, &[op]].concat();
                        // R15 as an operand is the address after the opcode.
                        r[15] = 0x8000 + code.len() as u16;
                        rom[..code.len()].copy_from_slice(&code);
                        rom[code.len()..code.len() + 2].copy_from_slice(&[0x00, 0x01]);
                        let gsu = run_in(&rom, &mut [], &code, &regs, was);
                        let (result, flags) = alu(alt, op, s, &r, was);
                        let what = format!("{code:02x?} on {s:04x}, {b:04x}");
                        assert_eq!(gsu.r[to], result.unwrap_or(r[to]), "{what}");
                        assert_eq!(gsu.sfr & (OV | S | CY | Z), flags, "{what}: flags");
                        for n in 0..15 {
                            let low_word = op == 0x9F && alt & 1 != 0 && n == 4;
                            if n != to && !low_word {
                                assert_eq!(gsu.r[n], r[n], "{what}: R{n}");
                            }
                        }
                        if op == 0x9F && alt & 1 != 0 {
                            assert_eq!(gsu.r[4], s.wrapping_mul(b), "{what}: R4");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn both_multiplies_can_write_r4() {
        let regs = [(0, 0x4000), (4, 0x5555), (6, 0x4000)];
        assert_eq!(run_with(&[0x14, 0x9F], &regs, 0).0.r[4], 0x1000);
        assert_eq!(run_with(&[0x14, 0x3D, 0x9F], &regs, 0).0.r[4], 0x1000);
    }

    #[test]
    fn inc_dec_and_moves_flags() {
        let flags = |code: &[u8], v: u16, was: u16| {
            let gsu = run_with(code, &[(3, v)], was).0;
            (gsu.r[3], gsu.r[5], gsu.sfr & (OV | S | CY | Z))
        };
        assert_eq!(flags(&[0xD3], 0xFFFF, OV | CY), (0, 0, Z | OV | CY));
        assert_eq!(flags(&[0xD3], 0x7FFF, 0), (0x8000, 0, S));
        assert_eq!(flags(&[0xE3], 1, OV | CY), (0, 0, Z | OV | CY));
        assert_eq!(flags(&[0xE3], 0, 0), (0xFFFF, 0, S));
        // WITH R3 ; TO R5 is MOVE, WITH R5 ; FROM R3 is MOVES.
        assert_eq!(flags(&[0x23, 0x15], 0x8080, Z | CY), (0x8080, 0x8080, Z | CY));
        assert_eq!(flags(&[0x25, 0xB3], 0x8080, Z | CY), (0x8080, 0x8080, S | OV | CY));
        assert_eq!(flags(&[0x25, 0xB3], 0, OV), (0, 0, Z));
        assert_eq!(flags(&[0x25, 0xB3], 0x0080, 0), (0x80, 0x80, OV));
        assert_eq!(flags(&[0x25, 0xB3], 0x8000, OV), (0x8000, 0x8000, S));
        // IBT and IWT leave them.
        assert_eq!(flags(&[0xA5, 0x80], 0, Z | OV), (0, 0xFF80, Z | OV));
        assert_eq!(flags(&[0xF5, 0x34, 0x92], 0, S | CY), (0, 0x9234, S | CY));
    }

    #[test]
    fn every_load_and_store_reaches_its_bytes() {
        let own = |i: usize| (i ^ i >> 8) as u8 as u16;
        let all = OV | S | CY | Z;
        let regs = [(0, 0xABCD), (3, 0x4568), (5, 0x1122), (14, 0x9234)];
        let load = |code: &[u8]| {
            let gsu = run_with(code, &regs, all).0;
            assert_eq!(gsu.sfr & all, all, "{code:02x?} leaves the flags");
            gsu.r[5]
        };
        let word = |i: usize| own(i) | own(i ^ 1) << 8;
        assert_eq!(load(&[0x15, 0x43]), word(0x4568), "LDW");
        assert_eq!(load(&[0x15, 0x3D, 0x43]), own(0x4568), "LDB");
        assert_eq!(load(&[0x3D, 0xF5, 0x69, 0x45]), word(0x4569), "LM, odd: bytes swapped");
        assert_eq!(load(&[0x3D, 0xA5, 0x91]), word(0x122), "LMS");
        // ROM $00:9234 is at offset $1234.
        let byte = own(0x1234);
        assert_eq!(load(&[0x15, 0xEF]), byte, "GETB");
        assert_eq!(load(&[0xB5, 0x15, 0x3D, 0xEF]), byte << 8 | 0x22, "GETBH");
        assert_eq!(load(&[0xB5, 0x15, 0x3E, 0xEF]), 0x1100 | byte, "GETBL");
        assert_eq!(load(&[0x15, 0x3F, 0xEF]), byte as i8 as u16, "GETBS");

        let store = |code: &[u8], at: usize, bytes: &[u8]| {
            let (gsu, ram) = run_with(code, &regs, all);
            assert_eq!(gsu.sfr & all, all, "{code:02x?} leaves the flags");
            for (i, &v) in ram.iter().enumerate() {
                let want = if (at..at + bytes.len()).contains(&i) { bytes[i - at] as u16 } else { own(i) };
                assert_eq!(v as u16, want, "{code:02x?} at {i:04x}");
            }
        };
        store(&[0x33], 0x4568, &[0xCD, 0xAB]);
        store(&[0x3D, 0x33], 0x4568, &[0xCD]);
        store(&[0x3E, 0xF5, 0x69, 0x45], 0x4568, &[0x11, 0x22]);
        store(&[0x3E, 0xA5, 0x91], 0x122, &[0x22, 0x11]);
        // LMS then SBK writes back where it read.
        store(&[0x3D, 0xA7, 0x91, 0xB5, 0x90], 0x122, &[0x22, 0x11]);
    }

    #[test]
    fn every_branch_goes_by_its_flags() {
        for op in 0x05..=0x0F {
            for bits in 0..16 {
                let on = |n: u16| bits >> n & 1 != 0;
                let (z, cy, s, ov) = (on(0), on(1), on(2), on(3));
                let taken = match op {
                    0x05 => true,
                    0x06 => s == ov,
                    0x07 => s != ov,
                    0x08 => !z,
                    0x09 => z,
                    0x0A => !s,
                    0x0B => s,
                    0x0C => !cy,
                    0x0D => cy,
                    0x0E => !ov,
                    _ => ov,
                };
                // Bxx +2 ; NOP ; IBT R1,#1 ; (here) STOP
                let gsu = run_with(&[op, 0x03, 0x01, 0xA1, 0x01], &[], bits << 1).0;
                assert_eq!(gsu.r[1], !taken as u16, "{op:02x} with {bits:04b}");
                assert_eq!(gsu.sfr & (OV | S | CY | Z), bits << 1);
            }
        }
        // A prefix goes through a branch: WITH R3 ; BRA +1 ; TO R5 (the byte after) is MOVE.
        assert_eq!(run_with(&[0x23, 0x05, 0x01, 0x15], &[(3, 0x1234)], 0).0.r[5], 0x1234);
    }

    #[test]
    fn jumps_links_and_loops() {
        // IBT R12,#5 ; MOVE R13,R15 ; INC R1 (the loop) ; LOOP ; INC R2 (the byte after)
        let gsu = run_with(&[0xAC, 0x05, 0x2F, 0x1D, 0xD1, 0x3C, 0xD2], &[], 0).0;
        assert_eq!((gsu.r[1], gsu.r[2], gsu.r[12]), (5, 5, 0));
        // LINK #4 ; IWT R15,#$8007 ; NOP ; INC R1 (skipped) ; INC R2 ...
        let gsu = run_with(&[0x94, 0xFF, 0x07, 0x80, 0x01, 0xD1, 0xD1, 0xD2], &[], 0).0;
        assert_eq!((gsu.r[1], gsu.r[2], gsu.r[11]), (0, 1, 0x8005));
        // JMP R8 ; INC R1 (run) ; INC R2 (skipped) ; INC R3
        let gsu = run_with(&[0x98, 0xD1, 0xD2, 0xD3], &[(8, 0x8003)], 0).0;
        assert_eq!((gsu.r[1], gsu.r[2], gsu.r[3]), (1, 0, 1));
        // FROM R4 ; LJMP R8 ; NOP ; INC R2 (skipped) ; INC R3, by way of bank $40, where the
        // code is at $0000.
        let gsu = run_with(&[0xB4, 0x3D, 0x98, 0x01, 0xD2, 0xD3], &[(8, 0x40), (4, 5)], 0).0;
        assert_eq!((gsu.pbr, gsu.cbr, gsu.r[2], gsu.r[3]), (0x40, 0, 0, 1));
    }

    #[test]
    fn colours_plots_and_banks() {
        // CMODE, COLOR and GETC by each option, of $5A (from ROM: offset $5A, address $805A).
        let colour = |por: u8, get: bool| {
            let mut code = vec![0xF0, 0xC3, 0x00, 0x4E, 0xA0, por, 0x3D, 0x4E];
            code.extend(if get { vec![0xDF] } else { vec![0xA0, 0x5A, 0x4E] });
            run_with(&code, &[(14, 0x805A)], 0).0.colr
        };
        for get in [false, true] {
            assert_eq!(colour(0, get), 0x5A);
            assert_eq!(colour(4, get), 0x55);
            assert_eq!(colour(8, get), 0xCA);
            assert_eq!(colour(12, get), 0xC5);
        }
        // In 4 colours: COLOR 2 at (9, 3), then RPIX there.
        let (gsu, ram) = run_with(&[0xA0, 0x02, 0x4E, 0x4C, 0xE1, 0x15, 0x3D, 0x4C], &[(1, 9), (2, 3)], CY | OV);
        assert_eq!((gsu.r[1], gsu.r[5] & 3), (9, 2));
        assert_eq!(gsu.sfr & (OV | S | CY | Z), OV | CY);
        // Tile $10 (128 pixels high), row 3: bit 6 off in plane 0 and on in plane 1.
        assert_eq!((ram[0x106] & 0x40, ram[0x107] & 0x40), (0, 0x40));
        // A colour 0 isn't plotted, unless CMODE says so; X goes on either way.
        for (por, want) in [(0, own_bit(0x106)), (1, 0)] {
            let (gsu, ram) = run_with(&[0xA0, por, 0x3D, 0x4E, 0xA0, 0, 0x4E, 0x4C], &[(1, 9), (2, 3)], 0);
            assert_eq!((gsu.r[1], ram[0x106] & 0x40), (10, want));
        }
        // RAMB and ROMB.
        assert_eq!(run_with(&[0xB3, 0x3E, 0xDF], &[(3, 0xFF)], 0).0.rambr, 1);
        assert_eq!(run_with(&[0xB3, 0x3F, 0xDF], &[(3, 0x41)], 0).0.rombr, 0x41);
    }

    fn own_bit(i: usize) -> u8 {
        (i ^ i >> 8) as u8 & 0x40
    }
}
