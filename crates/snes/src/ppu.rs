//! The two PPU chips (5C77 and 5C78): VRAM, CGRAM and OAM, the registers at $2100-$213F, and
//! the picture, drawn a line at a time and caught up to the dot when a register changes during
//! the line. After fullsnes's "SNES Picture Processing Unit (PPU)" chapters.

mod render;

pub use render::fine::{FineScene, MOST_FINE};

pub const WIDTH: usize = 512;
/// Rows of the frame: 239 lines with overscan, twice that interlaced.
pub const HEIGHT: usize = 478;

/// The dot whose pixel is the line's first on screen.
pub const FIRST_DOT: u32 = 22;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Window {
    pub left: [u8; 2],
    pub right: [u8; 2],
}

#[derive(Clone)]
pub struct Ppu {
    pub vram: Vec<u16>,
    pub cgram: [u16; 256],
    pub oam: [u8; 544],

    // $2100
    pub force_blank: bool,
    /// The sprites' tiles for the next line are fetched in H-blank: whether that has begun, and
    /// whether forced blank was on in it, which leaves the next line with no sprites.
    obj_fetching: bool,
    obj_blank: bool,
    pub brightness: u8,
    // $2101
    pub obsel: u8,
    // $2102/$2103
    oam_reload: u16,
    oam_addr: u16,
    pub oam_priority: bool,
    oam_latch: u8,
    // $2105-$2106
    pub bgmode: u8,
    pub mosaic: u8,
    pub mosaic_start: u16,
    // $2107-$210C
    pub bgsc: [u8; 4],
    pub bgnba: [u8; 2],
    // $210D-$2114
    pub hofs: [u16; 4],
    pub vofs: [u16; 4],
    scroll_latch: u8,
    hofs_latch: u8,
    // $2115-$2119
    vmain: u8,
    vram_addr: u16,
    vram_prefetch: u16,
    // $211A-$2120
    pub m7sel: u8,
    pub m7: [i16; 4],
    pub m7x: i16,
    pub m7y: i16,
    pub m7hofs: i16,
    pub m7vofs: i16,
    m7_latch: u8,
    // $2121-$2122
    cg_addr: u16,
    cg_latch: u8,
    // $2123-$212B
    pub wsel: [u8; 3],
    pub windows: Window,
    pub wbglog: u8,
    pub wobjlog: u8,
    // $212C-$2133
    pub tm: u8,
    pub ts: u8,
    pub tmw: u8,
    pub tsw: u8,
    pub cgwsel: u8,
    pub cgadsub: u8,
    pub fixed: [u8; 3],
    pub setini: u8,

    // Reads.
    mpy: i32,
    h_latch: u16,
    v_latch: u16,
    h_flip: bool,
    v_flip: bool,
    counters_latched: bool,
    ppu1_open_bus: u8,
    ppu2_open_bus: u8,
    pub time_over: bool,
    pub range_over: bool,
    pub field: bool,
    pub pal: bool,

    // Drawing.
    pub line: u16,
    /// The next dot of the line not yet drawn, as a pixel from 0 to 256.
    drawn: u16,
    pub frame: Vec<u32>,
    /// Whether each row of the frame holds 512 pixels; one that doesn't holds 256.
    pub wide: Vec<bool>,
    /// Whether some line of the frame being drawn is 512 pixels wide.
    pub hires_frame: bool,
    pub hires_shown: bool,
    pub interlace_shown: bool,
    pub overscan: bool,
    pub lines_shown: u16,
    render: render::Line,
    /// RGBA8 of each CGRAM entry at brightness `cg_level`, kept up to date on CGRAM writes;
    /// a level of 16 means not made yet.
    pub(crate) cg_rgba: [u32; 256],
    pub(crate) cg_level: u8,
    /// For a finer picture, while a host wants one.
    pub(crate) fine: Option<Box<render::fine::Fine>>,
}

