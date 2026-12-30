//! The picture drawn again with several dots for each of the console's along both axes, for hosts
//! with screens to show it on. What gains from that is mode 7's plane, turned and scaled: it is
//! looked up in between the places the console does, while all else is only enlarged.
//!
//! The console's own picture goes on as ever, and what each of its lines in mode 7 was drawn from
//! is kept: the plane's registers, and for each dot what the sprites have there. The finer one is
//! made of that and of VRAM once the frame is over: here, or by the host's GPU from a
//! [`FineScene`]. First each line is drawn anew as the console does. Where that isn't what it
//! drew, as VRAM or a register changed after it, the finer picture takes the console's dot. That
//! doesn't find a change that shows only in the dots in between: those are then of VRAM as it was
//! left.
//!
//! Left as the console has them: lines with mosaic or whose registers change on the way, and pictures
//! with any hires line or interlaced. The finer dots are looked up from the console's place on, right and
//! down, so a plane turned half around by its matrix sits up to a dot off against the sprites.

use super::super::Ppu;
use super::mode7::from_centre;
use super::{BLACK, EDGE, LEVELS, MATH, RANK, direct_colour, math, rgba};

/// The most dots for each of the console's along an axis.
pub const MOST_FINE: usize = 8;

const WIDTH: usize = 256;
/// The most lines a picture has.
const LINES: usize = 239;
/// VRAM's words that mode 7 reads: tiles and their map.
const PLANE: usize = 0x4000;

/// A kept dot is the main screen's front pixel but for the plane's, and from bit 16 the sub
/// screen's, as `render` has them. Those have no palette bits (`PALETTE`), and here are, for each,
/// whether the plane shows on that screen as BG1 and as BG2; then whether the main screen is
/// clipped to black, and whether colour math is on.
const BG1: u32 = 1 << 9;
const BG2: u32 = 1 << 10;
const CLIP: u32 = 1 << 11;
const SUB: u32 = 16;
const MATHS: u32 = CLIP << SUB;
const PIXEL: u32 = 0xF1FF;

/// What a line in mode 7 was drawn from, but for VRAM and its dots.
#[derive(Clone, PartialEq)]
struct Line {
    cgram: [u16; 256],
    /// CGRAM's count of changes (`super::Line::colours`).
    colours: u32,
    m7: [i16; 4],
    centre: [i16; 2],
    scroll: [i16; 2],
    /// M7SEL, and the line's number.
    sel: u8,
    y: u16,
    /// What tags BG1's pixels, and BG2's behind and in front.
    tags: [u16; 3],
    direct: bool,
    level: u16,
    fixed: u16,
    subtract: bool,
    halve: bool,
    back_math: bool,
    use_sub: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Of {
    /// Not drawn since it could be kept.
    Unknown,
    /// All there is to it is the console's own.
    Own,
    Plane,
}

#[derive(Clone)]
pub(crate) struct Fine {
    /// By line. One that the console leaves as it was stays here too.
    of: [Of; LINES],
    lines: Vec<Line>,
    dots: Vec<[u32; WIDTH]>,
}

impl Fine {
    fn new() -> Self {
        let line = Line {
            cgram: [0; 256],
            colours: 0,
            m7: [0; 4],
            centre: [0; 2],
            scroll: [0; 2],
            sel: 0,
            y: 0,
            tags: [0; 3],
            direct: false,
            level: 0,
            fixed: 0,
            subtract: false,
            halve: false,
            back_math: false,
            use_sub: false,
        };
        Self { of: [Of::Unknown; LINES], lines: vec![line; LINES], dots: vec![[0; WIDTH]; LINES] }
    }

    /// Forgets the lines kept, for a picture that goes on from elsewhere.
    pub(crate) fn forget(&mut self) {
        self.of = [Of::Unknown; LINES];
    }
}

/// What the plane is looked up with along a line: M7A to M7D, in 256ths; the line's place across and
/// down from the centre; and the centre.
type Params = [f64; 8];
/// Which of them is the place down.
const V: usize = 5;

fn each(a: &Params, b: &Params, by: impl Fn(f64, f64) -> f64) -> Params {
    std::array::from_fn(|n| by(a[n], b[n]))
}

/// Where the plane is looked up along a line: at its first dot, and what that moves by from dot to
/// dot, in `ONE`ths of a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    from: [i64; 2],
    step: [i64; 2],
}

/// Fine enough for as many steps as a line has dots to end up where they should.
const FRACTION: u32 = 20;
const ONE: i64 = 1 << FRACTION;

impl Line {
    fn flips(&self) -> [bool; 2] {
        [self.sel & 1 != 0, self.sel & 2 != 0]
    }

    fn params(&self) -> Params {
        let [a, b, c, d] = self.m7.map(f64::from);
        let [h, v] = [0, 1].map(|i| from_centre(self.scroll[i] as i32, self.centre[i] as i32));
        let y = self.y as i32;
        let v = v + if self.flips()[1] { 255 - y } else { y };
        [a, b, c, d, h.into(), v.into(), self.centre[0].into(), self.centre[1].into()]
    }

    /// What the next line's differ by if the game changes nothing.
    fn next(&self) -> Params {
        let mut moves = [0.0; 8];
        moves[V] = if self.flips()[1] { -1.0 } else { 1.0 };
        moves
    }

