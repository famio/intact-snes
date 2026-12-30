//! Drawing a line: the backgrounds of the mode, the sprites found for the line, the windows, and
//! colour math between the main and sub screens.
//!
//! A layer's pixel is 16 bits: its CGRAM index in the low byte, `MATH`, a direct colour's palette
//! bits, and on top its rank in the mode (see `ranks`), so the front pixel of a screen is the
//! largest value of its layers. 0 is transparent.
//!
//! A line that comes out as the one before it in the same row of the frame is not drawn again:
//! `Row` keeps what it was made of.
//!
//! After fullsnes's "SNES PPU" chapters on the backgrounds, sprites, windows and colour math.

pub(crate) mod fine;
mod mode7;

use super::Ppu;
use mode7::from_centre;

/// Colour math takes the pixel, when it is the main screen's front one.
const MATH: u16 = 0x100;
/// Where a direct colour's three palette bits and the rank are.
const PALETTE: u32 = 9;
const RANK: u32 = 12;
/// Room beside a line's pixels for the slivers that hang over its edges.
const EDGE: usize = 8;

/// A plane's byte with bit 7 (the leftmost pixel's) moved to byte 0 of the result, bit 6 to
/// byte 1, and so on; flipped, bit 0 goes to byte 0.
const SPREAD: [u64; 256] = spread(false);
const SPREAD_FLIPPED: [u64; 256] = spread(true);

const fn spread(flipped: bool) -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut b = 0;
    while b < 256 {
        let mut i = 0;
        while i < 8 {
            let bit = if flipped { i } else { 7 - i };
            table[b] |= ((b as u64 >> bit) & 1) << (i * 8);
            i += 1;
        }
        b += 1;
    }
    table
}

/// Eight pixels of a sprite on the line.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sliver {
    /// Left to right, a byte each: 0 where transparent, else the colour in its palette.
    pixels: u64,
    left: i16,
    /// CGRAM index of its palette.
    palette: u8,
    prio: u8,
}

/// The most slivers a line has.
const SLIVERS: usize = 34;

/// The sprites on the line, found at its start, and room for its layers.
#[derive(Clone)]
pub struct Line {
    /// The sprites' slivers, the ones behind first.
    slivers: [Sliver; SLIVERS],
    count: usize,
    /// For the range check, the sprites on each line, a bit each: made again when OAM, OBSEL or SETINI
    /// change.
    pub(super) obj_dirty: bool,
    on: Vec<u128>,
    /// The sprites' pixels, ranked.
    obj: [u16; 256 + 2 * EDGE],
    /// Main and sub screen BG pixels of the range being drawn, for each BG.
    bg: [[u16; 512 + 2 * EDGE]; 4],
    /// What each row of the frame shows.
    rows: Vec<Row>,
    /// What changed since the last picture ended, what since the one under way (or the last) began,
    /// and what in the one before it.
    since: Changes,
    during: Changes,
    before: Changes,
    /// Counts the pictures begun, and changes of CGRAM.
    picture: u32,
    colours: u32,
    /// Each main screen pixel's colour once mixed with one colour, by its low 9 bits, and what it was
    /// made with.
    mixed: Box<[u32; 512]>,
    mixed_with: (u32, u64),
}

/// The parts of VRAM (512 words a bit) and the palettes (16 colours a bit, without entry 0).
#[derive(Clone, Copy, Default)]
struct Changes {
    vram: u64,
    cgram: u16,
}

impl Default for Line {
    fn default() -> Self {
        Self {
            slivers: [Sliver::default(); SLIVERS],
            count: 0,
            obj_dirty: true,
            on: vec![0; 256],
            obj: [0; 256 + 2 * EDGE],
            bg: [[0; 512 + 2 * EDGE]; 4],
            rows: vec![Row::default(); super::HEIGHT],
            since: Changes::default(),
            during: Changes::default(),
            before: Changes::default(),
            picture: 2,
            colours: 0,
            mixed: Box::new([0; 512]),
            mixed_with: (0, u64::MAX),
        }
    }
}

/// What a row of the frame was made of.
#[derive(Clone, Default)]
struct Row {
    /// The picture it was last drawn whole in, or found to be the same.
    picture: u32,
    regs: [u64; KEY],
    used: Changes,
    slivers: Vec<Sliver>,
}

/// How many words `Ppu::key` has.
const KEY: usize = 8;

impl Line {
    #[inline(always)]
    pub(super) fn vram_changed(&mut self, at: u16) {
        let bit = 1 << (at >> 9 & 63);
        self.since.vram |= bit;
        self.during.vram |= bit;
    }

    pub(super) fn colour_changed(&mut self, at: usize) {
        self.colours = self.colours.wrapping_add(1);
        // Entry 0 is the backdrop, which rows keep by itself.
        let bit = u16::from(at != 0) << (at >> 4);
        self.since.cgram |= bit;
        self.during.cgram |= bit;
    }

    /// The first line of a picture begins.
    pub(super) fn picture_begins(&mut self) {
        self.picture = self.picture.wrapping_add(1);
        self.during = Changes::default();
    }

    /// The line after its last begins.
    pub(super) fn picture_ends(&mut self) {
        self.before = self.during;
        self.since = Changes::default();
    }

    pub(super) fn no_sprites(&mut self) {
        self.count = 0;
    }

    /// Lays the sprites' pixels out, those in front last.
    fn paint_sprites(&mut self, ranks: [u16; 4], math: u16) {
        self.obj = [0; 256 + 2 * EDGE];
        for s in &self.slivers[..self.count] {
            // Colour math takes palettes 4 to 7 alone.
            let tag = ranks[s.prio as usize & 3] | if s.palette >= 192 { math } else { 0 } | s.palette as u16;
            let at = (s.left + EDGE as i16) as usize;
            let out: &mut [u16; 8] = (&mut self.obj[at..at + 8]).try_into().unwrap();
            for (o, c) in out.iter_mut().zip(s.pixels.to_le_bytes()) {
                *o = if c == 0 { *o } else { tag | c as u16 };
            }
        }
    }
}

/// Sprite sizes by OBSEL's top three bits: small and large, width and height.
const SIZES: [[(u16, u16); 2]; 8] = [
    [(8, 8), (16, 16)],
    [(8, 8), (32, 32)],
    [(8, 8), (64, 64)],
    [(16, 16), (32, 32)],
    [(16, 16), (64, 64)],
    [(32, 32), (64, 64)],
    [(16, 32), (32, 64)],
    [(16, 32), (32, 32)],
];

