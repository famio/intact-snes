//! The cartridge: which of the header's places holds a sane header, how that board wires ROM and
//! battery RAM into the CPU's banks, and the RAM itself.

mod likelihood;

use crate::chip::upd::Model;
use crate::chip::sa1::Sa1;
use crate::chip::{Chips, Kind};
use likelihood::likelihood;

pub use likelihood::Layout;

/// Which console a game runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Region {
    /// The Japanese and American one, at about 60.1 frames a second.
    Ntsc,
    /// The European one, at about 50.0.
    Pal,
}

impl Region {
    /// Frames a second, on average.
    pub fn frame_rate(self) -> f64 {
        self.clock_hz() as f64 / self.clocks_per_frame() as f64
    }

    /// The width of one of the picture's dots over its height, on a TV.
    pub fn pixel_aspect(self) -> f64 {
        match self {
            Self::Ntsc => 8.0 / 7.0,
            // The dot clock against that of square pixels.
            Self::Pal => 2_950_000.0 / 2_128_137.0,
        }
    }

    /// The console's master clocks in a second.
    pub fn clock_hz(self) -> u32 {
        match self {
            Self::Ntsc => crate::system::NTSC_HZ as u32,
            Self::Pal => crate::system::PAL_HZ as u32,
        }
    }

    /// Master clocks in a frame, on average, of a game whose picture isn't interlaced.
    pub fn clocks_per_frame(self) -> u32 {
        match self {
            // Every other frame is a dot, 4 clocks, shorter.
            Self::Ntsc => 262 * 1364 - 2,
            Self::Pal => 312 * 1364,
        }
    }
}

/// What the CPU finds at an address on the cartridge's side of the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Rom(u32),
    Ram(u32),
    /// The coprocessor answers.
    Chip,
    None,
}

#[derive(Clone, Debug)]
pub struct Header {
    pub layout: Layout,
    pub region: Region,
    pub title: String,
    /// Bytes of battery RAM, 0 for none.
    pub ram_size: usize,
    pub battery: bool,
    /// The board's coprocessor.
    pub chip: Kind,
    /// The ROM's bytes, as the file has them.
    pub rom_len: usize,
}

/// `rom` but for a copier's 512-byte header, which sits before a ROM whose size is 512 past a
/// multiple of 32 KiB.
pub fn without_copier_header(rom: &[u8]) -> &[u8] {
    if rom.len() % 0x8000 == 0x200 { &rom[0x200..] } else { rom }
}

impl Header {
    /// The NEC DSP's program a DSP-n or Seta board needs.
    pub fn upd_model(&self) -> Option<Model> {
        match self.chip {
            Kind::Dsp => Some(Model::dsp(&self.title)),
            Kind::St010 => Some(Model::seta(&self.title, self.rom_len)),
            _ => None,
        }
    }

    /// Whether a save of `len` bytes fits: the battery's size, or for a clock chip's game
    /// the RAM alone (a save from elsewhere, without the time).
    pub fn save_fits(&self, len: usize) -> bool {
        let full = self.battery_len();
        full > 0 && (len == full || (self.ram_size > 0 && len == self.ram_size && self.chip != Kind::St010))
    }

    /// Bytes the battery keeps: the RAM, or the Seta chips' own 4 KiB.
    pub fn battery_len(&self) -> usize {
        if !self.battery {
            return 0;
        }
        let rtc = match self.chip {
            Kind::Srtc => 8,
            Kind::Spc7110 { rtc: true } => crate::chip::rtc::RtcKept::LEN,
            _ => 0,
        };
        if self.chip == Kind::St010 { 0x1000 } else { self.ram_size + rtc }
    }

    pub fn read(rom: &[u8]) -> Self {
        let (mut layout, mut at, mut most) = (Layout::LoRom, 0x7FC0, i32::MIN);
        let places = [(Layout::LoRom, 0x7FC0), (Layout::HiRom, 0xFFC0), (Layout::ExHiRom, 0x40_FFC0)];
        for (wired, place) in places {
            if wired == Layout::ExHiRom && rom.len() <= 0x40_0000 {
                continue;
            }
            if let Some(points) = likelihood(rom, place, wired)
                && points > most
            {
                (layout, at, most) = (wired, place, points);
            }
        }
        let h = rom.get(at..at + 0x40).map_or([0; 0x40], |h| h.try_into().unwrap());
        let title = h[..0x15]
            .iter()
            .map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { ' ' })
            .collect::<String>()
            .trim_end()
            .to_string();
        let ram_size = match h[0x18] {
            0 => 0,
            n @ 1..=8 => 0x400 << n,
            _ => 0,
        };
        let chipset = h[0x16];
        // The sub-type byte ends the extended header, just before the header.
        let subtype = at.checked_sub(1).and_then(|i| rom.get(i)).copied().unwrap_or(0);
        let chip = Kind::from_header(chipset, subtype);
        let battery = matches!(chipset & 0x0F, 0x2 | 0x5 | 0x6 | 0x9 | 0xA);
        let region = match h[0x19] {
            0x02..=0x0C | 0x11 | 0x12 => Region::Pal,
            _ => Region::Ntsc,
        };
        let mut ram_size = if matches!(chipset & 0x0F, 0x1 | 0x2 | 0x4 | 0x5 | 0x9 | 0xA) {
            ram_size
        } else {
            0
        };
        if chip == Kind::SuperFx {
            // The Super FX's RAM size is the extended header's expansion RAM; Star Fox, with
            // no extended header, has 32 KiB.
            let expansion = at.checked_sub(3).and_then(|i| rom.get(i)).copied().unwrap_or(0);
            ram_size = if h[0x1A] == 0x33 && (1..=7).contains(&expansion) { 0x400 << expansion } else { 0x8000 };
        }
        Self {
            layout,
            region,
            title,
            ram_size,
            battery,
            chip,
            rom_len: rom.len(),
        }
    }
}