    /// Where the console looks the plane up, as `Ppu::mode7_pixels` has it.
    fn own_place(&self) -> Place {
        let [a, b, c, d] = self.m7.map(i32::from);
        let [cx, cy] = self.centre.map(i32::from);
        let [h, v] = [0, 1].map(|i| from_centre(self.scroll[i] as i32, self.centre[i] as i32));
        let y = self.y as i32;
        let y = if self.flips()[1] { 255 - y } else { y };
        let from = |p: i32, q: i32, c: i32| ((p * h) & !63) + ((q * v) & !63) + ((q * y) & !63) + (c << 8);
        let (mut from, mut step) = ([from(a, b, cx), from(c, d, cy)], [a, c]);
        if self.flips()[0] {
            from = [from[0] + 255 * a, from[1] + 255 * c];
            step = [-a, -c];
        }
        let wide = |pair: [i32; 2]| pair.map(|v| (v as i64) << (FRACTION - 8));
        Place { from: wide(from), step: wide(step) }
    }

    /// Where it is looked up for the finer line `sub` of `scale`, with what the line has eased to
    /// `params`, which move on by `moves` to the next.
    fn place(&self, params: &Params, moves: &Params, sub: usize, scale: usize) -> Place {
        let scale = scale as f64;
        let mut p = each(params, moves, |own, moves| own + moves * sub as f64 / scale);
        // Mirrored, the finer dots of each of the console's go the other way in it too.
        let last = 1.0 - 1.0 / scale;
        let [across, down] = self.flips();
        if down {
            p[V] += last;
        }
        let [a, b, c, d, h, v, cx, cy] = p;
        let h = if across { h + 255.0 + last } else { h };
        let unit = (ONE >> 8) as f64;
        // Rounded up, so that a place that is a whole pixel's edge stays past it.
        let whole = |v: f64| (v * unit).ceil() as i64;
        let along = if across { -1.0 } else { 1.0 } / scale;
        Place {
            from: [whole(a * h + b * v + cx * 256.0), whole(c * h + d * v + cy * 256.0)],
            step: [whole(a * along), whole(c * along)],
        }
    }

    /// The plane's pixels in `vram` from `place` on, as `Ppu::mode7_pixels` has them.
    fn look_up(&self, place: Place, vram: &[u16; PLANE], out: &mut [u8]) {
        let pixel = |tile: u16, px: u32, py: u32| (vram[(tile as usize) << 6 | (py as usize & 7) << 3 | px as usize & 7] >> 8) as u8;
        for (x, out) in out.iter_mut().enumerate() {
            let [px, py] = [0, 1].map(|i| ((place.from[i] + place.step[i] * x as i64) >> FRACTION) as u32);
            let tile = vram[((py & 0x3F8) << 4 | (px & 0x3FF) >> 3) as usize] & 0xFF;
            *out = match self.sel >> 6 {
                2 if (px | py) >= 1024 => 0,
                3 if (px | py) >= 1024 => pixel(0, px, py),
                _ => pixel(tile, px, py),
            };
        }
    }

    fn colour(&self, pixel: u32) -> u16 {
        if self.direct && pixel >> RANK == (self.tags[0] >> RANK) as u32 {
            return direct_colour(pixel & 0xFF, 0) as u16;
        }
        self.cgram[pixel as usize & 0xFF]
    }

    /// The colour of the kept `dot` where the plane's pixel is `plane`, as `Mix` has it.
    fn paint(&self, dot: u32, plane: u8) -> u32 {
        let plane = plane as u32;
        let [first, behind, front] = self.tags.map(u32::from);
        let bg1 = if plane != 0 { first | plane } else { 0 };
        let second = if plane & 0x80 != 0 { front } else { behind };
        let bg2 = if plane & 0x7F != 0 { second | plane & 0x7F } else { 0 };
        let screen = |dot: u32| {
            let bg1 = if dot & BG1 != 0 { bg1 } else { 0 };
            let bg2 = if dot & BG2 != 0 { bg2 } else { 0 };
            (dot & PIXEL).max(bg1).max(bg2)
        };
        let (main, sub) = (screen(dot), screen(dot >> SUB));
        let clip = dot & CLIP != 0;
        let own = if clip { 0 } else { self.colour(main) };
        let takes = if main == 0 { self.back_math } else { main & MATH as u32 != 0 };
        if dot & MATHS == 0 || !takes {
            return if clip { BLACK } else { rgba(own, self.level) };
        }
        let (other, halve) = match (self.use_sub, sub) {
            (false, _) => (self.fixed, self.halve),
            (true, 0) => (self.fixed, false),
            _ => (self.colour(sub), self.halve),
        };
        rgba(math(own, other, self.subtract, halve && !clip), self.level)
    }
}

/// How the plane's line moves at its two ends, across and down, in 256ths of a pixel.
type Ends = [f64; 4];

fn ends(from: &Params, to: &Params) -> Ends {
    let at = |[a, b, c, d, h, v, cx, cy]: &Params, x: f64| [a * (h + x) + b * v + cx * 256.0, c * (h + x) + d * v + cy * 256.0];
    let less = |x: f64| {
        let (to, from) = (at(to, x), at(from, x));
        [to[0] - from[0], to[1] - from[1]]
    };
    let ([a, b], [c, d]) = (less(0.0), less(255.0));
    [a, b, c, d]
}

/// How far that is where it is most.
fn reach(moves: &Ends) -> f64 {
    moves.iter().fold(0.0, |most, by| most.max(by.abs()))
}