crate::state::snapshot!(Ppu {
    vram: Vec<u16>,
    cgram: [u16; 256],
    oam: [u8; 544],
    force_blank: bool,
    obj_fetching: bool,
    obj_blank: bool,
    brightness: u8,
    obsel: u8,
    oam_reload: u16,
    oam_addr: u16,
    oam_priority: bool,
    oam_latch: u8,
    bgmode: u8,
    mosaic: u8,
    mosaic_start: u16,
    bgsc: [u8; 4],
    bgnba: [u8; 2],
    hofs: [u16; 4],
    vofs: [u16; 4],
    scroll_latch: u8,
    hofs_latch: u8,
    vmain: u8,
    vram_addr: u16,
    vram_prefetch: u16,
    m7sel: u8,
    m7: [i16; 4],
    m7x: i16,
    m7y: i16,
    m7hofs: i16,
    m7vofs: i16,
    m7_latch: u8,
    cg_addr: u16,
    cg_latch: u8,
    wsel: [u8; 3],
    windows: Window,
    wbglog: u8,
    wobjlog: u8,
    tm: u8,
    ts: u8,
    tmw: u8,
    tsw: u8,
    cgwsel: u8,
    cgadsub: u8,
    fixed: [u8; 3],
    setini: u8,
    mpy: i32,
    h_latch: u16,
    v_latch: u16,
    h_flip: bool,
    v_flip: bool,
    counters_latched: bool,
    ppu1_open_bus: u8,
    ppu2_open_bus: u8,
    time_over: bool,
    range_over: bool,
    field: bool,
    pal: bool,
    line: u16,
    drawn: u16,
    hires_frame: bool,
    overscan: bool,
} skip { frame, wide, hires_shown, interlace_shown, lines_shown, render, cg_rgba, cg_level, fine });

crate::state::snapshot!(Window { left: [u8; 2], right: [u8; 2] });

impl Ppu {
    pub fn new(pal: bool) -> Self {
        Self {
            vram: vec![0; 0x8000],
            cgram: [0; 256],
            oam: [0; 544],
            force_blank: true,
            obj_fetching: false,
            obj_blank: false,
            brightness: 0,
            obsel: 0,
            oam_reload: 0,
            oam_addr: 0,
            oam_priority: false,
            oam_latch: 0,
            bgmode: 0,
            mosaic: 0,
            mosaic_start: 1,
            bgsc: [0; 4],
            bgnba: [0; 2],
            hofs: [0; 4],
            vofs: [0; 4],
            scroll_latch: 0,
            hofs_latch: 0,
            vmain: 0x80,
            vram_addr: 0,
            vram_prefetch: 0,
            m7sel: 0,
            m7: [0; 4],
            m7x: 0,
            m7y: 0,
            m7hofs: 0,
            m7vofs: 0,
            m7_latch: 0,
            cg_addr: 0,
            cg_latch: 0,
            wsel: [0; 3],
            windows: Window::default(),
            wbglog: 0,
            wobjlog: 0,
            tm: 0,
            ts: 0,
            tmw: 0,
            tsw: 0,
            cgwsel: 0,
            cgadsub: 0,
            fixed: [0; 3],
            setini: 0,
            mpy: 0,
            h_latch: 0,
            v_latch: 0,
            h_flip: false,
            v_flip: false,
            counters_latched: false,
            ppu1_open_bus: 0,
            ppu2_open_bus: 0,
            time_over: false,
            range_over: false,
            field: false,
            pal,
            line: 0,
            drawn: 256,
            frame: vec![0xFF00_0000; WIDTH * HEIGHT],
            wide: vec![false; HEIGHT],
            hires_frame: false,
            hires_shown: false,
            interlace_shown: false,
            overscan: false,
            lines_shown: 224,
            render: render::Line::default(),
            cg_rgba: [0; 256],
            cg_level: 16,
            fine: None,
        }
    }

    /// Lines with a picture: 224, or 239 with overscan.
    pub fn visible_lines(&self) -> u16 {
        if self.overscan { 239 } else { 224 }
    }

    pub fn interlace(&self) -> bool {
        self.setini & 0x01 != 0
    }

    /// Whether the line is drawn 512 pixels wide.
    fn hires_line(&self) -> bool {
        matches!(self.bgmode & 7, 5 | 6) || self.setini & 0x08 != 0
    }