/// Bits per pixel of each BG in each mode, 0 where the mode has no such BG.
const BPP: [[u8; 4]; 8] = [
    [2, 2, 2, 2],
    [4, 4, 2, 0],
    [4, 4, 0, 0],
    [8, 4, 0, 0],
    [8, 2, 0, 0],
    [4, 2, 0, 0],
    [4, 0, 0, 0],
    [8, 0, 0, 0],
];

impl Ppu {
    /// Finds the sprites on the line and their pixels, as the PPU does in the line before: 32
    /// sprites at most, and 34 slivers of 8 pixels.
    pub(super) fn evaluate_sprites(&mut self) {
        self.render.count = 0;
        let row = self.line.wrapping_sub(1);
        let sizes = SIZES[(self.obsel >> 5) as usize];
        let interlace_obj = self.setini & 0x02 != 0;
        if self.render.obj_dirty {
            self.render.obj_dirty = false;
            self.render.on.fill(0);
            for n in 0..128 {
                let high = self.oam[0x200 + n / 4] >> ((n & 3) * 2);
                let (w, h) = sizes[(high >> 1 & 1) as usize];
                let x = self.oam[n * 4] as u16 | ((high as u16 & 1) << 8);
                // Off the left edge altogether, past x = -256's special case.
                if x > 256 && x + w <= 512 {
                    continue;
                }
                let y = self.oam[n * 4 + 1];
                for i in 0..if interlace_obj { h / 2 } else { h } {
                    self.render.on[y.wrapping_add(i as u8) as usize] |= 1 << n;
                }
            }
        }
        let on = self.render.on[row as usize & 0xFF];
        if on == 0 {
            return;
        }
        // The first 32 from `first` on.
        let first = self.first_sprite();
        let mut on = on.rotate_right(first as u32);
        let mut found = [0u8; 32];
        let mut count = 0;
        while on != 0 {
            if count == 32 {
                self.range_over = true;
                break;
            }
            found[count] = (first + on.trailing_zeros() as usize) as u8 & 0x7F;
            count += 1;
            on &= on - 1;
        }
        let base = ((self.obsel & 7) as u16) << 13;
        let gap = (((self.obsel >> 3) & 3) as u16 + 1) << 12;
        let mut slivers = 0;
        for &n in found[..count].iter().rev() {
            let n = n as usize;
            let high = self.oam[0x200 + n / 4] >> ((n & 3) * 2);
            let (w, h) = sizes[(high >> 1 & 1) as usize];
            let x = self.oam[n * 4] as u16 | ((high as u16 & 1) << 8);
            let y = self.oam[n * 4 + 1] as u16;
            let tile = self.oam[n * 4 + 2] as u16 | ((self.oam[n * 4 + 3] as u16 & 1) << 8);
            let attr = self.oam[n * 4 + 3];
            let palette = 128 + ((attr >> 1) & 7) * 16;
            let prio = (attr >> 4) & 3;
            let (hflip, vflip) = (attr & 0x40 != 0, attr & 0x80 != 0);
            let mut dy = row.wrapping_sub(y) & 0xFF;
            if interlace_obj {
                dy = dy * 2 + self.field as u16;
            }
            if vflip {
                dy = if w != h && h == 2 * w {
                    // Rectangular sizes flip within their own height.
                    h - 1 - dy
                } else {
                    h - 1 - dy
                };
            }
            let x = if x >= 256 { x as i32 - 512 } else { x as i32 };
            for t in 0..w / 8 {
                let tx = if hflip { w / 8 - 1 - t } else { t };
                let left = x + t as i32 * 8;
                if left <= -8 || left >= 256 {
                    continue;
                }
                slivers += 1;
                if slivers > 34 {
                    self.time_over = true;
                    break;
                }
                let col = ((tile & 0xF) + tx) & 0xF;
                let rowt = (((tile >> 4) & 0xF) + dy / 8) & 0xF;
                let name = (tile & 0x100) | rowt << 4 | col;
                let mut addr = base + (name & 0xFF) * 16 + (dy & 7);
                if name & 0x100 != 0 {
                    addr = addr.wrapping_add(gap);
                }
                let p01 = self.vram[(addr & 0x7FFF) as usize];
                let p23 = self.vram[(addr.wrapping_add(8) & 0x7FFF) as usize];
                // The sliver's 8 pixels, left to right, a byte each.
                let spread = if hflip { &SPREAD_FLIPPED } else { &SPREAD };
                let pixels = spread[(p01 & 0xFF) as usize]
                    | spread[(p01 >> 8) as usize] << 1
                    | spread[(p23 & 0xFF) as usize] << 2
                    | spread[(p23 >> 8) as usize] << 3;
                if pixels == 0 {
                    continue;
                }
                self.render.slivers[self.render.count] = Sliver { pixels, left: left as i16, palette, prio };
                self.render.count += 1;
            }
            if slivers > 34 {
                break;
            }
        }
    }