/// Above 0 if two moves go the same way, by and large, and below if they go opposite ways.
fn alike(a: &Ends, b: &Ends) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// How many lines on either side show whether a move is a jump: a game may give several lines
/// running the same registers.
const AROUND: usize = 3;

/// Too few, in 256ths of a pixel, to be a jump that shows.
const FEW: f64 = 512.0;

/// How far the game moves the plane from where it would go by itself to the next line.
#[derive(Clone, Copy)]
struct Move {
    ends: Ends,
    /// Whether that can be M7A to M7D's rounding alone, which far from the centre goes a long way.
    rounding: bool,
}

impl Move {
    /// From where it would go to where it does.
    fn new(from: &Params, to: &Params) -> Self {
        let rounding = from[4..] == to[4..] && from.iter().zip(to).all(|(from, to)| (to - from).abs() <= 1.0);
        Self { ends: ends(from, to), rounding }
    }
}

/// Whether the plane goes on from line `y` to the next, by its moves at each line (none where the
/// next isn't one, or not of the same kind). A game that draws a plane in perspective gives each line
/// its own scale, which go on smoothly from line to line. Where one part of the picture ends and
/// another starts they jump.
fn goes_on(moves: &[Option<Move>], y: usize) -> bool {
    let Some(Move { ends: own, rounding }) = moves[y] else { return false };
    let far = reach(&own);
    if rounding || far <= FEW {
        return true;
    }
    let others = |around: usize| {
        let ys = y.saturating_sub(around)..(y + around + 1).min(moves.len());
        ys.filter(|&other| other != y).filter_map(|other| moves[other])
    };
    // There and back is two parts that take turns.
    if others(1).any(|other| !other.rounding && alike(&own, &other.ends) < 0.0 && reach(&other.ends) * 2.0 >= far) {
        return false;
    }
    // Next to the horizon a line may go several times as far as the one after it, but the same way.
    let most = others(AROUND).filter(|other| alike(&own, &other.ends) > 0.0).map(|other| reach(&other.ends));
    far <= most.fold(0.0, f64::max) * 8.0 + FEW
}

/// The most lines that `eased` looks at.
const EASED: usize = 17;

/// How much each of a run of numbers counts towards place `at` of the parabola nearest to all of
/// them: by how long the run is, and by `at`.
static WEIGHTS: [[[f64; EASED]; EASED]; EASED + 1] = weights();

const fn weights() -> [[[f64; EASED]; EASED]; EASED + 1] {
    let mut table = [[[0.0; EASED]; EASED]; EASED + 1];
    let mut len = 4;
    while len <= EASED {
        // By polynomials that have nothing to do with each other over these lines: 1, the way from
        // the middle, and the square of that less its mean.
        let count = len as f64;
        let mean = (count * count - 1.0) / 12.0;
        let bends = count * mean * (count * count - 4.0) / 15.0;
        let middle = (count - 1.0) / 2.0;
        let mut at = 0;
        while at < len {
            let own = at as f64 - middle;
            let mut n = 0;
            while n < len {
                let way = n as f64 - middle;
                let bent = (own * own - mean) * (way * way - mean) / bends;
                table[len][at][n] = 1.0 / count + own * way / (count * mean) + bent;
                n += 1;
            }
            at += 1;
        }
        len += 1;
    }
    table
}

/// Number `at` of `run` as the parabola nearest to all of them has it, if rounding can have made it
/// what it is.
///
/// The registers' 256ths are coarse for a scale: rounded one way in one line and the other way in
/// the next, they set a plane's far end half a pixel off and back. In between the console's lines
/// that shows as teeth along what should be straight.
fn eased(run: &[f64], at: usize) -> Option<f64> {
    let own = run[at];
    // Told from its own, which keeps the numbers small.
    let off: f64 = run.iter().zip(&WEIGHTS[run.len()][at]).map(|(v, weight)| (v - own) * weight).sum();
    // A number is rounded by one at the most, or by as much as it goes up at a time where it does so
    // in steps.
    (off.abs() <= 1.0 || off.abs() <= stepped(run)?).then_some(own + off)
}

/// The least that `run` goes up at a time, or down, if it does so more than once, and stays the same
/// in between.
fn stepped(run: &[f64]) -> Option<f64> {
    let (mut least, mut times, mut held) = (f64::INFINITY, 0, false);
    let up = run[run.len() - 1] > run[0];
    for pair in run.windows(2) {
        let by = pair[1] - pair[0];
        if by == 0.0 {
            held = true;
        } else if (by > 0.0) == up {
            (least, times) = (least.min(by.abs()), times + 1);
        } else {
            return None;
        }
    }
    (held && times > 1).then_some(least)
}