/// The ROM with its mirrors laid out as the board's address lines see it: a size that is not a
/// power of two repeats its last part up to the next one.
pub fn rom_offset(rom_len: usize, offset: u32) -> u32 {
    if rom_len == 0 {
        return 0;
    }
    let mut offset = offset as usize;
    let mut base = 0;
    let mut len = rom_len;
    // Fold the offset into the ROM the way a board's chip selects do: whole powers of two from
    // the start, then the rest repeated.
    loop {
        let size = len.next_power_of_two();
        offset &= size - 1;
        if offset < len {
            return (base + offset) as u32;
        }
        let first = size / 2;
        base += first;
        offset -= first;
        len -= first;
    }
}

pub struct Cart {
    pub rom: std::sync::Arc<[u8]>,
    pub ram: Vec<u8>,
    pub header: Header,
    /// Changes whenever the battery RAM does.
    pub generation: u64,
    pub chips: Chips,
}

crate::state::snapshot!(Cart { ram: Vec<u8>, chips: Chips } skip { rom, header, generation });

impl Cart {
    /// With the ROM `header` was read from, and the dump its chip takes if there is one.
    pub fn new(rom: Vec<u8>, header: Header, dump: Option<&[u8]>) -> Self {
        let ram = vec![0xFF; header.ram_size];
        let chips = Chips::new(&header, rom.len(), dump);
        Self {
            rom: rom.into(),
            ram,
            header,
            generation: 0,
            chips,
        }
    }

    /// The same cartridge with its RAM as at power-on, sharing the ROM.
    pub fn fresh(&self) -> Self {
        Self {
            rom: self.rom.clone(),
            ram: vec![0xFF; self.ram.len()],
            header: self.header.clone(),
            generation: 0,
            chips: self.chips.fresh(&self.header, self.rom.len()),
        }
    }

    /// Where `bank:addr` goes on this board, for banks the console leaves to the cartridge.
    pub fn target(&self, bank: u8, addr: u16) -> Target {
        let rom_len = self.rom.len();
        if let Some(sa1) = &self.chips.sa1 {
            // The vectors in bank $00 may be the SA-1's registers.
            let system = bank & 0x40 == 0;
            if (system && addr >= 0x8000 && bank != 0x00) || bank >= 0xC0 {
                let o = sa1.rom_offset((bank as u32) << 16 | addr as u32);
                return Target::Rom(rom_offset(rom_len, o));
            }
            if (system && addr >= 0x6000) || (0x40..0x50).contains(&bank) {
                return Target::Chip;
            }
            return Target::None;
        }
        if self.chips.any_upd() && self.upd_port(bank, addr).is_some() {
            return Target::Chip;
        }
        // The CX4's RAM and registers, the vectors it may stand in for, and the save RAM it has no
        // chip for. (Its ROM is said to be off while it's busy; what is read then isn't known.)
        if self.chips.cx4.is_some()
            && (bank & 0x40 == 0 && ((0x6000..0x8000).contains(&addr) || (bank & 0x7F == 0 && addr >= 0xE000))
                || (0x70..0x78).contains(&bank) && addr < 0x8000)
        {
            return Target::Chip;
        }
        if self.chips.obc1 && bank & 0x40 == 0 && (0x6000..0x8000).contains(&addr) {
            return Target::Chip;
        }
        if let Some(sdd1) = &self.chips.sdd1
            && bank >= 0xC0
        {
            return Target::Rom(rom_offset(rom_len, sdd1.rom_offset(bank, addr)));
        }
        if let Some(spc) = &self.chips.spc7110 {
            let b = bank & 0x7F;
            if b < 0x40 {
                if (0x6000..0x8000).contains(&addr) {
                    return Target::Chip;
                }
                if addr >= 0x8000 {
                    return Target::Rom(rom_offset(rom_len, ((b & 0x0F) as u32) << 16 | addr as u32));
                }
                return Target::None;
            }
            // Decompressed data, which Tengai Makyou Zero has DMA read from here.
            if bank == 0x50 {
                return Target::Chip;
            }
            let o = match b {
                0x40..=0x4F => ((b & 0x0F) as u32) << 16 | addr as u32,
                _ => {
                    let block = spc.bank(((b >> 4) - 5) as usize) as u32;
                    0x10_0000 + (block << 20) + (((b & 0x0F) as u32) << 16 | addr as u32)
                }
            };
            return Target::Rom(rom_offset(rom_len, o));
        }
        if self.chips.gsu.is_some() {
            let b = bank & 0x7F;
            let system = b < 0x40;
            if (system && addr >= 0x6000) || (0x40..0x60).contains(&b) || (0x70..0x72).contains(&b) {
                return Target::Chip;
            }
            return Target::None;
        }
        let ram_len = self.ram.len() as u32;
        match self.header.layout {
            Layout::LoRom => {
                let b = (bank & 0x7F) as u32;
                // Battery RAM in banks $70-$7D (and $F0-$FF) below $8000.
                if ram_len > 0 && (0x70..=0x7D).contains(&(bank & 0x7F)) && addr < 0x8000 {
                    return Target::Ram((b - 0x70) * 0x8000 + addr as u32);
                }
                if bank >= 0xF0 && ram_len > 0 && addr < 0x8000 {
                    return Target::Ram((bank as u32 - 0xF0) * 0x8000 + addr as u32);
                }
                if addr >= 0x8000 || (0x40..0x70).contains(&b) || (bank >= 0xC0 && bank < 0xF0) {
                    let offset = b * 0x8000 + (addr as u32 & 0x7FFF);
                    return Target::Rom(rom_offset(rom_len, offset));
                }
                Target::None
            }
            Layout::HiRom | Layout::ExHiRom => {
                let b = bank & 0x7F;
                if ram_len > 0 && b < 0x40 && (0x20..0x40).contains(&b) && (0x6000..0x8000).contains(&addr) {
                    return Target::Ram(((b as u32 - 0x20) * 0x2000) + (addr as u32 - 0x6000));
                }
                let upper = match self.header.layout {
                    Layout::ExHiRom => (bank & 0x80 == 0) as u32 * 0x40_0000,
                    _ => 0,
                };
                if b >= 0x40 || addr >= 0x8000 {
                    let offset = upper + ((b & 0x3F) as u32) * 0x1_0000 + addr as u32;
                    return Target::Rom(rom_offset(rom_len, offset));
                }
                Target::None
            }
        }
    }
}

