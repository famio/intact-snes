//! The eight DMA channels' registers ($4300-$437F), for general DMA and HDMA alike, after fullsnes's "SNES DMA
//! Transfers" chapters.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    /// DMAPn: direction, HDMA indirect, A-bus step, transfer mode.
    pub control: u8,
    /// BBADn: the B-bus register, $21xx.
    pub b_addr: u8,
    /// A1Tn and A1Bn.
    pub a_addr: u16,
    pub a_bank: u8,
    /// DASn: bytes left of a DMA, or HDMA's indirect address; DASBn its bank.
    pub count: u16,
    pub indirect_bank: u8,
    /// A2An: where HDMA is in its table.
    pub table: u16,
    /// NTRLn: HDMA's line counter.
    pub line_counter: u8,
    /// The byte at $43nB (and $43nF), which does nothing but keep what is written.
    pub unused: u8,
    /// HDMA: whether the channel has ended its table this frame.
    pub hdma_done: bool,
    /// HDMA: whether this line transfers.
    pub hdma_transfer: bool,
}

crate::state::snapshot!(Channel {
    control: u8,
    b_addr: u8,
    a_addr: u16,
    a_bank: u8,
    count: u16,
    indirect_bank: u8,
    table: u16,
    line_counter: u8,
    unused: u8,
    hdma_done: bool,
    hdma_transfer: bool,
});

impl Default for Channel {
    fn default() -> Self {
        Self {
            control: 0xFF,
            b_addr: 0xFF,
            a_addr: 0xFFFF,
            a_bank: 0xFF,
            count: 0xFFFF,
            indirect_bank: 0xFF,
            table: 0xFFFF,
            line_counter: 0xFF,
            unused: 0xFF,
            hdma_done: true,
            hdma_transfer: false,
        }
    }
}

/// The B-bus offsets a unit of each transfer mode writes or reads, and the unit's length.
pub fn pattern(mode: u8) -> &'static [u8] {
    match mode & 7 {
        0 => &[0],
        1 => &[0, 1],
        2 | 6 => &[0, 0],
        3 | 7 => &[0, 0, 1, 1],
        4 => &[0, 1, 2, 3],
        _ => &[0, 1, 0, 1],
    }
}

impl Channel {
    pub fn read(&self, reg: u8) -> u8 {
        match reg & 0xF {
            0x0 => self.control,
            0x1 => self.b_addr,
            0x2 => self.a_addr as u8,
            0x3 => (self.a_addr >> 8) as u8,
            0x4 => self.a_bank,
            0x5 => self.count as u8,
            0x6 => (self.count >> 8) as u8,
            0x7 => self.indirect_bank,
            0x8 => self.table as u8,
            0x9 => (self.table >> 8) as u8,
            0xA => self.line_counter,
            0xB | 0xF => self.unused,
            _ => unreachable!(),
        }
    }

    /// Whether `reg` is one of the channel's; $43nC-$43nE are open bus.
    pub fn has(reg: u8) -> bool {
        !matches!(reg & 0xF, 0xC..=0xE)
    }

    pub fn write(&mut self, reg: u8, v: u8) {
        match reg & 0xF {
            0x0 => self.control = v,
            0x1 => self.b_addr = v,
            0x2 => self.a_addr = (self.a_addr & 0xFF00) | v as u16,
            0x3 => self.a_addr = (self.a_addr & 0x00FF) | (v as u16) << 8,
            0x4 => self.a_bank = v,
            0x5 => self.count = (self.count & 0xFF00) | v as u16,
            0x6 => self.count = (self.count & 0x00FF) | (v as u16) << 8,
            0x7 => self.indirect_bank = v,
            0x8 => self.table = (self.table & 0xFF00) | v as u16,
            0x9 => self.table = (self.table & 0x00FF) | (v as u16) << 8,
            0xA => self.line_counter = v,
            0xB | 0xF => self.unused = v,
            _ => {}
        }
    }

    pub fn to_b(&self) -> bool {
        self.control & 0x80 == 0
    }

    pub fn indirect(&self) -> bool {
        self.control & 0x40 != 0
    }
}