    /// The rank of a layer's pixel of priority `prio` in the mode: higher is in front; 0 never
    /// shows.
    fn ranks(&self) -> ([[u8; 2]; 4], [u8; 4]) {
        let mode = self.bgmode & 7;
        // Front to back, as (layer, priority): layer 4 is OBJ.
        let order: &[(usize, u8)] = match mode {
            0 => &[(4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (2, 1), (3, 1), (4, 0), (2, 0), (3, 0)],
            1 if self.bgmode & 0x08 != 0 => &[(2, 1), (4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (4, 0), (2, 0)],
            1 => &[(4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (2, 1), (4, 0), (2, 0)],
            2..=5 => &[(4, 3), (0, 1), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
            6 => &[(4, 3), (0, 1), (4, 2), (4, 1), (0, 0), (4, 0)],
            _ => &[(4, 3), (4, 2), (1, 1), (4, 1), (0, 0), (0, 1), (4, 0), (1, 0)],
        };
        let mut bg = [[0u8; 2]; 4];
        let mut obj = [0u8; 4];
        let len = order.len() as u8;
        for (i, &(layer, prio)) in order.iter().enumerate() {
            let rank = len - i as u8;
            if layer == 4 {
                obj[prio as usize] = rank;
            } else {
                bg[layer][prio as usize] = rank;
            }
        }
        (bg, obj)
    }

    fn mosaic_y(&self, bg: usize, y: u16) -> u16 {
        if self.mosaic & (1 << bg) == 0 {
            return y;
        }
        let size = (self.mosaic >> 4) as u16 + 1;
        let start = self.mosaic_start.saturating_sub(1);
        if y < start {
            return y;
        }
        start + (y - start) / size * size
    }

    /// The tilemap entry of a BG at its own (x, y) in pixels.
    fn tilemap_entry(&self, bg: usize, x: u16, y: u16, tw: u16, th: u16) -> u16 {
        let sc = self.bgsc[bg];
        let base = ((sc as u16) & 0xFC) << 8;
        // Tiles are 8 or 16 pixels: shifts, not divisions.
        let tx = (x >> (3 + (tw >> 4))) & 63;
        let ty = (y >> (3 + (th >> 4))) & 63;
        let mut addr = base + ((ty & 31) << 5) + (tx & 31);
        match sc & 3 {
            1 => addr = addr.wrapping_add((tx & 32) << 5),
            2 => addr = addr.wrapping_add((ty & 32) << 5),
            3 => addr = addr.wrapping_add(((tx & 32) << 5) + ((ty & 32) << 6)),
            _ => {}
        }
        self.vram[(addr & 0x7FFF) as usize]
    }

    /// The scroll values BG3's row gives the tile column of a BG1/BG2 pixel in modes 2, 4 and
    /// 6, where its enable bit is set.
    fn offset_per_tile(&self, bg: usize, sx: u16, hires: bool) -> (Option<u16>, Option<u16>) {
        let shift = if hires { 4 } else { 3 };
        let column = (sx + (self.hofs[bg] & 7)) >> shift;
        if column == 0 {
            return (None, None);
        }
        let enable = 0x2000 << bg;
        let (tw, th) = if self.bgmode & 0x40 != 0 { (16, 16) } else { (8, 8) };
        let x = ((column - 1) << 3) + (self.hofs[2] & !7);
        let y = self.vofs[2] & !7;
        let first = self.tilemap_entry(2, x & 0x3FF, y & 0x3FF, tw.max(8), th.max(8));
        if self.bgmode & 7 == 4 {
            if first & enable == 0 {
                return (None, None);
            }
            return if first & 0x8000 != 0 {
                (None, Some(first & 0x3FF))
            } else {
                (Some(first & 0x3FF), None)
            };
        }
        let second = self.tilemap_entry(2, x & 0x3FF, (y + 8) & 0x3FF, tw.max(8), th.max(8));
        let h = (first & enable != 0).then_some(first & 0x3FF);
        let v = (second & enable != 0).then_some(second & 0x3FF);
        (h, v)
    }

    /// Whether each of the six layers (BG1-4, OBJ, colour) is masked by the windows, a bit each,
    /// for the four ways a pixel can be inside or outside windows 1 (bit 0) and 2 (bit 1).
    fn window_masks(&self) -> [u8; 4] {
        let mut table = [0u8; 4];
        for (inside, t) in table.iter_mut().enumerate() {
            for layer in 0..6 {
                let (sel, log) = match layer {
                    0 => (self.wsel[0], self.wbglog),
                    1 => (self.wsel[0] >> 4, self.wbglog >> 2),
                    2 => (self.wsel[1], self.wbglog >> 4),
                    3 => (self.wsel[1] >> 4, self.wbglog >> 6),
                    4 => (self.wsel[2], self.wobjlog),
                    _ => (self.wsel[2] >> 4, self.wobjlog >> 2),
                };
                let sel = sel & 0xF;
                let w1_on = sel & 0x2 != 0;
                let w2_on = sel & 0x8 != 0;
                let w1 = (inside & 1 != 0) ^ (sel & 0x1 != 0);
                let w2 = (inside & 2 != 0) ^ (sel & 0x4 != 0);
                let on = match (w1_on, w2_on) {
                    (false, false) => false,
                    (true, false) => w1,
                    (false, true) => w2,
                    _ => match log & 3 {
                        0 => w1 || w2,
                        1 => w1 && w2,
                        2 => w1 != w2,
                        _ => w1 == w2,
                    },
                };
                *t |= (on as u8) << layer;
            }
        }
        table
    }

    /// Draws a BG's pixels for screen pixels `x0..x1` (half pixels in hires) into its line buffer,
    /// tagged by priority with `tags`; returns what of VRAM and CGRAM they are made of.
    fn draw_bg<const BPP: usize>(&mut self, bg: usize, x0: usize, x1: usize, hires: bool, tags: [u16; 2]) -> Changes {
        let mode = self.bgmode & 7;
        let mosaic = if self.mosaic & (1 << bg) != 0 { (self.mosaic >> 4) as usize + 1 } else { 1 };
        // Mosaic shows each block's first pixel all over it.
        let block = if hires && mosaic > 1 { mosaic * 2 } else { mosaic };
        let from = x0 - x0 % block;
        let used = match (matches!(mode, 2 | 4 | 6) && bg < 2, hires) {
            (true, true) => self.draw_offset_hires::<BPP>(bg, from, x1, tags),
            (true, false) => self.draw_tiles::<BPP, true>(bg, from, x1, false, tags),
            (false, _) => self.draw_tiles::<BPP, false>(bg, from, x1, hires, tags),
        };
        if block > 1 {
            blocks(&mut self.render.bg[bg][EDGE + from..EDGE + x1], block);
        }
        used
    }

    /// A BG's row on this line, before scrolling.
    fn bg_y(&self, bg: usize, hires: bool) -> u16 {
        let y = self.mosaic_y(bg, self.line);
        // Interlaced hires modes draw each field's own rows of the BG: 448 lines in all.
        if hires && self.interlace() { y * 2 + self.field as u16 } else { y }
    }

    /// `draw_bg` without mosaic, a tile's row at a time; with `OFFSETS`, each column has scroll
    /// values of its own.
    #[inline(never)]
    fn draw_tiles<const BPP: usize, const OFFSETS: bool>(&mut self, bg: usize, x0: usize, x1: usize, hires: bool, tags: [u16; 2]) -> Changes {
        let y = self.bg_y(bg, hires);
        let big = self.bgmode & (0x10 << bg) != 0;
        let tiles = Tiles::<BPP>::new(self, bg, big || hires, big, tags);
        // In hires a BG's own pixels are half as wide, and HOFS counts pixels of the normal width.
        let (scale, wrap) = if hires { (2, 0x7FF) } else { (1, 0x3FF) };
        let hofs = self.hofs[bg] * scale;
        let mut py = (y + self.vofs[bg]) & 0x3FF;
        // Each column's scroll values, past the first.
        let mut offsets = [(None, None); 34];
        if OFFSETS {
            let first = (x0 as u16 + hofs) as i32 & 7;
            for (n, o) in offsets.iter_mut().enumerate() {
                let left = x0 as i32 - first + n as i32 * 8;
                if left >= 0 && left < x1 as i32 {
                    *o = self.offset_per_tile(bg, left as u16, false);
                }
            }
        }
        let mut offsets = offsets.iter();
        let vram: &[u16; 0x8000] = self.vram[..].try_into().unwrap();
        let line = &mut self.render.bg[bg];
        let mut used = Changes::default();
        let fine = (x0 as u16 + hofs) as usize & 7;
        let mut px = (x0 as u16 + hofs) & wrap & !7;
        let mut at = EDGE + x0 - fine;
        while at < EDGE + x1 {
            if OFFSETS {
                let left = at as i32 - EDGE as i32;
                let &(h, v) = offsets.next().unwrap_or(&(None, None));
                let hofs = h.map_or(hofs, |h| (h & !7) | (hofs & 7));
                px = (left as u16).wrapping_add(hofs) & 0x3FF;
                py = (y + v.unwrap_or(self.vofs[bg])) & 0x3FF;
            }
            let out: &mut [u16; 8] = (&mut line[at..at + 8]).try_into().unwrap();
            tiles.sliver(vram, px, py, out, &mut used);
            at += 8;
            px = (px + 8) & wrap;
        }
        if OFFSETS {
            used.vram |= self.map_parts(2);
        }
        used
    }

    /// `draw_bg` in mode 6, the one hires mode with scroll values by the column.
    #[inline(never)]
    fn draw_offset_hires<const BPP: usize>(&mut self, bg: usize, x0: usize, x1: usize, tags: [u16; 2]) -> Changes {
        let y = self.bg_y(bg, true);
        let tiles = Tiles::<BPP>::new(self, bg, true, self.bgmode & (0x10 << bg) != 0, tags);
        let vram: &[u16; 0x8000] = self.vram[..].try_into().unwrap();
        let mut used = Changes::default();
        // The row of a tile last made, by the BG pixel column and row it starts at.
        let mut last = (u16::MAX, u16::MAX);
        let mut sliver = [0u16; 8];
        for sx in x0..x1 {
            let (h, v) = self.offset_per_tile(bg, sx as u16, true);
            let hofs = h.map_or(self.hofs[bg], |h| (h & !7) | (self.hofs[bg] & 7));
            let px = (sx as u16 + hofs * 2) & 0x7FF;
            let py = (y + v.unwrap_or(self.vofs[bg])) & 0x3FF;
            if last != (px >> 3, py) {
                last = (px >> 3, py);
                tiles.sliver(vram, px & !7, py, &mut sliver, &mut used);
            }
            self.render.bg[bg][EDGE + sx] = sliver[px as usize & 7];
        }
        used.vram |= self.map_parts(2);
        used
    }

    /// The parts of VRAM a BG's tilemap may be in: 4096 words from its base on.
    fn map_parts(&self, bg: usize) -> u64 {
        0xFFu64.rotate_left((self.bgsc[bg] as u32 & 0x7C) >> 1)
    }

    /// Draws mode 7's BG1, and BG2 where it is on (EXTBG), as `draw_bg` does.
    #[inline(never)]
    fn draw_mode7(&mut self, x0: usize, x1: usize, tags: [[u16; 2]; 4]) {
        let mosaic = |bg: u8| if self.mosaic & (1 << bg) != 0 { (self.mosaic >> 4) as usize + 1 } else { 1 };
        let blocks_of = [mosaic(0), mosaic(1)];
        let from = blocks_of.map(|m| x0 - x0 % m);
        let extbg = self.setini & 0x40 != 0;
        let first = if extbg { from[0].min(from[1]) } else { from[0] };
        let mut pixels = [0u8; 256];
        self.mode7_pixels(first, &mut pixels[first..x1]);
        let line = &mut self.render.bg[0][EDGE + from[0]..EDGE + x1];
        let tag = tags[0][0];
        for (o, &c) in line.iter_mut().zip(&pixels[from[0]..x1]) {
            *o = if c == 0 { 0 } else { tag | c as u16 };
        }
        blocks(line, blocks_of[0]);
        if extbg {
            let line = &mut self.render.bg[1][EDGE + from[1]..EDGE + x1];
            let [behind, front] = tags[1];
            for (o, &c) in line.iter_mut().zip(&pixels[from[1]..x1]) {
                let tag = if c & 0x80 != 0 { front } else { behind };
                *o = if c & 0x7F == 0 { 0 } else { tag | (c & 0x7F) as u16 };
            }
            blocks(line, blocks_of[1]);
        }
    }

    /// Mode 7's pixels from screen pixel `x0` on.
    fn mode7_pixels(&self, x0: usize, out: &mut [u8]) {
        let vram: &[u16; 0x8000] = self.vram[..].try_into().unwrap();
        let [a, b, c, d] = self.m7.map(|v| v as i32);
        let (cx, cy) = (self.m7x as i32, self.m7y as i32);
        let (hofs, vofs) = (self.m7hofs as i32, self.m7vofs as i32);
        let mut y = self.mosaic_y(0, self.line) as i32;
        if self.m7sel & 0x02 != 0 {
            y = 255 - y;
        }
        let ox = ((a * from_centre(hofs, cx)) & !63) + ((b * from_centre(vofs, cy)) & !63) + ((b * y) & !63) + (cx << 8);
        let oy = ((c * from_centre(hofs, cx)) & !63) + ((d * from_centre(vofs, cy)) & !63) + ((d * y) & !63) + (cy << 8);
        let (first, a, c) = if self.m7sel & 0x01 != 0 { (255 - x0 as i32, -a, -c) } else { (x0 as i32, a, c) };
        let (a0, c0) = (self.m7[0] as i32, self.m7[2] as i32);
        let (mut x, mut y) = (ox + a0 * first, oy + c0 * first);
        let pixel = |px: i32, py: i32| {
            let tile = vram[((py & 0x3F8) << 4 | (px & 0x3FF) >> 3) as usize] & 0xFF;
            (vram[(tile << 6 | (py as u16 & 7) << 3 | px as u16 & 7) as usize & 0x7FFF] >> 8) as u8
        };
        // The line is straight: with both its ends on the map, all of it is.
        let n = out.len() as i32 - 1;
        let outside = ((x | y | (x + a * n) | (y + c * n)) >> 8) as u32 >= 1024;
        match self.m7sel >> 6 {
            repeat @ 2.. if outside => {
                for o in out {
                    let (px, py) = (x >> 8, y >> 8);
                    *o = if (px | py) as u32 >= 1024 {
                        // Nothing, or tile 0 over and over.
                        if repeat == 2 { 0 } else { (vram[((py & 7) << 3 | (px & 7)) as usize] >> 8) as u8 }
                    } else {
                        pixel(px, py)
                    };
                    x += a;
                    y += c;
                }
            }
            _ => {
                for o in out {
                    *o = pixel(x >> 8, y >> 8);
                    x += a;
                    y += c;
                }
            }
        }
    }

    /// All the registers a line's picture depends on.
    fn key(&self) -> [u64; KEY] {
        if self.force_blank {
            return [1; KEY];
        }
        let mode = self.bgmode & 7;
        let both = self.tm | self.ts;
        let of = |b: [u8; 8]| u64::from_le_bytes(b);
        let mut key = [0; KEY];
        key[0] = of([2, self.brightness, self.bgmode, self.mosaic, self.bgnba[0], self.bgnba[1], self.setini, self.interlace() as u8 & self.field as u8]);
        key[1] = of([self.tm, self.ts, self.tmw, self.tsw, self.cgwsel, self.cgadsub, self.wbglog, self.wobjlog]);
        key[2] = of([self.wsel[0], self.wsel[1], self.wsel[2], self.fixed[0], self.fixed[1], self.fixed[2], self.cgram[0] as u8, (self.cgram[0] >> 8) as u8]);
        let [l1, l2] = self.windows.left;
        let [r1, r2] = self.windows.right;
        key[3] = of([l1, r1, l2, r2, 0, 0, 0, 0]) | (if self.mosaic & 0xF != 0 { self.mosaic_start as u64 } else { 0 }) << 32;
        if mode == 7 {
            let [a, b, c, d] = self.m7.map(|v| v as u16 as u64);
            key[4] = a | b << 16 | c << 32 | d << 48;
            key[5] = [self.m7x, self.m7y, self.m7hofs, self.m7vofs].iter().fold(0, |k, &v| k << 16 | v as u16 as u64);
            key[6] = self.m7sel as u64;
            return key;
        }
        for bg in 0..4 {
            // BG3's say how the columns of the others scroll.
            if BPP[mode as usize][bg] != 0 && both & (1 << bg) != 0 || bg == 2 && matches!(mode, 2 | 4 | 6) {
                key[4 + bg] = self.hofs[bg] as u64 | (self.vofs[bg] as u64) << 16 | (self.bgsc[bg] as u64) << 32 | 1 << 40;
            }
        }
        key
    }

    /// Draws pixels `x0..x1` of the current line into the frame. A row of the frame holds 256
    /// pixels, or 512 once some of the line is hires (`wide`).
    pub(super) fn draw(&mut self, x0: u16, x1: u16) {
        let screen_line = (self.line - 1) as usize;
        let row = screen_line * 2 + (self.interlace() && self.field) as usize;
        let hires = self.hires_line();
        if (x0, x1) != (0, 256) {
            self.render.rows[row].picture = 0;
            self.draw_span(row, x0 as usize, x1 as usize);
            return;
        }
        let key = self.key();
        let line = &mut self.render;
        let was = &mut line.rows[row];
        if was.picture == line.picture.wrapping_sub(1)
            && was.regs == key
            && was.used.vram & (line.since.vram | line.before.vram) == 0
            && was.used.cgram & (line.since.cgram | line.before.cgram) == 0
            && (self.force_blank || was.slivers == line.slivers[..line.count])
        {
            was.picture = line.picture;
            self.hires_frame |= hires && !self.force_blank;
            return;
        }
        let used = self.draw_span(row, 0, 256);
        let line = &mut self.render;
        let was = &mut line.rows[row];
        was.picture = line.picture;
        was.regs = key;
        was.used = used;
        was.slivers.clear();
        was.slivers.extend_from_slice(&line.slivers[..line.count]);
    }

    /// Draws pixels `x0..x1` of row `row`; returns what of VRAM and CGRAM they are made of.
    fn draw_span(&mut self, row: usize, x0: usize, x1: usize) -> Changes {
        let out = row * super::WIDTH;
        let mode = self.bgmode & 7;
        let hires = matches!(mode, 5 | 6);
        let split = hires || self.setini & 0x08 != 0;
        if x0 == 0 {
            self.wide[row] = false;
        }
        if split && !self.force_blank {
            self.hires_frame = true;
            if !self.wide[row] {
                // The line's pixels so far, each twice.
                let line = &mut self.frame[out..out + super::WIDTH];
                for x in (0..x0).rev() {
                    let c = line[x];
                    line[x * 2] = c;
                    line[x * 2 + 1] = c;
                }
                self.wide[row] = true;
            }
        }
        let wide = self.wide[row];
        let place = if wide { out + x0 * 2..out + x1 * 2 } else { out + x0..out + x1 };
        let mut used = Changes::default();
        if self.force_blank {
            self.frame[place].fill(BLACK);
            self.keep_no_plane();
            return used;
        }
        let math_on = self.cgadsub;
        let (bg_rank, obj_rank) = self.ranks();
        let tag = |rank: u8, math: bool| (rank as u16) << RANK | if math { MATH } else { 0 };
        let bg_tag: [[u16; 2]; 4] = std::array::from_fn(|bg| bg_rank[bg].map(|r| tag(r, math_on & (1 << bg) != 0)));
        // By whether the colour window has the pixel: whether the main screen is clipped to
        // black, and whether colour math is off.
        let pick = |sel: u8| match sel & 3 {
            0 => [false, false],
            1 => [true, false],
            2 => [false, true],
            _ => [true, true],
        };
        let clip_by = pick(self.cgwsel >> 6);
        // With no layer to take it there is no maths either.
        let no_math_by = if math_on & 0x3F == 0 { [true, true] } else { pick(self.cgwsel >> 4) };
        // The sub screen shows in hires, and through the maths.
        let need_sub = split || (self.cgwsel & 0x02 != 0 && no_math_by != [true, true]);
        // The layers either screen shows; the sub screen's only when it's needed.
        let both = if need_sub { self.tm | self.ts } else { self.tm };
        // Those the mode has too: the ones drawn.
        let mut layers = 0u8;
        if mode == 7 {
            layers = both & if self.setini & 0x40 != 0 { 3 } else { 1 };
            if layers != 0 {
                self.draw_mode7(x0, x1, bg_tag);
                // The first half of VRAM, and any colour.
                used = Changes { vram: 0xFFFF_FFFF, cgram: !0 };
            }
        } else {
            let scale = if hires { 2 } else { 1 };
            for bg in 0..4 {
                let bpp = BPP[mode as usize][bg];
                if bpp == 0 || both & (1 << bg) == 0 {
                    continue;
                }
                layers |= 1 << bg;
                let (from, to, tags) = (x0 * scale, x1 * scale, bg_tag[bg]);
                let of = match bpp {
                    2 => self.draw_bg::<2>(bg, from, to, hires, tags),
                    4 => self.draw_bg::<4>(bg, from, to, hires, tags),
                    _ => self.draw_bg::<8>(bg, from, to, hires, tags),
                };
                used.vram |= of.vram;
                used.cgram |= of.cgram;
            }
        }
        if both & 0x10 != 0 && self.render.count != 0 {
            layers |= 0x10;
            self.render.paint_sprites(obj_rank.map(|r| tag(r, false)), if math_on & 0x10 != 0 { MATH } else { 0 });
            for s in &self.render.slivers[..self.render.count] {
                used.cgram |= 1 << (s.palette >> 4);
            }
        }
        // The runs of pixels alike in which windows they are in, with what those windows mask, a
        // bit a layer (BG1-4, OBJ, colour).
        let mut runs = [(x0, x1, 0u8); 5];
        let mut count = 1;
        if self.wsel.iter().any(|&w| w & 0xAA != 0) {
            count = 0;
            let table = self.window_masks();
            let [l1, l2] = self.windows.left;
            let [r1, r2] = self.windows.right;
            let mut edges = [x0, x1, l1 as usize, r1 as usize + 1, l2 as usize, r2 as usize + 1];
            edges.sort_unstable();
            for run in edges.windows(2) {
                let (a, b) = (run[0].clamp(x0, x1), run[1].clamp(x0, x1));
                if a < b {
                    let x = a as u8;
                    let inside = (l1 <= x && x <= r1) as usize | ((l2 <= x && x <= r2) as usize) << 1;
                    runs[count] = (a, b, table[inside]);
                    count += 1;
                }
            }
        }
        let runs = &runs[..count];
        if self.fine.is_some() {
            self.keep_plane((x0, runs), layers, need_sub, &bg_tag, (clip_by, no_math_by));
        }
        // The front pixel of each screen at each x: the largest of its layers'; 0 for the backdrop.
        let mut front = [[0u16; 256]; 2];
        for (screen, (enabled, masked)) in [(self.tm, self.tmw), (self.ts, self.tsw)].into_iter().enumerate() {
            if screen == 1 && !need_sub {
                break;
            }
            for layer in 0..5 {
                let bit = 1u8 << layer;
                if enabled & layers & bit == 0 {
                    continue;
                }
                let line = if layer == 4 { &self.render.obj[EDGE..] } else { &self.render.bg[layer][EDGE..] };
                let mut merge = |a: usize, b: usize| {
                    let best = &mut front[screen][a..b];
                    if hires && layer != 4 {
                        // The main screen shows the odd half-pixels, the sub screen the even.
                        for (b, pair) in best.iter_mut().zip(line[a * 2..b * 2].chunks_exact(2)) {
                            *b = (*b).max(pair[1 - screen]);
                        }
                    } else {
                        for (b, &v) in best.iter_mut().zip(&line[a..b]) {
                            *b = (*b).max(v);
                        }
                    }
                };
                if masked & bit == 0 {
                    merge(x0, x1);
                } else {
                    for &(a, b, _) in runs.iter().filter(|(_, _, mask)| mask & bit == 0) {
                        merge(a, b);
                    }
                }
            }
        }
        let [main, sub] = &front;
        let level = LEVELS[self.brightness as usize];
        if self.cg_level != self.brightness {
            self.cg_level = self.brightness;
            for (p, &c) in self.cg_rgba.iter_mut().zip(&self.cgram) {
                *p = rgba(c, level);
            }
        }
        // BG1's ranks, where its pixels are colours themselves.
        let direct = if self.cgwsel & 1 != 0 && matches!(mode, 3 | 4 | 7) && layers & 1 != 0 { 1 << bg_rank[0][0] | 1 << bg_rank[0][1] } else { 0 };
        let mix = Mix {
            cgram: &self.cgram,
            colours: self.render.colours,
            pal: &self.cg_rgba,
            level,
            direct,
            fixed: (self.fixed[2] as u16) << 10 | (self.fixed[1] as u16) << 5 | self.fixed[0] as u16,
            subtract: math_on & 0x80 != 0,
            halve: math_on & 0x40 != 0,
            back_math: math_on & 0x20 != 0,
            use_sub: self.cgwsel & 0x02 != 0,
        };
        let mut paint = |to: &mut [u32]| {
            for &(a, b, mask) in runs {
                let inside = (mask >> 5 & 1) as usize;
                let mixed = (&mut *self.render.mixed, &mut self.render.mixed_with);
                mix.run(&main[a..b], &sub[a..b], clip_by[inside], !no_math_by[inside], mixed, &mut to[a - x0..b - x0]);
            }
        };
        let frame = &mut self.frame[place];
        if !wide {
            paint(frame);
            return used;
        }
        let mut line = [0u32; 256];
        let line = &mut line[..x1 - x0];
        paint(line);
        if !split {
            for (px, &c) in frame.chunks_exact_mut(2).zip(&*line) {
                px.fill(c);
            }
            return used;
        }
        // Each pixel after the sub screen's, which has no maths.
        for (px, &c) in frame.chunks_exact_mut(2).zip(&*line) {
            px[1] = c;
        }
        for &(a, b, mask) in runs {
            let clip = clip_by[(mask >> 5 & 1) as usize];
            for (px, &s) in frame[(a - x0) * 2..(b - x0) * 2].chunks_exact_mut(2).zip(&sub[a..b]) {
                px[0] = if clip && s != 0 { BLACK } else { mix.plain(s) };
            }
        }
        used
    }
}

/// Shows the first pixel of each `block` all over it.
fn blocks(line: &mut [u16], block: usize) {
    if block > 1 {
        for pixels in line.chunks_mut(block) {
            pixels.fill(pixels[0]);
        }
    }
}

/// How a BG's tiles are laid out and tagged.
struct Tiles<const BPP: usize> {
    /// The tilemap's first word, and what 32 columns and 32 rows on add to it.
    map: u16,
    right: u16,
    down: u16,
    wide: bool,
    tall: bool,
    chr: u16,
    pal_base: u16,
    direct: bool,
    tags: [u16; 2],
}

impl<const BPP: usize> Tiles<BPP> {
    fn new(ppu: &Ppu, bg: usize, wide: bool, tall: bool, tags: [u16; 2]) -> Self {
        let sc = ppu.bgsc[bg];
        Self {
            map: (sc as u16 & 0xFC) << 8,
            right: if sc & 1 != 0 { 0x400 } else { 0 },
            down: match sc & 3 {
                2 => 0x400,
                3 => 0x800,
                _ => 0,
            },
            wide,
            tall,
            chr: (ppu.bgnba[bg / 2] as u16 >> ((bg & 1) * 4) & 0xF) << 12,
            pal_base: if ppu.bgmode & 7 == 0 { bg as u16 * 32 } else { 0 },
            direct: ppu.cgwsel & 1 != 0 && BPP == 8,
            tags,
        }
    }

    /// The 8 BG pixels from column `px` (a multiple of 8) of row `py`.
    #[inline(always)]
    fn sliver(&self, vram: &[u16; 0x8000], px: u16, py: u16, out: &mut [u16; 8], used: &mut Changes) {
        // Tiles are 8 or 16 pixels each way.
        let tx = px >> (3 + self.wide as u16);
        let ty = py >> (3 + self.tall as u16);
        let mut at = self.map.wrapping_add((ty & 31) << 5 | tx & 31);
        if tx & 32 != 0 {
            at = at.wrapping_add(self.right);
        }
        if ty & 32 != 0 {
            at = at.wrapping_add(self.down);
        }
        let at = at & 0x7FFF;
        let entry = vram[at as usize];
        let (hflip, vflip) = (entry & 0x4000 != 0, entry & 0x8000 != 0);
        let mut tile = entry & 0x3FF;
        if self.wide {
            tile += (px >> 3 & 1) ^ hflip as u16;
        }
        if self.tall {
            tile += ((py >> 3 & 1) ^ vflip as u16) * 16;
        }
        let line = if vflip { !py & 7 } else { py & 7 };
        let row = self.chr.wrapping_add((tile & 0x3FF) * BPP as u16 * 4) + line;
        used.vram |= 1 << (at >> 9) | 1 << (row >> 9 & 63);
        // Each plane's byte spread one bit to a pixel's byte, then shifted into its bit of the
        // pixel's colour: 8 pixels at once.
        let spread = if hflip { &SPREAD_FLIPPED } else { &SPREAD };
        let mut pixels = 0u64;
        for plane in 0..BPP as u16 / 2 {
            let w = vram[(row.wrapping_add(plane * 8) & 0x7FFF) as usize];
            pixels |= spread[(w & 0xFF) as usize] << (plane * 2);
            pixels |= spread[(w >> 8) as usize] << (plane * 2 + 1);
        }
        let pal = entry >> 10 & 7;
        let colours = match BPP {
            2 => self.pal_base + pal * 4,
            4 => pal * 16,
            _ if self.direct => pal << PALETTE,
            _ => 0,
        };
        used.cgram |= if BPP == 8 { !0 } else { 1 << (colours >> 4) };
        let base = self.tags[(entry >> 13 & 1) as usize] | colours;
        for (o, c) in out.iter_mut().zip(pixels.to_le_bytes()) {
            *o = if c == 0 { 0 } else { base | c as u16 };
        }
    }
}

const BLACK: u32 = 0xFF00_0000;

/// By brightness, what a channel's 5 bits are multiplied by to have its 8 bits in the product's high
/// byte: (b + 1) / 16 of it at brightness b, rounded down, but black at 0.
const LEVELS: [u16; 16] = [0, 260, 395, 527, 658, 790, 921, 1053, 1185, 1316, 1449, 1580, 1711, 1843, 1974, 2106];

/// A 15-bit colour as RGBA8 at one of `LEVELS`.
#[inline(always)]
pub(super) fn rgba(c: u16, level: u16) -> u32 {
    let ch = |shift: u16| (c >> shift & 31).wrapping_mul(level) >> 8;
    (ch(0) | ch(5) << 8) as u32 | ((ch(10) | 0xFF00) as u32) << 16
}

/// `rgba` for the colours of a register or CGRAM, at a brightness.
pub(super) fn shown(c: u16, brightness: u8) -> u32 {
    rgba(c, LEVELS[brightness as usize & 15])
}

/// What a run's pixels become colours with.
struct Mix<'a> {
    cgram: &'a [u16; 256],
    /// CGRAM's count of changes (`Line::colours`).
    colours: u32,
    /// CGRAM's entries as RGBA8 (`Ppu::cg_rgba`).
    pal: &'a [u32; 256],
    level: u16,
    /// The ranks, a bit each, whose pixels are direct colours.
    direct: u16,
    fixed: u16,
    subtract: bool,
    halve: bool,
    back_math: bool,
    use_sub: bool,
}

impl Mix<'_> {
    fn is_direct(&self, v: u16) -> bool {
        self.direct >> (v >> RANK) & 1 != 0
    }

    /// A pixel's own colour, 15 bits.
    fn colour(&self, v: u16) -> u16 {
        if self.is_direct(v) { direct_colour((v & 0xFF) as u32, (v >> PALETTE & 7) as u32) as u16 } else { self.cgram[(v & 0xFF) as usize] }
    }

    fn plain(&self, v: u16) -> u32 {
        if self.is_direct(v) { rgba(self.colour(v), self.level) } else { self.pal[(v & 0xFF) as usize] }
    }

    /// The colours of a run of pixels that are alike in the colour window: `clip`, the main screen is
    /// black; `maths`, colour math is on for the layers that take it.
    #[inline(always)]
    fn run(&self, main: &[u16], sub: &[u16], clip: bool, maths: bool, mixed: (&mut [u32; 512], &mut (u32, u64)), out: &mut [u32]) {
        if !maths {
            if clip {
                out.fill(BLACK);
            } else if self.direct == 0 {
                for (o, &v) in out.iter_mut().zip(main) {
                    *o = self.pal[(v & 0xFF) as usize];
                }
            } else {
                for (o, &v) in out.iter_mut().zip(main) {
                    *o = self.plain(v);
                }
            }
            return;
        }
        let halve = self.halve && !clip;
        if self.direct != 0 {
            for ((o, &v), &s) in out.iter_mut().zip(main).zip(sub) {
                let own = if clip { 0 } else { self.colour(v) };
                let (other, halve) = match (self.use_sub, s) {
                    (false, _) => (self.fixed, halve),
                    (true, 0) => (self.fixed, false),
                    _ => (self.colour(s), halve),
                };
                let takes = if v == 0 { self.back_math } else { v & MATH != 0 };
                *o = rgba(if takes { math(own, other, self.subtract, halve) } else { own }, self.level);
            }
            return;
        }
        if !self.use_sub || sub.iter().fold(0, |any, &s| any | s) == 0 {
            // One colour for all of them: each entry of CGRAM has its result.
            let halve = halve && !self.use_sub;
            let (table, with) = mixed;
            let now = (
                self.colours,
                self.fixed as u64 | (self.level as u64) << 16 | (self.subtract as u64) << 32 | (halve as u64) << 33 | (clip as u64) << 34 | (self.back_math as u64) << 35,
            );
            if *with != now {
                *with = now;
                let own = |c: u16| if clip { 0 } else { c };
                let (plain, maths) = table.split_at_mut(256);
                for ((p, m), &c) in plain.iter_mut().zip(maths).zip(self.cgram) {
                    *p = rgba(own(c), self.level);
                    *m = rgba(math(own(c), self.fixed, self.subtract, halve), self.level);
                }
                if self.back_math {
                    table[0] = table[256];
                }
            }
            for (o, &v) in out.iter_mut().zip(main) {
                *o = table[(v & 0x1FF) as usize];
            }
            return;
        }
        // The colours first, then the sums, which go eight at a time.
        let n = main.len();
        let (mut own, mut other) = ([0u16; 256], [0u16; 256]);
        let (own, other) = (&mut own[..n], &mut other[..n]);
        for ((o, t), (&v, &s)) in own.iter_mut().zip(other.iter_mut()).zip(main.iter().zip(sub)) {
            *o = self.cgram[(v & 0xFF) as usize];
            *t = if s == 0 { self.fixed } else { self.cgram[(s & 0xFF) as usize] };
        }
        if clip {
            own.fill(0);
        }
        // What `v & MATH` or a backdrop has to be for the maths to take the pixel.
        let back = if self.back_math { MATH } else { 0 };
        let pixels = main.iter().zip(sub).zip(own.iter().zip(&*other));
        if self.subtract {
            for (o, ((&v, &s), (&a, &b))) in out.iter_mut().zip(pixels) {
                *o = sum::<true>(v, s, a, b, back, halve, self.level);
            }
        } else {
            for (o, ((&v, &s), (&a, &b))) in out.iter_mut().zip(pixels) {
                *o = sum::<false>(v, s, a, b, back, halve, self.level);
            }
        }
    }
}

/// The main screen's pixel `v`, of colour `a`, with the sub screen's `s`, of colour `b`.
#[inline(always)]
fn sum<const SUBTRACT: bool>(v: u16, s: u16, a: u16, b: u16, back: u16, halve: bool, level: u16) -> u32 {
    let takes = (v | if v == 0 { back } else { 0 }) & MATH != 0;
    let half = halve & (s != 0);
    let mixed = math(a, b, SUBTRACT, half);
    rgba(if takes { mixed } else { a }, level)
}

fn direct_colour(c: u32, pal: u32) -> u32 {
    let r = (c & 7) << 2 | (pal & 1) << 1;
    let g = (c >> 3 & 7) << 2 | (pal & 2);
    let b = (c >> 6 & 3) << 3 | (pal & 4);
    b << 10 | g << 5 | r
}

/// Colour math on two 15-bit colours.
#[inline(always)]
fn math(a: u16, b: u16, subtract: bool, half: bool) -> u16 {
    let ch = |shift: u16| {
        let (x, y) = (a >> shift & 31, b >> shift & 31);
        let v = if subtract { x.saturating_sub(y) } else { x + y };
        (if half { v >> 1 } else { v }).min(31)
    };
    ch(0) | ch(5) << 5 | ch(10) << 10
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture whose unchanged lines are left alone is the one drawn anew: a few random
    /// writes between and amid the pictures, in every mode.
    #[test]
    fn kept_lines_show_what_new_ones_would() {
        let mut seed = 0x2545_F491u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed >> 4
        };
        let mut ppu = Ppu::new(false);
        let mut left = 0;
        for reg in 0..0x34u8 {
            for _ in 0..2 {
                ppu.write(reg, random() as u8);
            }
        }
        ppu.write(0x00, 0x0F);
        for at in 0..0x8000 {
            ppu.vram[at] = random() as u16 & random() as u16;
        }
        for frame in 0..2000 {
            // Quiet pictures, for lines to be kept, between those with writes.
            let writes = if frame % 4 == 0 { random() % 8 } else { 0 };
            let at: Vec<u32> = (0..writes).map(|_| random() % 262).collect();
            for line in 0..262u16 {
                ppu.start_line(line);
                for &w in &at {
                    if w == line as u32 {
                        ppu.catch_up(random() % 341);
                        let often = [0x04, 0x05, 0x18, 0x19, 0x21, 0x22, 0x22, 0x22];
                        let reg = if random() % 3 != 0 { often[random() as usize % 8] } else { (random() % 0x34) as u8 };
                        let v = random() as u8;
                        // Seldom blank or dark.
                        ppu.write(reg, if reg == 0 { 0x0F } else { v });
                    }
                }
                if line == 0 || line > ppu.visible_lines() {
                    continue;
                }
                // Whether the line is left alone shows by a colour that is none.
                let row = (line as usize - 1) * 2 + (ppu.interlace() && ppu.field) as usize;
                let place = row * super::super::WIDTH..(row + 1) * super::super::WIDTH;
                let old = ppu.frame[place.clone()].to_vec();
                if ppu.drawn == 0 {
                    ppu.frame[place.clone()].fill(0);
                }
                let wide = ppu.wide[row];
                ppu.end_line();
                if ppu.frame[place.start] == 0 {
                    ppu.render.rows[row].picture = 0;
                    ppu.drawn = 0;
                    ppu.end_line();
                    let width = if wide { 512 } else { 256 };
                    assert_eq!(wide, ppu.wide[row], "frame {frame} line {line}");
                    assert!(old[..width] == ppu.frame[place][..width], "frame {frame} line {line}");
                    left += 1;
                }
                ppu.obj_fetch();
            }
            ppu.vblank();
            ppu.end_frame();
            ppu.next_field();
            if frame % 4 == 1 {
                // A run of VRAM, somewhere.
                ppu.write(0x16, random() as u8);
                ppu.write(0x17, random() as u8);
                for _ in 0..64 {
                    ppu.write(0x18, random() as u8);
                    ppu.write(0x19, random() as u8);
                }
            }
        }
        assert!(left > 10_000, "{left}");
    }

    #[test]
    fn brightness_0_is_black_and_15_full() {
        for b in 0..16 {
            for c in 0..32 {
                let of = if b == 0 { 0 } else { c as u32 * (b + 1) * 255 / (31 * 16) };
                assert_eq!(shown(c << 10 | c << 5 | c, b as u8), BLACK | of << 16 | of << 8 | of, "{b} {c}");
            }
        }
    }
}