/// What the NEC DSP answers at an address: its data register, its status, or (Seta) its RAM.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdPort {
    Data,
    Status,
    Ram(u16),
}

impl Cart {
    fn upd_port(&self, bank: u8, addr: u16) -> Option<UpdPort> {
        let b = bank & 0x7F;
        let st01x = self.header.chip == Kind::St010;
        if st01x {
            return match b {
                0x60..=0x67 if addr < 0x1000 => Some(if addr & 1 == 0 { UpdPort::Data } else { UpdPort::Status }),
                0x68..=0x6F if addr < 0x1000 => Some(UpdPort::Ram(addr)),
                _ => None,
            };
        }
        let port = |status: bool| Some(if status { UpdPort::Status } else { UpdPort::Data });
        match self.header.layout {
            Layout::LoRom if self.rom.len() > 0x10_0000 => {
                if (0x60..0x70).contains(&b) && addr < 0x8000 { port(addr & 0x4000 != 0) } else { None }
            }
            Layout::LoRom => {
                // Boards with RAM put the DSP at $20-$3F, those without at $30-$3F.
                let first = if self.ram.is_empty() { 0x30 } else { 0x20 };
                if (first..0x40).contains(&b) && addr >= 0x8000 { port(addr & 0x4000 != 0) } else { None }
            }
            _ => {
                if b < 0x20 && (0x6000..0x8000).contains(&addr) { port(addr & 0x1000 != 0) } else { None }
            }
        }
    }
}

/// The OBC1's ports at $7FF0-$7FF4 reach sprite tables kept in the RAM; the rest of
/// $6000-$7FFF is the RAM.
fn obc1_slot(ram: &[u8], a: u16) -> Option<(usize, Option<u32>)> {
    let base = if ram[0x1FF5 % ram.len()] & 1 != 0 { 0x1800 } else { 0x1C00 };
    let index = (ram[0x1FF6 % ram.len()] & 0x7F) as usize;
    match a {
        0x7FF0..=0x7FF3 => Some((base + index * 4 + (a - 0x7FF0) as usize, None)),
        0x7FF4 => Some((base + 0x200 + index / 4, Some((index as u32 & 3) * 2))),
        _ => None,
    }
}

fn obc1_read(ram: &[u8], a: u16) -> u8 {
    let at = obc1_slot(ram, a).map_or((a as usize - 0x6000) & 0x1FFF, |(at, _)| at);
    ram[at % ram.len()]
}

fn obc1_write(ram: &mut [u8], a: u16, v: u8) {
    match obc1_slot(ram, a) {
        Some((at, Some(shift))) => {
            let i = at % ram.len();
            ram[i] = (ram[i] & !(3 << shift)) | (v & 3) << shift;
        }
        Some((at, None)) => {
            let i = at % ram.len();
            ram[i] = v;
        }
        None => {
            let i = ((a as usize - 0x6000) & 0x1FFF) % ram.len();
            ram[i] = v;
        }
    }
}

/// Whether `addr` falls among a coprocessor's registers in the console's $2000-$5FFF.
fn io_of(range: &[(u16, u16)], addr: u32) -> bool {
    let a = addr as u16;
    range.iter().any(|&(lo, hi)| (lo..=hi).contains(&a))
}

impl Cart {
    /// Whether a read of `addr` sees memory that the coprocessor can't touch until the console
    /// writes to it: a stopped GSU's ROM and RAM. Then the read needs the chip run up to now
    /// no more than a read of the console's own memory does.
    pub fn chip_passive(&self, addr: u32) -> bool {
        let io = addr & 0x40_0000 == 0 && (addr as u16) < 0x6000;
        !io && self.chips.gsu.as_ref().is_some_and(|gsu| !gsu.running())
    }

    /// Where the 8 KiB page at `addr` is while it is passive (`chip_passive`), when it is all
    /// in one piece: in ROM (`true`) or RAM, and its offset there.
    pub fn passive_page(&self, addr: u32) -> Option<(bool, u32)> {
        if let Some(sa1) = &self.chips.sa1 {
            // The vectors' page can't be read as it is.
            let page = addr & !0x1FFF;
            let whole = Sa1::rom_only(page) && Sa1::rom_only(page | 0x1FEA) && self.rom.len() % 0x2000 == 0;
            return whole.then(|| (true, rom_offset(self.rom.len(), sa1.rom_offset(addr))));
        }
        if !self.chip_passive(addr) {
            return None;
        }
        let gsu = self.chips.gsu.as_ref()?;
        let bank = (addr >> 16) as u8 & 0x7F;
        let a = addr as u16;
        let in_ram = (0x70..0x72).contains(&bank) || (bank < 0x40 && a < 0x8000);
        if in_ram {
            let len = self.ram.len();
            let o = if bank < 0x40 { 0 } else { ((bank as usize & 1) << 16) | a as usize };
            let ok = gsu.snes_owns_ram() && len >= 0x2000 && len.is_power_of_two();
            return ok.then_some((false, (o % len.max(1)) as u32));
        }
        if !gsu.snes_owns_rom() || self.rom.len() % 0x2000 != 0 {
            return None;
        }
        let o = if bank < 0x40 {
            (bank as u32) << 15 | (a & 0x7FFF) as u32
        } else {
            ((bank & 0x1F) as u32) << 16 | a as u32
        };
        let base = rom_offset(self.rom.len(), o);
        let whole = base % 0x2000 == 0 && rom_offset(self.rom.len(), o + 0x1FFF) == base + 0x1FFF;
        whole.then_some((true, base))
    }