    /// Whether the PPU is reading VRAM, OAM and CGRAM for the picture now.
    pub fn rendering(&self) -> bool {
        !self.force_blank && self.line >= 1 && self.line <= self.visible_lines()
    }

    // Timing, as the system calls it.

    /// Whether a loaded state's PPU is at a place that there is.
    pub fn sane(&self) -> bool {
        self.vram.len() == 0x8000
            && self.oam_addr < 0x400
            && self.oam_reload < 0x200
            && self.brightness < 16
            && self.fixed.iter().all(|&part| part < 32)
            && (self.drawn == 256 || self.drawn < 256 && (1..=239).contains(&self.line))
    }

    /// Takes over what a state doesn't hold from the PPU before it was loaded: the picture, of which
    /// an interlaced frame draws only every other line, and what was kept for finer ones.
    pub(crate) fn go_on_from(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.frame, &mut old.frame);
        std::mem::swap(&mut self.wide, &mut old.wide);
        (self.hires_shown, self.interlace_shown, self.lines_shown) = (old.hires_shown, old.interlace_shown, old.lines_shown);
        self.fine = old.fine.take();
        if let Some(fine) = &mut self.fine {
            fine.forget();
        }
    }

    /// A line begins: `line` is V.
    pub fn start_line(&mut self, line: u16) {
        self.line = line;
        self.obj_fetching = false;
        if line == 0 {
            self.overscan = self.setini & 0x04 != 0;
            self.time_over = false;
            self.range_over = false;
            self.hires_frame = false;
            self.mosaic_start = 1;
        }
        if line == self.visible_lines() + 1 {
            self.render.picture_ends();
        }
        if line >= 1 && line <= self.visible_lines() {
            self.drawn = 0;
            if line == 1 {
                self.mosaic_start = 1;
                self.render.picture_begins();
            }
            if self.obj_blank {
                self.render.no_sprites();
            } else {
                self.evaluate_sprites();
            }
        } else {
            self.drawn = 256;
        }
    }

    /// Draws the line up to the pixel at `dot`.
    pub fn catch_up(&mut self, dot: u32) {
        if self.drawn >= 256 {
            return;
        }
        let to = dot.saturating_sub(FIRST_DOT).min(256) as u16;
        if to > self.drawn {
            self.draw(self.drawn, to);
            self.drawn = to;
        }
    }

    /// H-blank's sprite fetch for the next line begins.
    pub fn obj_fetch(&mut self) {
        self.obj_fetching = true;
        self.obj_blank = self.force_blank;
    }

    /// The line's picture is out: draws what is left of it.
    pub fn end_line(&mut self) {
        if self.drawn < 256 {
            self.draw(self.drawn, 256);
            self.drawn = 256;
        }
    }

    /// V-blank begins: the OAM address goes back to the one last written.
    pub fn vblank(&mut self) {
        if !self.force_blank {
            self.oam_addr = self.oam_reload << 1;
        }
    }

    /// The V counter wraps: the other field begins ($213F bit 7).
    pub fn next_field(&mut self) {
        self.field = !self.field;
    }

    /// The frame is done: what the screen shows now is its picture.
    pub fn end_frame(&mut self) {
        self.hires_shown = self.hires_frame;
        self.interlace_shown = self.interlace();
        self.lines_shown = self.visible_lines();
    }

    // The CPU's side.

    /// The counter latch's state that a loop polling the V counter goes round through:
    /// everything $213D reads or changes, and the latched V and flag. (The latched H is left
    /// out: such a loop latches it again each time round, see `System::skip_loop`.)
    pub fn latch_state(&self) -> u64 {
        self.v_latch as u64 | (self.v_flip as u64) << 16 | (self.h_flip as u64) << 17
            | (self.counters_latched as u64) << 18 | (self.ppu2_open_bus as u64) << 24
    }

    pub fn set_h_latch(&mut self, h: u16) {
        self.h_latch = h;
    }

    pub fn latch_counters(&mut self, h: u16, v: u16) {
        self.h_latch = h;
        self.v_latch = v;
        self.counters_latched = true;
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        match reg {
            0x00 => {
                let was = self.force_blank;
                self.force_blank = value & 0x80 != 0;
                self.obj_blank |= self.obj_fetching && self.force_blank;
                self.brightness = value & 0x0F;
                if was && !self.force_blank && self.line == self.visible_lines() + 1 {
                    self.oam_addr = self.oam_reload << 1;
                }
            }
            0x01 => {
                self.render.obj_dirty |= self.obsel != value;
                self.obsel = value;
            }
            0x02 => {
                self.oam_reload = (self.oam_reload & 0x100) | value as u16;
                self.oam_addr = self.oam_reload << 1;
            }
            0x03 => {
                self.oam_reload = (self.oam_reload & 0xFF) | ((value as u16 & 1) << 8);
                self.oam_priority = value & 0x80 != 0;
                self.oam_addr = self.oam_reload << 1;
            }
            0x04 => self.write_oam(value),
            0x05 => self.bgmode = value,
            0x06 => {
                self.mosaic = value;
                self.mosaic_start = self.line.max(1);
            }
            0x07..=0x0A => self.bgsc[reg as usize - 7] = value,
            0x0B => self.bgnba[0] = value,
            0x0C => self.bgnba[1] = value,
            0x0D..=0x14 => {
                let bg = (reg as usize - 0x0D) / 2;
                if reg & 1 == 1 {
                    // BGnHOFS: the new byte, the previous write's top five bits, and the last
                    // HOFS write's low three.
                    self.hofs[bg] = ((value as u16) << 8
                        | (self.scroll_latch as u16 & !7)
                        | (self.hofs_latch as u16 & 7))
                        & 0x3FF;
                    self.scroll_latch = value;
                    self.hofs_latch = value;
                    if bg == 0 {
                        self.m7hofs = m7_13bit(value, self.m7_latch);
                        self.m7_latch = value;
                    }
                } else {
                    self.vofs[bg] = ((value as u16) << 8 | self.scroll_latch as u16) & 0x3FF;
                    self.scroll_latch = value;
                    if bg == 0 {
                        self.m7vofs = m7_13bit(value, self.m7_latch);
                        self.m7_latch = value;
                    }
                }
            }
            0x15 => self.vmain = value,
            0x16 => {
                self.vram_addr = (self.vram_addr & 0xFF00) | value as u16;
                self.vram_prefetch = self.vram[self.vram_word() as usize];
            }
            0x17 => {
                self.vram_addr = (self.vram_addr & 0x00FF) | (value as u16) << 8;
                self.vram_prefetch = self.vram[self.vram_word() as usize];
            }
            0x18 | 0x19 => self.write_vram_data(reg == 0x19, value),
            0x1A => self.m7sel = value,
            0x1B..=0x1E => {
                let v = (value as u16) << 8 | self.m7_latch as u16;
                self.m7[reg as usize - 0x1B] = v as i16;
                self.m7_latch = value;
                self.mpy = self.m7[0] as i32 * (self.m7[1] >> 8) as i8 as i32;
            }
            0x1F => {
                self.m7x = m7_13bit(value, self.m7_latch);
                self.m7_latch = value;
            }
            0x20 => {
                self.m7y = m7_13bit(value, self.m7_latch);
                self.m7_latch = value;
            }
            0x21 => self.cg_addr = (value as u16) << 1,
            0x22 => {
                if self.cg_addr & 1 == 0 {
                    self.cg_latch = value;
                } else {
                    let at = (self.cg_addr >> 1) as usize & 0xFF;
                    let colour = ((value as u16 & 0x7F) << 8) | self.cg_latch as u16;
                    if self.cgram[at] != colour {
                        self.cgram[at] = colour;
                        self.cg_rgba[at] = render::shown(colour, self.cg_level);
                        self.render.colour_changed(at);
                    }
                }
                self.cg_addr = (self.cg_addr + 1) & 0x1FF;
            }
            0x23..=0x25 => self.wsel[reg as usize - 0x23] = value,
            0x26 => self.windows.left[0] = value,
            0x27 => self.windows.right[0] = value,
            0x28 => self.windows.left[1] = value,
            0x29 => self.windows.right[1] = value,
            0x2A => self.wbglog = value,
            0x2B => self.wobjlog = value,
            0x2C => self.tm = value,
            0x2D => self.ts = value,
            0x2E => self.tmw = value,
            0x2F => self.tsw = value,
            0x30 => self.cgwsel = value,
            0x31 => self.cgadsub = value,
            0x32 => {
                let v = value & 0x1F;
                if value & 0x20 != 0 {
                    self.fixed[0] = v;
                }
                if value & 0x40 != 0 {
                    self.fixed[1] = v;
                }
                if value & 0x80 != 0 {
                    self.fixed[2] = v;
                }
            }
            0x33 => {
                self.render.obj_dirty |= self.setini != value;
                self.setini = value;
            }
            _ => {}
        }
    }

    /// Reads $2134-$213F; `None` for the registers that leave the CPU's open bus as it is.
    pub fn read(&mut self, reg: u8) -> Option<u8> {
        let v = match reg {
            0x34 => {
                self.ppu1_open_bus = self.mpy as u8;
                self.ppu1_open_bus
            }
            0x35 => {
                self.ppu1_open_bus = (self.mpy >> 8) as u8;
                self.ppu1_open_bus
            }
            0x36 => {
                self.ppu1_open_bus = (self.mpy >> 16) as u8;
                self.ppu1_open_bus
            }
            0x38 => {
                self.ppu1_open_bus = self.read_oam();
                self.ppu1_open_bus
            }
            0x39 | 0x3A => {
                let high = reg == 0x3A;
                let v = self.vram_prefetch;
                self.ppu1_open_bus = if high { (v >> 8) as u8 } else { v as u8 };
                if high == (self.vmain & 0x80 != 0) {
                    self.vram_prefetch = self.vram[self.vram_word() as usize];
                    self.vram_addr = self.vram_addr.wrapping_add(self.vram_step());
                }
                self.ppu1_open_bus
            }
            0x3B => {
                let word = self.cgram[(self.cg_addr >> 1) as usize & 0xFF];
                self.ppu2_open_bus = if self.cg_addr & 1 == 0 {
                    word as u8
                } else {
                    (self.ppu2_open_bus & 0x80) | (word >> 8) as u8
                };
                self.cg_addr = (self.cg_addr + 1) & 0x1FF;
                self.ppu2_open_bus
            }
            0x3C => {
                self.ppu2_open_bus = if self.h_flip {
                    (self.ppu2_open_bus & 0xFE) | (self.h_latch >> 8) as u8 & 1
                } else {
                    self.h_latch as u8
                };
                self.h_flip = !self.h_flip;
                self.ppu2_open_bus
            }
            0x3D => {
                self.ppu2_open_bus = if self.v_flip {
                    (self.ppu2_open_bus & 0xFE) | (self.v_latch >> 8) as u8 & 1
                } else {
                    self.v_latch as u8
                };
                self.v_flip = !self.v_flip;
                self.ppu2_open_bus
            }
            0x3E => {
                self.ppu1_open_bus = (self.ppu1_open_bus & 0x10)
                    | (self.time_over as u8) << 7
                    | (self.range_over as u8) << 6
                    | 0x01;
                self.ppu1_open_bus
            }
            0x3F => {
                let v = (self.ppu2_open_bus & 0x20)
                    | (self.field as u8) << 7
                    | (self.counters_latched as u8) << 6
                    | (self.pal as u8) << 4
                    | 0x03;
                self.counters_latched = false;
                self.h_flip = false;
                self.v_flip = false;
                self.ppu2_open_bus = v;
                v
            }
            0x04..=0x06 | 0x08..=0x0A | 0x14..=0x16 | 0x18..=0x1A | 0x24..=0x26 | 0x28..=0x2A => {
                self.ppu1_open_bus
            }
            _ => return None,
        };
        Some(v)
    }

    /// A write to $2118 (or $2119, `high`): VRAM takes it only while the PPU isn't drawing.
    #[inline]
    pub fn write_vram_data(&mut self, high: bool, value: u8) {
        self.vram_data(high, value, !self.rendering());
    }

    /// The same, told whether VRAM takes writes now.
    #[inline(always)]
    pub fn vram_data(&mut self, high: bool, value: u8, writable: bool) {
        if writable {
            let at = self.vram_word() as usize;
            let word = &mut self.vram[at];
            let was = *word;
            *word = if high {
                (was & 0x00FF) | (value as u16) << 8
            } else {
                (was & 0xFF00) | value as u16
            };
            if *word != was {
                self.render.vram_changed(at as u16);
            }
        }
        if high == (self.vmain & 0x80 != 0) {
            self.vram_addr = self.vram_addr.wrapping_add(self.vram_step());
        }
    }

    /// Whether DMA bytes alternating low/high to the data ports can go through `vram_pairs`:
    /// VRAM takes writes, the address steps after the high byte and isn't remapped.
    pub fn vram_pairs_ok(&self) -> bool {
        self.vmain & 0x8C == 0x80 && !self.rendering()
    }

    /// The same as `vram_data` for each byte of `src` in turn, alternately to the low and high
    /// port starting with the high one if `high`, when `vram_pairs_ok`.
    pub fn vram_pairs(&mut self, mut src: &[u8], high: bool) {
        if high && let Some((&v, rest)) = src.split_first() {
            self.vram_data(true, v, true);
            src = rest;
        }
        let step = self.vram_step();
        let mut a = self.vram_addr;
        let vram: &mut [u16; 0x8000] = (&mut self.vram[..]).try_into().unwrap();
        let mut pairs = src.chunks_exact(2);
        for p in &mut pairs {
            let word = &mut vram[(a & 0x7FFF) as usize];
            let v = p[0] as u16 | (p[1] as u16) << 8;
            if *word != v {
                *word = v;
                self.render.vram_changed(a);
            }
            a = a.wrapping_add(step);
        }
        let last = pairs.remainder().first().copied();
        self.vram_addr = a;
        if let Some(v) = last {
            self.vram_data(false, v, true);
        }
    }

    pub fn vram_word(&self) -> u16 {
        let a = self.vram_addr;
        let a = match self.vmain & 0x0C {
            0x00 => a,
            0x04 => (a & 0xFF00) | ((a & 0x00E0) >> 5) | ((a & 0x001F) << 3),
            0x08 => (a & 0xFE00) | ((a & 0x01C0) >> 6) | ((a & 0x003F) << 3),
            _ => (a & 0xFC00) | ((a & 0x0380) >> 7) | ((a & 0x007F) << 3),
        };
        a & 0x7FFF
    }

    fn vram_step(&self) -> u16 {
        match self.vmain & 3 {
            0 => 1,
            1 => 32,
            _ => 128,
        }
    }

    fn write_oam(&mut self, value: u8) {
        let at = self.oam_addr as usize;
        if at >= 0x200 {
            let byte = &mut self.oam[0x200 + (at & 0x1F)];
            self.render.obj_dirty |= *byte != value;
            *byte = value;
        } else if at & 1 == 0 {
            self.oam_latch = value;
        } else {
            let word = [self.oam_latch, value];
            self.render.obj_dirty |= self.oam[at - 1..=at] != word;
            self.oam[at - 1..=at].copy_from_slice(&word);
        }
        self.oam_addr = (self.oam_addr + 1) & 0x3FF;
    }

    fn read_oam(&mut self) -> u8 {
        let at = self.oam_addr as usize;
        let v = if at >= 0x200 {
            self.oam[0x200 + (at & 0x1F)]
        } else {
            self.oam[at]
        };
        self.oam_addr = (self.oam_addr + 1) & 0x3FF;
        v
    }

    /// The first sprite the line's range check starts from.
    fn first_sprite(&self) -> usize {
        if self.oam_priority {
            ((self.oam_addr >> 2) & 0x7F) as usize
        } else {
            0
        }
    }
}

/// A mode 7 register's 13-bit signed value from the byte written now (high) and the latch.
fn m7_13bit(value: u8, latch: u8) -> i16 {
    let v = (value as u16) << 8 | latch as u16;
    ((v << 3) as i16) >> 3
}