/// What the plane is looked up with at each of `lines`, and what that moves by to the next: none
/// where there is no plane.
fn paths(lines: &[Option<&Line>]) -> Vec<Option<(Params, Params)>> {
    let own: Vec<Params> = lines.iter().map(|line| line.map_or([0.0; 8], Line::params)).collect();
    let moves: Vec<_> = (0..lines.len())
        .map(|y| {
            let (line, next) = (lines[y]?, (*lines.get(y + 1)?)?);
            let untouched = each(&own[y], &line.next(), |own, by| own + by);
            (line.sel == next.sel).then(|| Move::new(&untouched, &own[y + 1]))
        })
        .collect();
    let joins: Vec<bool> = (0..lines.len()).map(|y| goes_on(&moves, y)).collect();
    let mut eased_all = own.clone();
    let mut start = 0;
    let mut run = Vec::with_capacity(lines.len());
    while start < lines.len() {
        let end = (start..lines.len()).find(|&y| !joins[y]).map_or(lines.len(), |y| y + 1);
        for n in 0..8 {
            run.clear();
            run.extend(own[start..end].iter().map(|p| p[n]));
            // Most are the same all the way, or go on evenly.
            if run.len() < 4 || run.windows(3).all(|v| v[1] - v[0] == v[2] - v[1]) {
                continue;
            }
            for at in 0..run.len() {
                // As many on both sides, but where the plane ends.
                let around = |lines: usize| {
                    let from = at.saturating_sub(lines / 2).min(run.len() - lines);
                    eased(&run[from..from + lines], at - from)
                };
                if let Some(v) = (4..=run.len().min(EASED)).rev().find_map(around) {
                    eased_all[start + at][n] = v;
                }
            }
        }
        start = end;
    }
    let to_next = |y: usize| joins[y].then(|| each(&eased_all[y + 1], &eased_all[y], |next, own| next - own));
    (0..lines.len())
        .map(|y| {
            let line = lines[y]?;
            // A line that doesn't go on goes as the one before it did.
            let moves = to_next(y).or_else(|| to_next(y.checked_sub(1)?)).unwrap_or_else(|| line.next());
            Some((eased_all[y], moves))
        })
        .collect()
}

/// A line to be drawn finer.
struct Plane<'a> {
    line: &'a Line,
    dots: &'a [u32; WIDTH],
    path: (Params, Params),
}

impl Line {
    /// Whether every finer dot shows the pixel the console's does.
    fn is_only_enlarged(&self, (params, moves): &(Params, Params)) -> bool {
        *params == self.params() && self.m7 == [0x100, 0, 0, 0x100] && *moves == self.next()
    }
}

/// What a host's GPU draws the finer picture from, as [`gpu::scene`](crate::gpu::scene) tells.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct FineScene<'a> {
    /// Dots for each of the console's along both axes.
    pub scale: usize,
    /// [`FineScene::LINE`] for each of the picture's lines. 0: none if the console's own dots are
    /// all there is to it, or else one more than which of `dots`' and `places`' lines it is. 1:
    /// what is outside the plane, as M7SEL's top bits have it; from bit 2 whether BG1 is of direct
    /// colours, whether colour math subtracts, whether it halves, whether the backdrop takes it,
    /// and whether it is with the sub screen; and from bit 8 which palette. 2: the fixed colour, and
    /// from bit 16 what a channel is multiplied by for the high byte to be what shows. 3: what is
    /// added to a pixel of BG1, and from bit 16 to one of BG2 behind; 4: to one of BG2 in front. The
    /// rest: nothing, for a GPU to look at four at a time.
    pub lines: Vec<u32>,
    /// For each line drawn finer a slice, with one for each of the console's dots: the front pixel of the main
    /// screen but for the plane's, and from bit 16 the sub screen's. A pixel is an entry of the
    /// palette, in bit 8 whether it takes colour math, and from bit 12 its rank: the largest one
    /// shows, and 0 is the backdrop. In between, from bit 9: whether the plane shows on the main
    /// screen as BG1, as BG2, and whether that screen is clipped to black; and from bit 25: whether
    /// the plane shows on the sub screen as BG1, as BG2, and whether colour math is on.
    pub dots: Vec<&'a [u32]>,
    /// For each such line, first as the console has it (see [`gpu`](crate::gpu) for what that is for) and then for each of its finer lines: where
    /// its first dot is on the plane and what that moves by from one to the next, x and y each. Each
    /// is two words, whole pixels and [`FineScene::FRACTION`] bits of the rest.
    pub places: Vec<u32>,
    /// The palettes that `lines` number, 256 colours of 15 bits each.
    pub palettes: Vec<u16>,
}

impl FineScene<'_> {
    /// Words of `lines` for one.
    pub const LINE: usize = 8;
    /// How many bits the second word of a place on the plane has: a pixel is 1 shifted by as many.
    pub const FRACTION: u32 = FRACTION;
}

impl Place {
    fn words(&self) -> [u32; 8] {
        let [x, y] = self.from.map(|v| [(v >> FRACTION) as u32, (v & (ONE - 1)) as u32]);
        let [dx, dy] = self.step.map(|v| [(v >> FRACTION) as u32, (v & (ONE - 1)) as u32]);
        [x[0], x[1], y[0], y[1], dx[0], dx[1], dy[0], dy[1]]
    }
}

impl Ppu {
    /// Keeps what lines are drawn from, from the next on, or no longer.
    pub(crate) fn set_fine(&mut self, on: bool) {
        if on == self.fine.is_some() {
            return;
        }
        self.fine = on.then(|| Box::new(Fine::new()));
        // None is left as it was for being the same, as it hasn't been kept.
        self.render.rows.iter_mut().for_each(|row| row.picture = 0);
    }

    /// The line is drawn without mode 7's plane.
    pub(super) fn keep_no_plane(&mut self) {
        if let Some(fine) = &mut self.fine {
            fine.of[self.line as usize - 1] = Of::Own;
        }
    }