    /// A read the coprocessor answers, at `addr` on the cartridge's side or among its registers
    /// in the console's $2000-$5FFF; `None` where it has nothing.
    pub fn chip_read(&mut self, addr: u32, open: u8) -> Option<u8> {
        let Cart { rom, ram, generation, chips, .. } = self;
        let io = addr & 0x40_0000 == 0 && (addr as u16) < 0x6000;
        if let Some(sa1) = &mut chips.sa1 {
            if io && !io_of(&[(0x2200, 0x23FF), (0x3000, 0x37FF)], addr) {
                return None;
            }
            let mut mem = crate::chip::sa1::Mem { rom, bwram: ram, generation };
            return Some(sa1.snes_read(&mut mem, addr, open));
        }
        let a = addr as u16;
        // The clock chips' time, worked out only for them: the division is slow.
        let (real, clock, hz) = (chips.real, chips.clock, chips.master_hz);
        let now = move || real.at(clock, hz);
        if let Some(sdd1) = &chips.sdd1 {
            return if io { sdd1.read(a) } else { None };
        }
        if let Some(spc) = &mut chips.spc7110 {
            let data = |o: u32| rom[rom_offset(rom.len(), 0x10_0000 + o) as usize];
            if addr & 0x40_0000 != 0 {
                return Some(spc.read_decompressed(&data));
            }
            if io {
                if !(0x4800..0x4850).contains(&a) {
                    return None;
                }
                return Some(spc.read(&data, a, now()));
            }
            // $6000-$7FFF: the battery RAM, when it's on.
            if !spc.sram_enabled() || ram.is_empty() {
                return Some(open);
            }
            return Some(ram[(a as usize - 0x6000) % ram.len()]);
        }
        if let Some(srtc) = &mut chips.srtc {
            return (io && a == 0x2800).then(|| (open & 0xF0) | srtc.read(now(), clock, hz));
        }
        if let Some(st018) = &mut chips.st018 {
            return if io { st018.read(a) } else { None };
        }
        if chips.obc1 {
            if io || ram.is_empty() {
                return None;
            }
            return Some(obc1_read(ram, a));
        }
        if let Some(cx4) = &mut chips.cx4 {
            let a = addr as u16;
            if io {
                return None;
            }
            if a < 0x8000 {
                return Some(if addr & 0x40_0000 == 0 { cx4.read(a) } else { 0 });
            }
            if let Some(v) = cx4.vector(a) {
                return Some(v);
            }
            let o = ((addr >> 16) & 0x7F) << 15 | (addr & 0x7FFF);
            return Some(rom.get(rom_offset(rom.len(), o) as usize).copied().unwrap_or(open));
        }
        if chips.upd.is_some() {
            let port = self.upd_port((addr >> 16) as u8, addr as u16)?;
            let upd = self.chips.upd.as_mut().unwrap();
            return Some(match port {
                UpdPort::Data => upd.read_dr(),
                UpdPort::Status => upd.read_sr(),
                UpdPort::Ram(a) => upd.read_ram(a),
            });
        }
        if chips.dsp1.is_some() {
            let port = self.upd_port((addr >> 16) as u8, addr as u16)?;
            let dsp1 = self.chips.dsp1.as_mut().unwrap();
            return Some(if matches!(port, UpdPort::Data) { dsp1.read_dr() } else { dsp1.read_sr() });
        }
        if chips.dsp2.is_some() {
            let port = self.upd_port((addr >> 16) as u8, addr as u16)?;
            let dsp2 = self.chips.dsp2.as_mut().unwrap();
            return Some(if matches!(port, UpdPort::Data) { dsp2.read_dr() } else { dsp2.read_sr() });
        }
        if chips.dsp3.is_some() {
            let port = self.upd_port((addr >> 16) as u8, addr as u16)?;
            let dsp3 = self.chips.dsp3.as_mut().unwrap();
            return Some(if matches!(port, UpdPort::Data) { dsp3.read_dr() } else { dsp3.read_sr() });
        }
        if let Some(gsu) = &mut chips.gsu {
            let a = addr as u16;
            if io {
                return io_of(&[(0x3000, 0x34FF)], addr).then(|| gsu.read_io(a, open));
            }
            let bank = (addr >> 16) as u8 & 0x7F;
            let in_ram = (0x70..0x72).contains(&bank) || (bank < 0x40 && a < 0x8000);
            if in_ram {
                if !gsu.snes_owns_ram() || ram.is_empty() {
                    return Some(open);
                }
                let o = if bank < 0x40 { (a & 0x1FFF) as usize } else { ((bank as usize & 1) << 16) | a as usize };
                return Some(ram[o % ram.len()]);
            }
            if !gsu.snes_owns_rom() {
                return Some(crate::chip::gsu::Gsu::rom_while_running(a));
            }
            let o = if bank < 0x40 {
                (bank as u32) << 15 | (a & 0x7FFF) as u32
            } else {
                ((bank & 0x1F) as u32) << 16 | a as u32
            };
            return Some(rom.get(rom_offset(rom.len(), o) as usize).copied().unwrap_or(open));
        }
        None
    }

    /// The DSP-1's, 2's or 3's stand-in's port at `addr`, by master clock `clock`: takes a byte, or
    /// gives one, and the clock until which it gives the same if that is its status.
    #[inline]
    pub fn dsp_port(&mut self, addr: u32, write: Option<u8>, clock: u64) -> Option<(u8, Option<u64>)> {
        if self.chips.dsp1.is_none() && self.chips.dsp2.is_none() && self.chips.dsp3.is_none() {
            return None;
        }
        let status = matches!(self.upd_port((addr >> 16) as u8, addr as u16)?, UpdPort::Status);
        self.chips.clock = clock;
        macro_rules! port {
            ($dsp:expr) => {{
                let dsp = $dsp;
                dsp.run(clock);
                match write {
                    Some(v) if !status => {
                        dsp.write_dr(v);
                        (0, None)
                    }
                    Some(_) => (0, None),
                    None if status => (dsp.read_sr(), Some(dsp.stays())),
                    None => (dsp.read_dr(), None),
                }
            }};
        }
        let chips = &mut self.chips;
        Some(if let Some(dsp1) = &mut chips.dsp1 {
            port!(dsp1)
        } else if let Some(dsp2) = &mut chips.dsp2 {
            port!(dsp2)
        } else {
            port!(chips.dsp3.as_mut()?)
        })
    }

    /// Until which clock the Cx4 says the same at `addr`, if that is its status.
    pub fn cx4_stays(&mut self, addr: u32) -> Option<u64> {
        let cx4 = self.chips.cx4.as_mut()?;
        (addr & 0x40_FFFF == 0x7F5E).then(|| cx4.stays(&self.rom))
    }

