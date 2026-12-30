//! The S-DD1: banks of ROM switched in 1 MiB steps at $C0-$FF, and a decompressor that a DMA
//! from ROM reads through. After fullsnes's "SNES Cart S-DD1" chapters.

use super::sdd1_unpack::Unpacker;

#[derive(Default)]
pub struct Sdd1 {
    /// $4800: channels whose DMA from ROM decompresses; $4801: the same, for the next DMA only.
    pub enable: u8,
    pub once: u8,
    pub banks: [u8; 4],
    unknown: [u8; 2],
    /// The decompression under way, within a DMA (so never in a state).
    unpacker: Option<Box<Unpacker>>,
}

crate::state::snapshot!(Sdd1 { enable: u8, once: u8, banks: [u8; 4], unknown: [u8; 2] } skip { unpacker });

impl Sdd1 {
    pub fn new() -> Self {
        Self { banks: [0, 1, 2, 3], ..Self::default() }
    }

    /// The ROM offset at `bank:addr` for banks $C0-$FF.
    pub fn rom_offset(&self, bank: u8, addr: u16) -> u32 {
        let block = self.banks[((bank >> 4) & 3) as usize] as u32 & 7;
        block << 20 | ((bank & 0x0F) as u32) << 16 | addr as u32
    }

    pub fn read(&self, a: u16) -> Option<u8> {
        match a {
            0x4800 => Some(self.enable),
            0x4801 => Some(self.once),
            0x4802 | 0x4803 => Some(self.unknown[(a - 0x4802) as usize]),
            0x4804..=0x4807 => Some(self.banks[(a - 0x4804) as usize]),
            _ => None,
        }
    }

    /// A write to $4800-$4807; `true` when the ROM's mapping changed.
    pub fn write(&mut self, a: u16, v: u8) -> bool {
        match a {
            0x4800 => self.enable = v,
            0x4801 => self.once = v,
            0x4802 | 0x4803 => self.unknown[(a - 0x4802) as usize] = v,
            0x4804..=0x4807 => {
                return std::mem::replace(&mut self.banks[(a - 0x4804) as usize], v) != v;
            }
            _ => {}
        }
        false
    }

    /// Whether a DMA on channel `n` decompresses.
    pub fn decompresses(&self, n: usize) -> bool {
        self.enable & self.once & (1 << n) != 0
    }

    /// A DMA starts decompressing from ROM offset `src`.
    pub fn begin(&mut self, rom: &[u8], src: u32) {
        self.unpacker = Some(Box::new(Unpacker::new(rom, src)));
    }

    pub fn next(&mut self, rom: &[u8]) -> u8 {
        self.unpacker.as_mut().map_or(0, |unpacker| unpacker.next(rom))
    }

    /// The DMA on channel `n` ended: its one-time enable goes.
    pub fn end(&mut self, n: usize) {
        self.unpacker = None;
        self.once &= !(1 << n);
    }
}