    /// Keeps what pixels `x0..x1` of the line are drawn from: `runs`, alike in the windows, with what
    /// those mask; whether the sub screen is there at all; the tags of BG1's and BG2's pixels; and by
    /// whether the colour window has a pixel, whether the main screen is clipped to black and whether
    /// colour math is off.
    pub(super) fn keep_plane(
        &mut self,
        (x0, runs): (usize, &[(usize, usize, u8)]),
        layers: u8,
        need_sub: bool,
        tags: &[[u16; 2]; 4],
        (clip_by, no_math_by): ([bool; 2], [bool; 2]),
    ) {
        let y = self.line as usize - 1;
        let Some(fine) = &mut self.fine else { return };
        // The plane's lines go by BG1's mosaic, though BG2 alone shows it.
        let mosaic = self.mosaic >> 4 != 0 && self.mosaic & (layers & 2 | 1) != 0;
        let plane = self.bgmode & 7 == 7 && layers & 3 != 0 && !mosaic && self.setini & 0x08 == 0;
        // A line that was something else further left stays the console's.
        if !plane || x0 != 0 && fine.of[y] != Of::Plane {
            fine.of[y] = Of::Own;
            return;
        }
        fine.of[y] = Of::Plane;
        let dots = &mut fine.dots[y];
        let screens = [(self.tm, self.tmw, 0), (if need_sub { self.ts } else { 0 }, self.tsw, SUB)];
        for &(a, b, mask) in runs {
            let inside = (mask >> 5 & 1) as usize;
            let mut flags = if clip_by[inside] { CLIP } else { 0 } | if no_math_by[inside] { 0 } else { MATHS };
            let mut sprites = 0;
            for (enabled, masked, at) in screens {
                let shown = enabled & layers & !(masked & mask);
                flags |= (if shown & 1 != 0 { BG1 } else { 0 } | if shown & 2 != 0 { BG2 } else { 0 }) << at;
                sprites |= if shown & 0x10 != 0 { PIXEL << at } else { 0 };
            }
            for (dot, &obj) in dots[a..b].iter_mut().zip(&self.render.obj[EDGE + a..]) {
                *dot = flags | (obj as u32 | (obj as u32) << SUB) & sprites;
            }
        }
        let line = Line {
            cgram: self.cgram,
            colours: self.render.colours,
            m7: self.m7,
            centre: [self.m7x, self.m7y],
            scroll: [self.m7hofs, self.m7vofs],
            sel: self.m7sel,
            y: self.line,
            tags: [tags[0][0], tags[1][0], tags[1][1]],
            direct: self.cgwsel & 1 != 0,
            level: LEVELS[self.brightness as usize],
            fixed: (self.fixed[2] as u16) << 10 | (self.fixed[1] as u16) << 5 | self.fixed[0] as u16,
            subtract: self.cgadsub & 0x80 != 0,
            halve: self.cgadsub & 0x40 != 0,
            back_math: self.cgadsub & 0x20 != 0,
            use_sub: self.cgwsel & 0x02 != 0,
        };
        // As does one that changes on the way.
        if x0 != 0 && line != fine.lines[y] {
            fine.of[y] = Of::Own;
        }
        fine.lines[y] = line;
    }