    /// A write the coprocessor may take; `true` when the ROM's mapping changed.
    pub fn chip_write(&mut self, addr: u32, v: u8) -> bool {
        let Cart { rom, ram, generation, chips, .. } = self;
        let io = addr & 0x40_0000 == 0 && (addr as u16) < 0x6000;
        if let Some(sa1) = &mut chips.sa1 {
            if io && !io_of(&[(0x2200, 0x23FF), (0x3000, 0x37FF)], addr) {
                return false;
            }
            let mut mem = crate::chip::sa1::Mem { rom, bwram: ram, generation };
            return sa1.snes_write(&mut mem, addr, v);
        }
        let a = addr as u16;
        // The clock chips' time, worked out only for them: the division is slow.
        let (real, clock, hz) = (chips.real, chips.clock, chips.master_hz);
        let now = move || real.at(clock, hz);
        if let Some(sdd1) = &mut chips.sdd1 {
            return io && sdd1.write(a, v);
        }
        if let Some(spc) = &mut chips.spc7110 {
            if io {
                if !(0x4800..0x4850).contains(&a) {
                    return false;
                }
                let data = |o: u32| rom[rom_offset(rom.len(), 0x10_0000 + o) as usize];
                let before = spc.rtc.as_ref().map(|r| r.kept.clone());
                let remap = spc.write(&data, a, v, now());
                if spc.rtc.as_ref().map(|r| &r.kept) != before.as_ref() {
                    *generation += 1;
                }
                return remap;
            }
            if addr & 0x40_0000 == 0 && spc.sram_enabled() && !ram.is_empty() {
                let i = (a as usize - 0x6000) % ram.len();
                if ram[i] != v {
                    ram[i] = v;
                    *generation += 1;
                }
            }
            return false;
        }
        if let Some(srtc) = &mut chips.srtc {
            if io && a == 0x2801 {
                let before = srtc.offset;
                srtc.write(v, now());
                if srtc.offset != before {
                    *generation += 1;
                }
            }
            return false;
        }
        if let Some(st018) = &mut chips.st018 {
            if io {
                st018.write(a, v);
            }
            return false;
        }
        if chips.obc1 {
            if !io && !ram.is_empty() {
                obc1_write(ram, a, v);
                *generation += 1;
            }
            return false;
        }
        if let Some(cx4) = &mut chips.cx4 {
            let a = addr as u16;
            if !io && addr & 0x40_0000 == 0 && a < 0x8000 {
                cx4.write(rom, a, v);
            }
            return false;
        }
        if chips.upd.is_some() {
            if let Some(port) = self.upd_port((addr >> 16) as u8, addr as u16) {
                let upd = self.chips.upd.as_mut().unwrap();
                match port {
                    UpdPort::Data => upd.write_dr(v),
                    UpdPort::Status => {}
                    UpdPort::Ram(a) => upd.write_ram(a, v),
                }
            }
            return false;
        }
        if chips.dsp1.is_some() {
            if let Some(UpdPort::Data) = self.upd_port((addr >> 16) as u8, addr as u16) {
                self.chips.dsp1.as_mut().unwrap().write_dr(v);
            }
            return false;
        }
        if chips.dsp2.is_some() {
            if let Some(UpdPort::Data) = self.upd_port((addr >> 16) as u8, addr as u16) {
                self.chips.dsp2.as_mut().unwrap().write_dr(v);
            }
            return false;
        }
        if chips.dsp3.is_some() {
            if let Some(UpdPort::Data) = self.upd_port((addr >> 16) as u8, addr as u16) {
                self.chips.dsp3.as_mut().unwrap().write_dr(v);
            }
            return false;
        }
        if let Some(gsu) = &mut chips.gsu {
            let a = addr as u16;
            if io {
                if io_of(&[(0x3000, 0x34FF)], addr) {
                    let mut mem = crate::chip::gsu::Mem { rom, ram, generation, log: chips.gsu_ahead.log() };
                    gsu.write_io(&mut mem, a, v);
                }
                return false;
            }
            let bank = (addr >> 16) as u8 & 0x7F;
            let in_ram = (0x70..0x72).contains(&bank) || (bank < 0x40 && a < 0x8000);
            if in_ram && gsu.snes_owns_ram() && !ram.is_empty() {
                let o = if bank < 0x40 { (a & 0x1FFF) as usize } else { ((bank as usize & 1) << 16) | a as usize };
                let i = o % ram.len();
                if ram[i] != v {
                    ram[i] = v;
                    *generation += 1;
                }
            }
        }
        false
    }

    /// `Gsu::go_ahead`, for one that runs.
    pub fn go_ahead(&mut self, now: u64) -> u64 {
        let Cart { rom, ram, generation, chips, .. } = self;
        chips.gsu.as_mut().map_or(u64::MAX, |gsu| gsu.go_ahead(rom, ram, generation, &mut chips.gsu_ahead, now))
    }

    /// `Gsu::go_further`.
    pub fn go_further(&mut self, until: u64) -> u64 {
        let Cart { rom, ram, generation, chips, .. } = self;
        chips.gsu.as_mut().map_or(u64::MAX, |gsu| gsu.go_further(rom, ram, generation, &mut chips.gsu_ahead, until))
    }

    /// Whether the running Super FX has the memory at `addr` to itself.
    pub fn gsu_owns(&self, addr: u32) -> bool {
        let Some(gsu) = &self.chips.gsu else { return false };
        let (bank, a) = ((addr >> 16) as u8 & 0x7F, addr as u16);
        if bank < 0x40 && a < 0x6000 {
            return false;
        }
        let in_ram = (0x70..0x72).contains(&bank) || (bank < 0x40 && a < 0x8000);
        if in_ram { !gsu.snes_owns_ram() } else { !gsu.snes_owns_rom() }
    }

    /// `Sa1::dance`.
    pub fn dance(&mut self, dance: &mut crate::chip::sa1::Dance, now: u64, rounds: u64) -> bool {
        let Cart { rom, ram, generation, chips, .. } = self;
        let mut mem = crate::chip::sa1::Mem { rom, bwram: ram, generation };
        chips.sa1.as_mut().is_some_and(|sa1| sa1.dance(&mut mem, dance, now, rounds))
    }

    /// `Sa1::chase`.
    pub fn chase(&mut self, dance: &crate::chip::sa1::Dance, now: u64, rounds: u64, flags: u8) -> u64 {
        let Cart { rom, ram, generation, chips, .. } = self;
        let mut mem = crate::chip::sa1::Mem { rom, bwram: ram, generation };
        chips.sa1.as_mut().map_or(0, |sa1| sa1.chase(&mut mem, &dance.moves, dance.clocks, now, rounds, flags))
    }

    /// Runs the coprocessor up to master clock `clock`.
    pub fn run_chips(&mut self, clock: u64, lag: u64) {
        let Cart { rom, ram, generation, chips, .. } = self;
        chips.clock = clock;
        if let Some(sa1) = &mut chips.sa1 {
            let mut mem = crate::chip::sa1::Mem { rom, bwram: ram, generation };
            sa1.run(&mut mem, clock.saturating_sub(lag));
        }
        if let Some(gsu) = &mut chips.gsu {
            gsu.settle(ram, &mut chips.gsu_ahead, clock);
            let mut mem = crate::chip::gsu::Mem { rom, ram, generation, log: chips.gsu_ahead.log() };
            gsu.run(&mut mem, clock);
        }
        if let Some(upd) = &mut chips.upd {
            upd.run(clock);
        }
        if let Some(dsp1) = &mut chips.dsp1 {
            dsp1.run(clock);
        }
        if let Some(dsp2) = &mut chips.dsp2 {
            dsp2.run(clock);
        }
        if let Some(dsp3) = &mut chips.dsp3 {
            dsp3.run(clock);
        }
        if let Some(cx4) = &mut chips.cx4 {
            cx4.run(rom, clock);
        }
        if let Some(st018) = &mut chips.st018 {
            st018.run(clock);
        }
    }

    // The battery.

    /// What the battery keeps, as a save file holds it.
    pub fn battery(&self) -> Vec<u8> {
        if self.header.chip == Kind::St010 {
            return match &self.chips.upd {
                Some(upd) => upd.ram.iter().flat_map(|w| w.to_le_bytes()).collect(),
                None => vec![0; 0x1000],
            };
        }
        let mut save = self.ram.clone();
        // What a clock chip keeps follows the RAM.
        save.extend(self.chips.clock_save());
        save
    }

    /// Takes the RAM the battery keeps from the same cartridge before a power cycle. Its clock goes on by
    /// itself (`Chips::fresh`).
    pub fn keep_ram(&mut self, old: &Self) {
        if self.header.battery_len() == 0 {
            return;
        }
        if self.header.chip == Kind::St010 {
            if let (Some(upd), Some(old)) = (&mut self.chips.upd, &old.chips.upd) {
                upd.ram.clone_from(&old.ram);
            }
        } else {
            self.ram.clone_from(&old.ram);
        }
    }

    /// Takes back a save that the header says fits.
    pub fn load_battery(&mut self, save: &[u8]) {
        if self.header.chip == Kind::St010 {
            if let Some(upd) = &mut self.chips.upd {
                for (w, b) in upd.ram.iter_mut().zip(save.chunks(2)) {
                    *w = u16::from_le_bytes([b[0], b[1]]);
                }
                upd.generation += 1;
            }
        } else {
            let (ram, rtc) = save.split_at(self.ram.len());
            self.ram.copy_from_slice(ram);
            self.chips.load_clock_save(rtc);
        }
        self.generation += 1;
    }

    // The S-DD1's decompression, which DMA reads through.

    /// A DMA on channel `n` from `addr` begins: whether the S-DD1 decompresses it.
    pub fn dma_begin(&mut self, n: usize, addr: u32) -> bool {
        let target = self.target((addr >> 16) as u8, addr as u16);
        let Cart { rom, chips, .. } = self;
        let Some(sdd1) = &mut chips.sdd1 else { return false };
        if !sdd1.decompresses(n) {
            return false;
        }
        let Target::Rom(o) = target else { return false };
        sdd1.begin(rom, o);
        true
    }

    pub fn dma_next(&mut self) -> u8 {
        let Cart { rom, chips, .. } = self;
        chips.sdd1.as_mut().map_or(0, |sdd1| sdd1.next(rom))
    }

    pub fn dma_end(&mut self, n: usize) {
        if let Some(sdd1) = &mut self.chips.sdd1 {
            sdd1.end(n);
        }
    }

    /// Changes whenever what the battery keeps does.
    pub fn battery_generation(&self) -> u64 {
        // The Seta chips count for themselves.
        self.generation + self.chips.upd.as_ref().filter(|_| self.header.chip == Kind::St010).map_or(0, |u| u.generation)
    }

    /// Goes on counting from `total`.
    pub fn set_battery_generation(&mut self, total: u64) {
        self.generation = total;
        if let Some(upd) = &mut self.chips.upd {
            upd.generation = 0;
        }
    }