    /// The lines kept of the picture's `shown`, where they gain from being drawn finer; none if some
    /// haven't been drawn since they could be.
    fn planes(&self, shown: std::ops::Range<usize>) -> Option<Vec<Option<Plane<'_>>>> {
        let fine = self.fine.as_ref()?;
        if self.hires_shown || self.interlace_shown || fine.of[shown.clone()].contains(&Of::Unknown) {
            return None;
        }
        let lines: Vec<_> = shown.clone().map(|y| (fine.of[y] == Of::Plane).then(|| &fine.lines[y])).collect();
        if lines.iter().all(Option::is_none) {
            return Some(lines.iter().map(|_| None).collect());
        }
        let plane = |((path, line), dots)| {
            let (line, path): (&Line, _) = (line?, path?);
            (!line.is_only_enlarged(&path)).then_some(Plane { line, dots, path })
        };
        Some(paths(&lines).into_iter().zip(lines).zip(&fine.dots[shown]).map(plane).collect())
    }

    fn plane(&self) -> &[u16; PLANE] {
        self.vram.first_chunk().unwrap()
    }

    /// Draws the picture's lines `shown`, which are `own` as RGBA8, with `scale` dots for each of the
    /// console's into `out`; returns how many of the console's dots were left as they are for not
    /// being what their lines make. None, and `out` as it was, if not all lines have been kept.
    pub(crate) fn fine_frame(&self, shown: std::ops::Range<usize>, own: &[u8], scale: usize, out: &mut Vec<u8>) -> Option<usize> {
        assert!((1..=MOST_FINE).contains(&scale), "{scale} dots for each");
        let planes = self.planes(shown)?;
        let wide = WIDTH * scale;
        out.resize(wide * scale * planes.len() * 4, 0);
        let rows = out.as_chunks_mut::<4>().0.chunks_exact_mut(wide * scale);
        let mut left = 0;
        let (mut one, mut plane) = ([0; WIDTH], vec![0; wide]);
        for ((planes, own), rows) in planes.iter().zip(own.as_chunks::<4>().0.as_chunks::<WIDTH>().0).zip(rows) {
            // As the console draws it, to tell where that isn't what it drew.
            let mut same = [false; WIDTH];
            if let Some(Plane { line, dots, path: (params, moves) }) = planes {
                line.look_up(line.own_place(), self.plane(), &mut one);
                for (x, same) in same.iter_mut().enumerate() {
                    *same = line.paint(dots[x], one[x]).to_le_bytes() == own[x];
                    left += !*same as usize;
                }
                for (sub, row) in rows.chunks_exact_mut(wide).enumerate() {
                    line.look_up(line.place(params, moves, sub, scale), self.plane(), &mut plane);
                    for (x, out) in row.iter_mut().enumerate() {
                        *out = line.paint(dots[x / scale], plane[x]).to_le_bytes();
                    }
                }
            }
            for x in (0..WIDTH).filter(|&x| !same[x]) {
                for row in rows.chunks_exact_mut(wide) {
                    row[x * scale..][..scale].fill(own[x]);
                }
            }
        }
        Some(left)
    }

    /// What the same is drawn from; none if not all lines have been kept, or there is nothing to
    /// draw finer.
    pub(crate) fn fine_scene(&self, shown: std::ops::Range<usize>, scale: usize) -> Option<FineScene<'_>> {
        assert!((1..=MOST_FINE).contains(&scale), "{scale} dots for each");
        let planes = self.planes(shown)?;
        let mut scene = FineScene {
            scale,
            lines: Vec::with_capacity(planes.len() * FineScene::LINE),
            dots: Vec::with_capacity(planes.len()),
            places: Vec::with_capacity(planes.len() * (scale + 1) * 8),
            palettes: Vec::with_capacity(256),
        };
        let mut drawn = 0;
        let mut colours = None;
        for plane in &planes {
            let Some(Plane { line, dots, path: (params, moves) }) = plane else {
                scene.lines.extend([0; FineScene::LINE]);
                continue;
            };
            drawn += 1;
            if colours != Some(line.colours) {
                colours = Some(line.colours);
                scene.palettes.extend(line.cgram);
            }
            let palette = (scene.palettes.len() / 256 - 1) as u32;
            let flags = [line.direct, line.subtract, line.halve, line.back_math, line.use_sub];
            let flags = flags.iter().rev().fold(0, |bits, &on| bits << 1 | on as u32);
            let [first, behind, front] = line.tags.map(u32::from);
            scene.lines.extend([
                drawn,
                (line.sel >> 6) as u32 | flags << 2 | palette << 8,
                line.fixed as u32 | (line.level as u32) << 16,
                first | behind << 16,
                front,
                0,
                0,
                0,
            ]);
            scene.dots.push(*dots);
            scene.places.extend(line.own_place().words());
            for sub in 0..scale {
                scene.places.extend(line.place(params, moves, sub, scale).words());
            }
        }
        (drawn != 0).then_some(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Random(u32);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 >> 4
        }

        fn below(&mut self, end: i32) -> i32 {
            self.next() as i32 % end
        }
    }

    /// The registers of a line: M7A to M7D, M7X, M7Y, M7HOFS and M7VOFS.
    type Registers = [i32; 8];

    fn set(ppu: &mut Ppu, plane: Registers) {
        for (reg, value) in [0x1B, 0x1C, 0x1D, 0x1E, 0x1F, 0x20, 0x0D, 0x0E].into_iter().zip(plane) {
            (value as i16).to_le_bytes().iter().for_each(|&byte| ppu.write(reg, byte));
        }
    }

    /// Draws a picture, `line` giving each line its registers before it starts.
    fn picture(ppu: &mut Ppu, mut line: impl FnMut(&mut Ppu, u16)) {
        ppu.start_line(0);
        for y in 1..=ppu.visible_lines() {
            line(ppu, y);
            ppu.start_line(y);
            ppu.end_line();
            ppu.obj_fetch();
        }
        ppu.start_line(ppu.visible_lines() + 1);
        ppu.end_frame();
    }

    /// A console in mode 7 whose map has the tile `map` says, each of one colour, by its number.
    fn plane(map: impl Fn(usize, usize) -> u8) -> Ppu {
        let mut ppu = Ppu::new(false);
        ppu.set_fine(true);
        for at in 0..PLANE {
            ppu.vram[at] = map(at % 128, at / 128) as u16 | ((at / 64) as u16) << 8;
        }
        for entry in 0..256 {
            ppu.write(0x22, entry as u8);
            ppu.write(0x22, 0);
        }
        for (reg, value) in [(0x00, 0x0F), (0x05, 7), (0x2C, 1)] {
            ppu.write(reg, value);
        }
        ppu
    }

    /// The console's picture, and the finer one with how many dots of it were left as they were.
    fn finer(ppu: &Ppu, scale: usize) -> (Vec<u8>, Vec<u8>, usize) {
        let lines = ppu.lines_shown as usize;
        let own: Vec<u8> = (0..lines)
            .flat_map(|y| &ppu.frame[y * 2 * super::super::super::WIDTH..][..WIDTH])
            .flat_map(|dot| dot.to_le_bytes())
            .collect();
        let mut out = Vec::new();
        let left = ppu.fine_frame(0..lines, &own, scale, &mut out).unwrap();
        (own, out, left)
    }

    /// The entry a dot of `plane`'s shows.
    fn entry(picture: &[u8], scale: usize, x: usize, y: usize) -> usize {
        let dot = &picture[(y * WIDTH * scale + x) * 4..][..4];
        dot[0] as usize >> 3 | (dot[1] as usize >> 3) << 5
    }

    /// Every line in mode 7 comes out as the console drew it, whatever else is on: sprites, the
    /// second background, windows, colour math, direct colours.
    #[test]
    fn a_line_drawn_anew_is_the_consoles() {
        let mut random = Random(0x1234_5678);
        let mut lines = 0;
        for round in 0..150 {
            let mut ppu = Ppu::new(false);
            ppu.set_fine(true);
            for word in ppu.vram.iter_mut() {
                let value = random.next();
                *word = if value & 1 != 0 { (value >> 8) as u16 } else { (value >> 8 & 0xFF) as u16 };
            }
            for reg in [0x22, 0x04] {
                (0..544).for_each(|_| ppu.write(reg, random.next() as u8));
            }
            // With overscan or not.
            let tall = if round % 3 == 0 { 4 } else { 0 };
            ppu.write(0x33, tall);
            picture(&mut ppu, |ppu, y| {
                if y == 1 || random.below(20) == 0 {
                    for reg in (0x23..0x33).chain([0x01, 0x1A]) {
                        ppu.write(reg, random.next() as u8);
                    }
                    ppu.write(0x33, random.next() as u8 & 0x42 | tall);
                    ppu.write(0x05, if random.below(8) == 0 { random.next() as u8 } else { 7 });
                    ppu.write(0x06, if random.below(4) == 0 { random.next() as u8 } else { 0x0F });
                    ppu.write(0x00, random.next() as u8 & 0x0F);
                }
                if random.below(3) == 0 {
                    ppu.write(0x22, random.next() as u8);
                }
                set(ppu, std::array::from_fn(|_| random.below(0x4000) - 0x2000));
            });
            // Modes 5 and 6 are left to the console altogether.
            if ppu.hires_shown {
                continue;
            }
            let scale = 1 + round % 8;
            let (_, _, left) = finer(&ppu, scale);
            assert_eq!(left, 0, "round {round}");
            lines += ppu.fine_scene(0..ppu.lines_shown as usize, scale).map_or(0, |scene| scene.dots.len());
        }
        assert!(lines > 10_000, "{lines}");
    }

    /// A plane shrunk to a quarter shows all its pixels at four times the dots, mirrored or not.
    #[test]
    fn a_shrunk_plane_shows_what_lies_in_between() {
        for sel in 0..4 {
            let mut ppu = plane(|x, y| (x % 16 + y % 16 * 16) as u8);
            ppu.write(0x1A, sel);
            picture(&mut ppu, |ppu, _| set(ppu, [0x400, 0, 0, 0x400, 0, 0, 0, 0]));
            let (_, fine, left) = finer(&ppu, 4);
            assert_eq!(left, 0);
            for (y, x) in (0..896).flat_map(|y| (0..1024).map(move |x| (y, x))) {
                let px = if sel & 1 != 0 { 1023 - x } else { x };
                // The first line is number 1.
                let py = if sel & 2 != 0 { 1023 - (y + 4) } else { y + 4 };
                assert_eq!(entry(&fine, 4, x, y), px / 8 % 16 + py / 8 % 16 * 16, "{sel}: {x}, {y}");
            }
        }
    }

    /// One at the size it is has nothing to gain.
    #[test]
    fn a_plane_as_it_is_is_left_to_the_console() {
        for sel in 0..4 {
            let mut ppu = plane(|x, y| (x ^ y) as u8);
            ppu.write(0x1A, sel);
            picture(&mut ppu, |ppu, _| set(ppu, [0x100, 0, 0, 0x100, 5, 6, 7, 8]));
            assert!(ppu.fine_scene(0..224, 3).is_none());
            let (own, fine, _) = finer(&ppu, 3);
            let same = (0..224 * 3).all(|y| (0..256 * 3).all(|x| entry(&fine, 3, x, y) == entry(&own, 1, x / 3, y / 3)));
            assert!(same, "{sel}");
        }
    }

    /// A plane in perspective: straight lines on it are straight, whether the game gives its scale
    /// for each line or for every second or third.
    #[test]
    fn a_plane_in_perspective_goes_on_evenly() {
        for held in 1..=3 {
            // Stripes along the plane that all meet at the horizon.
            let mut ppu = plane(|x, _| 1 + (x % 2) as u8);
            picture(&mut ppu, |ppu, y| {
                let depth = 40.0 + (y / held * held) as f64;
                let scale = (256.0 * 200.0 / depth).round() as i32;
                set(ppu, [scale, 0, 0, scale, 512, 512, 384, 400]);
            });
            let (_, fine, left) = finer(&ppu, 8);
            assert_eq!(left, 0);
            // The edge of the stripe 48 pixels right of the middle.
            for y in 100..200 * 8 {
                let depth = 40.0 + 1.0 + y as f64 / 8.0 - (held - 1) as f64 / 2.0;
                let edge = (128.0 + 48.0 * depth / 200.0) * 8.0;
                let (x, near) = (edge.round() as usize, 3 + held as usize * 2);
                let row = |x: usize| entry(&fine, 8, x, y);
                let found = (x - near..x + near).any(|x| row(x) != row(x + 1));
                assert!(found, "every {held}, line {y}: no edge about {x}");
            }
        }
    }

    /// Far from its centre a plane shakes by several pixels for the registers' rounding, which is no
    /// jump.
    #[test]
    fn a_turned_plane_far_from_its_centre_is_joined() {
        for turned in 0..60 {
            let (sin, cos) = (turned as f64 / 60.0 * std::f64::consts::TAU).sin_cos();
            let mut ppu = plane(|x, y| (x ^ y) as u8);
            picture(&mut ppu, |ppu, y| {
                let scale = 256.0 * 200.0 / (40.0 + y as f64);
                let [sin, cos] = [sin, cos].map(|by| (by * scale).round() as i32);
                set(ppu, [cos, -sin, sin, cos, 0, 0, 900, 900]);
            });
            let lines: Vec<_> = ppu.fine.as_ref().unwrap().lines[..224].iter().map(Some).collect();
            let paths: Vec<_> = paths(&lines).into_iter().flatten().collect();
            for (y, pair) in paths.windows(2).enumerate() {
                let end = each(&pair[0].0, &pair[0].1, |own, moves| own + moves);
                assert!(reach(&ends(&end, &pair[1].0)) < 0.01, "turned {turned}, line {y}");
            }
        }
    }

    /// Where the picture has another part, it starts at once, and a line elsewhere stands alone.
    #[test]
    fn lines_are_not_joined_over_a_jump() {
        let mut ppu = plane(|x, _| x as u8);
        picture(&mut ppu, |ppu, y| {
            let scale = if y <= 80 { 0x100 } else { 0x400 };
            set(ppu, [scale, 0, 0, 0x100, 0, 0, if y == 40 { 400 } else { 0 }, 0]);
        });
        let (_, fine, _) = finer(&ppu, 4);
        for (y, x) in (0..896).flat_map(|y| (0..1024).map(move |x| (y, x))) {
            let at = if y / 4 == 39 { 400 + x / 4 } else if y < 320 { x / 4 } else { x };
            assert_eq!(entry(&fine, 4, x, y), at / 8, "{x}, {y}");
        }
    }

    /// Nor over a small one, which moves nothing on either side.
    #[test]
    fn a_small_cut_is_a_cut() {
        for by in [4, 8, 10, 300] {
            let mut ppu = plane(|x, _| x as u8);
            picture(&mut ppu, |ppu, y| set(ppu, [0x100, 0, 0, 0x100, 0, 0, if y <= 100 { 0 } else { by }, 0]));
            assert!(ppu.fine_scene(0..224, 4).is_none(), "{by}");
        }
    }

    /// Two planes that take turns by line stay apart.
    #[test]
    fn lines_by_turns_are_not_joined() {
        for turn in 1..=3 {
            let mut ppu = plane(|x, _| x as u8);
            picture(&mut ppu, |ppu, y| set(ppu, [0x100, 0, 0, 0x100, 0, 0, if y / turn % 2 == 0 { 0 } else { 200 }, 0]));
            assert!(ppu.fine_scene(0..224, 4).is_none(), "{turn}");
        }
    }

    /// A line whose registers change on the way is the console's, unless they come out the same.
    #[test]
    fn a_line_that_changes_on_the_way_is_the_consoles() {
        for by in [0, 5] {
            let mut ppu = plane(|x, y| (x ^ y) as u8 % 3);
            ppu.start_line(0);
            for y in 1..=224 {
                set(&mut ppu, [0x180, 0, 0, 0x180, 0, 0, 0, 0]);
                ppu.start_line(y);
                ppu.catch_up(150);
                set(&mut ppu, [0x180, 0, 0, 0x180, 0, 0, by, 0]);
                ppu.end_line();
                ppu.obj_fetch();
            }
            ppu.start_line(225);
            ppu.end_frame();
            assert_eq!(ppu.fine_scene(0..224, 4).is_none(), by != 0);
        }
    }

    /// What the finer picture can't know of leaves the console's own dots.
    #[test]
    fn dots_of_memory_changed_since_are_the_consoles() {
        let mut ppu = plane(|x, _| x as u8 % 16 + 1);
        picture(&mut ppu, |ppu, _| set(ppu, [0x180, 0, 0, 0x100, 0, 0, 0, 0]));
        for at in 0..PLANE / 2 {
            ppu.vram[at] ^= 0x20;
        }
        let (own, fine, left) = finer(&ppu, 2);
        assert!(left > 0);
        for (y, x) in (0..224).flat_map(|y| (0..256).map(move |x| (y, x))) {
            assert_eq!(entry(&fine, 2, x * 2, y * 2), entry(&own, 1, x, y), "{x}, {y}");
        }
    }

    /// Nothing is drawn finer until every line has been kept, and lines the console leaves as they
    /// were stay kept.
    #[test]
    fn a_picture_is_whole_before_it_is_drawn_finer() {
        let mut ppu = plane(|x, y| (x * y) as u8);
        let still = |ppu: &mut Ppu, _| set(ppu, [0x123, 0x45, -0x45, 0x123, 9, 9, 0, 0]);
        ppu.set_fine(false);
        picture(&mut ppu, still);
        ppu.set_fine(true);
        assert!(ppu.fine_scene(0..224, 2).is_none());
        picture(&mut ppu, still);
        let (_, first, _) = finer(&ppu, 2);
        picture(&mut ppu, still);
        assert!(ppu.fine_scene(0..224, 2).is_some());
        assert!(finer(&ppu, 2).1 == first);
        ppu.fine.as_mut().unwrap().forget();
        assert!(ppu.fine_scene(0..224, 2).is_none());
    }
}