    /// Whether the coprocessor holds the console's IRQ line low.
    pub fn chip_irq(&self) -> bool {
        self.chips.sa1.as_ref().is_some_and(|sa1| sa1.snes_irq_line())
            || self.chips.gsu.as_ref().is_some_and(|gsu| gsu.irq_line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn powered(rom: Vec<u8>, dump: Option<&[u8]>) -> Cart {
        let header = Header::read(&rom);
        Cart::new(rom, header, dump)
    }

    #[test]
    fn obc1_ports_reach_the_sprite_table_in_ram() {
        let mut ram = vec![0u8; 0x2000];
        obc1_write(&mut ram, 0x7FF5, 1); // table at $1800
        obc1_write(&mut ram, 0x7FF6, 5); // sprite 5
        obc1_write(&mut ram, 0x7FF2, 0xAB);
        assert_eq!(ram[0x1800 + 5 * 4 + 2], 0xAB);
        assert_eq!(obc1_read(&ram, 0x7FF2), 0xAB);
        // Sprite 5's two high bits sit at bits 2-3 of byte $1800+$200+1.
        obc1_write(&mut ram, 0x7FF4, 0xFF);
        assert_eq!(ram[0x1A01], 0b1100);
        // Plain RAM elsewhere.
        obc1_write(&mut ram, 0x6010, 7);
        assert_eq!(obc1_read(&ram, 0x6010), 7);
    }

    #[test]
    fn the_cx4_answers_in_its_window_and_where_its_save_ram_would_be() {
        let mut rom = vec![0xEE; 0x18_0000];
        rom[0x7FC0..0x7FD5].copy_from_slice(b"ROCKMAN X2           ");
        rom[0x7FD5..0x7FDC].copy_from_slice(&[0x20, 0xF3, 0x0B, 0, 0, 0x33, 0]);
        rom[0x7FB0..0x7FC0].copy_from_slice(b"08ARXJ\0\0\0\0\0\0\0\0\0\x10");
        let mut cart = powered(rom, None);
        assert!(cart.chips.cx4.is_some());
        for (bank, addr) in [(0x00, 0x6000), (0xBF, 0x7FFF), (0x80, 0xFFEA), (0x70, 0), (0x77, 0x7FFF)] {
            assert!(matches!(cart.target(bank, addr), Target::Chip), "{bank:02X}:{addr:04X}");
        }
        for (bank, addr) in [(0x00, 0x8000), (0x01, 0xFFEA), (0x70, 0x8000)] {
            assert!(matches!(cart.target(bank, addr), Target::Rom(_)), "{bank:02X}:{addr:04X}");
        }
        assert!(matches!(cart.target(0x78, 0), Target::None));
        cart.chip_write(0x80_6000, 5);
        cart.chip_write(0x70_6001, 6);
        assert_eq!(cart.chip_read(0x00_6000, 0x70), Some(5));
        assert_eq!(cart.chip_read(0x00_6001, 0x70), Some(0));
        assert_eq!(cart.chip_read(0x70_6000, 0x70), Some(0));
        assert_eq!(cart.chip_read(0x77_7FFF, 0x70), Some(0));
        assert_eq!(cart.chip_read(0x00_FFEA, 0x70), Some(0xEE));
        cart.chip_write(0x00_7F6A, 0x12);
        cart.chip_write(0x00_7F44, 1);
        cart.chip_write(0x00_7F47, 0);
        assert_eq!(cart.chip_read(0x00_7F5E, 0x70), Some(0x40));
        assert_eq!(cart.chip_read(0x00_FFEA, 0x70), Some(0x12));
        cart.run_chips(0x800, 0);
        assert_eq!(cart.chip_read(0x00_7F5E, 0x70), Some(0));
        assert_eq!(cart.chip_read(0x00_FFEA, 0x70), Some(0xEE));
    }

    /// Tengai Makyou Zero's board: 1 MiB of program and 4 of data, each 64 KiB filled with its number.
    fn spc7110_with_a_clock() -> Cart {
        let mut rom: Vec<u8> = (0..0x50_0000u32).map(|o| (o >> 16) as u8).collect();
        rom[0xFFC0..0xFFD5].copy_from_slice(b"HU TENGAI MAKYO ZERO ");
        rom[0xFFD5..0xFFDC].copy_from_slice(&[0x3A, 0xF9, 0x0D, 3, 0, 0x33, 0]);
        rom[0xFFB0..0xFFC0].copy_from_slice(b"18AZRJ\0\0\0\0\0\0\0\0\0\0");
        powered(rom, None)
    }

    #[test]
    fn the_spc7110_maps_program_data_and_decompressed_bytes() {
        let mut cart = spc7110_with_a_clock();
        assert_eq!(cart.header.chip, Kind::Spc7110 { rtc: true });
        let at = |cart: &Cart, bank, addr| match cart.target(bank, addr) {
            Target::Rom(o) => o,
            _ => panic!("{bank:02X}:{addr:04X} isn't ROM"),
        };
        for (bank, addr, o) in [
            (0x00, 0x8000, 0x8000),
            (0x8F, 0xFFFF, 0xF_FFFF),
            (0xC0, 0, 0),
            (0x4F, 0x1234, 0xF_1234),
            (0xD0, 0, 0x10_0000),
            (0xEF, 0xFFFF, 0x2F_FFFF),
            (0xF0, 0, 0x30_0000),
            (0x60, 0, 0x20_0000),
        ] {
            assert_eq!(at(&cart, bank, addr), o, "{bank:02X}:{addr:04X}");
        }
        assert!(cart.chip_write(0x00_4831, 3), "the map changes");
        assert_eq!(at(&cart, 0xD1, 0x10), 0x41_0010);
        for (bank, addr) in [(0x50, 0), (0x50, 0xFFFF), (0x00, 0x6000), (0xBF, 0x7FFF)] {
            assert!(matches!(cart.target(bank, addr), Target::Chip), "{bank:02X}:{addr:04X}");
        }
        // $4800 and bank $50 take bytes off the same stream, whatever the address.
        let start = |cart: &mut Cart| (1..=6).for_each(|r| _ = cart.chip_write(0x00_4800 + r, 0));
        start(&mut cart);
        let port: Vec<_> = (0..64).map(|_| cart.chip_read(0x00_4800, 0x70)).collect();
        start(&mut cart);
        let mixed: Vec<_> =
            (0..64).map(|i| cart.chip_read(if i % 3 == 0 { 0x80_4800 } else { 0x50_0000 | i }, 0x70)).collect();
        assert_eq!(port, mixed);
        assert!(port.iter().any(|v| *v != port[0]));
        // Nothing answers past the ports.
        assert_eq!(cart.chip_read(0x00_4850, 0x70), None);
    }

    #[test]
    fn the_spc7110_guards_the_ram_and_the_battery_keeps_it_and_the_clock() {
        let mut cart = spc7110_with_a_clock();
        cart.chip_write(0x00_6000, 1);
        assert_eq!(cart.chip_read(0x00_6000, 0x60), Some(0x60), "off at power on");
        cart.chip_write(0x00_4830, 0x80);
        cart.chip_write(0x00_6000, 1);
        cart.chip_write(0x50_6001, 2);
        assert_eq!((cart.chip_read(0x80_6000, 0x60), cart.chip_read(0x00_6001, 0x60)), (Some(1), Some(0xFF)));
        // The clock's year set to 95.
        let set = |cart: &mut Cart, values: &[u8]| {
            cart.chip_write(0x00_4840, 1);
            values.iter().for_each(|&v| _ = cart.chip_write(0x00_4841, v));
        };
        let generation = cart.generation;
        set(&mut cart, &[3, 0xA, 5, 9]);
        cart.chip_write(0x00_4840, 0);
        assert_ne!(cart.generation, generation, "there is something to save");
        let save = cart.battery();
        assert_eq!(save.len(), cart.header.battery_len());
        let year = |cart: &mut Cart| {
            set(cart, &[0xC, 0xA]);
            let year = [cart.chip_read(0x00_4841, 0), cart.chip_read(0x00_4841, 0)];
            cart.chip_write(0x00_4840, 0);
            year
        };
        let mut other = spc7110_with_a_clock();
        other.load_battery(&save);
        let generation = other.generation;
        assert_eq!(year(&mut other), [Some(5), Some(9)]);
        assert_eq!(other.generation, generation, "reading leaves nothing to save");
        assert_eq!(year(&mut cart.fresh()), [Some(5), Some(9)], "a power cycle");
        // A save of the RAM alone.
        other.load_battery(&save[..0x2000]);
        assert!(!other.header.save_fits(0x2008));
    }

    #[test]
    fn the_s_rtcs_setting_follows_the_ram_in_a_save() {
        let mut rom = vec![0; 0x8_0000];
        rom[0xFFC0..0xFFD5].copy_from_slice(b"DAIKAIJYUMONOGATARI2 ");
        rom[0xFFD5..0xFFDC].copy_from_slice(&[0x35, 0x55, 0x0C, 3, 0, 0x33, 0]);
        let mut cart = powered(rom, None);
        cart.chips.srtc.as_mut().unwrap().offset = -12345;
        let save = cart.battery();
        assert_eq!((save.len(), &save[0x2000..]), (cart.header.battery_len(), &(-12345i64).to_le_bytes()[..]));
        cart.chips.srtc.as_mut().unwrap().offset = 0;
        cart.load_battery(&save);
        assert_eq!(cart.chips.srtc.as_ref().unwrap().offset, -12345);
    }

    #[test]
    fn a_rom_that_is_not_a_power_of_two_repeats_its_last_part() {
        // 3 MiB: the first 2 MiB, then the last 1 MiB twice.
        let len = 0x30_0000;
        assert_eq!(rom_offset(len, 0x10_0000), 0x10_0000);
        assert_eq!(rom_offset(len, 0x20_0000), 0x20_0000);
        assert_eq!(rom_offset(len, 0x30_0000), 0x20_0000);
        assert_eq!(rom_offset(len, 0x40_0000), 0);
        // 1.5 MiB: 1 MiB, then 512 KiB twice.
        let len = 0x18_0000;
        assert_eq!(rom_offset(len, 0x1C_0000), 0x14_0000);
    }

    /// A Seta board with a chip program of our own: it adds 1 to each word it is sent, and keeps
    /// the last answer in its RAM.
    #[test]
    fn a_seta_board_has_its_chip_and_ram_at_60_to_6f() {
        let mut rom = vec![0; 0x8_0000];
        rom[0x7FD5..0x7FDC].copy_from_slice(&[0x30, 0xF6, 0x09, 0, 0, 0x33, 0]);
        rom[0x7FBF] = 0x01;
        let header = Header::read(&rom);
        assert_eq!((header.upd_model(), header.battery_len()), (Some(Model::St011), 0x1000));
        let program = [
            0xC0_0000 | 0x7F0 << 6 | 4, // LD $7F0 -> DP
            8 << 4,                     // DR read, asking for a word
            0x97_C000 | 2 << 2,         // JRQM $
            9 << 4 | 1,                 // DR -> A
            0x09_0000,                  // INC A
            1 << 4 | 15,                // A -> RAM
            1 << 4 | 6,                 // A -> DR, to be fetched
            0x97_C000 | 7 << 2,         // JRQM $
            0xA0_0000 | 1 << 2,         // LJMP 1
        ];
        let mut dump: Vec<u8> = program.iter().flat_map(|op: &u32| op.to_le_bytes()[..3].to_vec()).collect();
        dump.resize(Model::St011.dump_len(), 0);
        let mut cart = powered(rom, Some(&dump));
        for (bank, addr) in [(0x60, 0), (0x67, 1), (0x68, 0), (0x6F, 0xFFF), (0xE8, 0)] {
            assert!(matches!(cart.target(bank, addr), Target::Chip), "{bank:02X}:{addr:04X}");
        }
        let mut clock = 0;
        let mut later = |cart: &mut Cart| {
            clock += 100;
            cart.run_chips(clock, 0);
        };
        assert_eq!(cart.chip_read(0x60_0001, 0), Some(0x00)); // nothing asked for yet
        for word in [0x12FFu16, 0x0041] {
            later(&mut cart);
            assert_eq!(cart.chip_read(0x60_0001, 0).unwrap() & 0x80, 0x80);
            cart.chip_write(0xE7_0000, word as u8);
            cart.chip_write(0x60_0FFE, (word >> 8) as u8);
            assert_eq!(cart.chip_read(0x60_0001, 0).unwrap() & 0x80, 0);
            later(&mut cart);
            assert_eq!(cart.chip_read(0x60_0001, 0).unwrap() & 0x80, 0x80);
            let answer = [0, 1].map(|_| cart.chip_read(0x60_0000, 0).unwrap());
            assert_eq!(u16::from_le_bytes(answer), word + 1);
            let kept = [0x68_0FE0, 0xEF_0FE1].map(|at| cart.chip_read(at, 0).unwrap());
            assert_eq!(kept, answer);
        }
        // The console may write there too, and all of it goes with the battery.
        cart.chip_write(0x68_0123, 0x5A);
        let saved = cart.battery();
        assert_eq!((saved.len(), saved[0x123], saved[0xFE0]), (0x1000, 0x5A, 0x42));
    }
}
