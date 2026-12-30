//! The DSP-1's commands worked out here, for when there is no dump of its program (`upd` runs
//! one). The chip does the arithmetic of a 3D view: products, sines, distances, turned points,
//! and the Mode 7 matrices that lay a map out as the ground.
//!
//! After fullsnes (the ports, the list of commands), the SNESdev Wiki's "DSP-1" and SnesLab's
//! "DSP1" (what each takes and gives, number formats, formulas, cycles) and the OpenSNES SDK's
//! DSP-1 pages (values and directions its author measured on the chip's program). Where those
//! give no formula, it is worked out from the geometry, so last digits differ from the chip's.
//!
//! Those don't settle where the eye is, which way headings turn, and how large Attitude's
//! matrices are and in which order its angles turn. That comes from the games: Super Mario Kart's
//! karts move the way its camera is told to look and its recorded demo stays on the road, and
//! Pilotwings' plane flies level and turns the way it banks.

use std::f64::consts::TAU;

/// The chip's clock.
const HZ: u64 = 7_600_000;

/// The master clocks that `cycles` of the chip take, of a DSP-2 or DSP-3 too.
pub(super) fn master(cycles: u64) -> u64 {
    cycles * crate::system::NTSC_HZ as u64 / HZ
}

/// Whether a loaded state's `clock` and `ready` are ones a stand-in can have with the console at
/// `now`: the longest waits are the DSP-3's, for all pairs of its objects.
pub(super) fn timely(clock: u64, ready: u64, now: u64) -> bool {
    clock <= now && ready <= now.saturating_add(master(0x1_0000))
}

/// What the chip waits for on its data port.
const COMMAND: u8 = 0;
const INPUT: u8 = 1;
const OUTPUT: u8 = 2;

pub struct Dsp1 {
    /// Put in halfway through a transfer it knows nothing of: deaf until the port goes quiet.
    lost: bool,
    command: u8,
    phase: u8,
    /// Words the phase has gone through, and how many it has.
    at: u16,
    of: u16,
    input: [i16; 7],
    output: [i16; 4],
    /// The data port's register, and whether its low byte has gone by.
    dr: u16,
    half: bool,
    /// The Raster line that the output is for.
    raster: i16,
    /// The attitudes A, B and C: rows Forward, Left and Up of each, in 1.15.
    attitudes: [i16; 27],
    /// What Parameter was last given.
    camera: [i16; 7],
    clock: u64,
    /// The master clock at which the results are there.
    ready: u64,
}

crate::state::snapshot!(Dsp1 {
    lost: bool,
    command: u8,
    phase: u8,
    at: u16,
    of: u16,
    input: [i16; 7],
    output: [i16; 4],
    dr: u16,
    half: bool,
    raster: i16,
    attitudes: [i16; 27],
    camera: [i16; 7],
    clock: u64,
    ready: u64,
});

impl Default for Dsp1 {
    fn default() -> Self {
        Self {
            lost: false,
            command: 0,
            phase: COMMAND,
            at: 0,
            of: 0,
            input: [0; 7],
            output: [0; 4],
            dr: 0x80,
            half: false,
            raster: 0,
            attitudes: [0; 27],
            camera: [0; 7],
            clock: 0,
            ready: 0,
        }
    }
}

/// The command a byte stands for. Of the ones no document lists, $3x are taken as $1x, as $38 is
/// $18 and $20 is $00, and the rest as the first in their column.
fn known(command: u8) -> Option<u8> {
    let column = command & 0x0F;
    match command {
        0x00 | 0x10 | 0x20 | 0x01 | 0x11 | 0x21 | 0x02 | 0x03 | 0x13 | 0x23 | 0x04 | 0x14 | 0x06 | 0x08 | 0x18
        | 0x28 | 0x38 | 0x0A | 0x1A | 0x0B | 0x1B | 0x2B | 0x0C | 0x1C | 0x0D | 0x1D | 0x2D | 0x0E | 0x0F | 0x1F
        | 0x2F => Some(command),
        0x30 | 0x34 | 0x3A | 0x3C | 0x3F => Some(command & 0x1F),
        0x12..=0x3F if !matches!(column, 5 | 7 | 9) => Some(column),
        _ => None,
    }
}

/// How many words a command takes and gives, and the chip's cycles it needs.
fn shape(command: u8) -> (u16, u16, u16) {
    match command {
        0x00 | 0x20 => (2, 1, 26),
        0x10 => (2, 2, 98),
        0x01 | 0x11 | 0x21 => (4, 0, 164),
        0x02 => (7, 4, 892),
        0x03 | 0x13 | 0x23 => (3, 3, 44),
        0x04 => (2, 2, 59),
        0x14 => (6, 3, 444),
        0x06 => (3, 3, 627),
        0x08 => (3, 2, 34),
        0x18 | 0x38 => (4, 1, 38),
        0x28 => (3, 1, 156),
        0x0A | 0x1A => (1, 4, 433),
        0x0B | 0x1B | 0x2B => (3, 1, 36),
        0x0C => (3, 2, 64),
        0x1C => (6, 3, 147),
        0x0D | 0x1D | 0x2D => (3, 3, 45),
        0x0E => (2, 2, 228),
        // The memory test, the data ROM and the version.
        0x1F => (1, 1024, 26),
        _ => (1, 1, 26),
    }
}

/// The chip's cycles for a Raster line after the first, which alone the documented 433 are for.
/// Not measured: Pilotwings drops its panel when a frame's 140 to 180 lines run over, which
/// they do above about 350 in its plane and 190 in its skydiving.
const NEXT_LINE: u16 = 150;

/// Master clocks (4 lines) without an access after which a transfer is taken to be over.
const QUIET: u64 = 4 * 1364;

impl Dsp1 {
    /// One that takes over at `clock` from a chip that was amid a transfer.
    pub fn lost(clock: u64) -> Self {
        Self { lost: true, clock, ready: clock, ..Self::default() }
    }

    /// Whether it waits for a command.
    pub fn idle(&self) -> bool {
        self.phase == COMMAND && !self.lost
    }

    /// Whether a loaded state is one the chip can be in.
    pub fn sane(&self) -> bool {
        match self.phase {
            COMMAND => true,
            INPUT | OUTPUT => {
                let (takes, gives, _) = shape(self.command);
                self.at < self.of && self.of == if self.phase == INPUT { takes } else { gives }
            }
            _ => false,
        }
    }

    /// Whether a loaded state's times fit a console at `now`.
    pub fn timely(&self, now: u64) -> bool {
        timely(self.clock, self.ready, now)
    }

    pub fn run(&mut self, until: u64) {
        self.clock = self.clock.max(until);
    }

    /// RQM (bit 7) while the port waits, DRS (bit 4) between a word's bytes, DRC (bit 2) while
    /// it takes a command's single byte.
    pub fn read_sr(&self) -> u8 {
        ((self.clock >= self.ready) as u8) << 7 | (self.half as u8) << 4 | ((self.phase == COMMAND) as u8) << 2
    }

    /// Until when `read_sr` says the same, with nothing else done.
    pub fn stays(&self) -> u64 {
        if self.clock < self.ready { self.ready } else { u64::MAX }
    }

    /// A read moves the chip on as a write does: a command read is the $80 left there, which is
    /// none. One before the results are ready still gets them.
    pub fn read_dr(&mut self) -> u8 {
        let v = if self.half { self.dr >> 8 } else { self.dr } as u8;
        self.access(false);
        v
    }

    pub fn write_dr(&mut self, v: u8) {
        self.dr = if self.half {
            (self.dr & 0x00FF) | (v as u16) << 8
        } else {
            (self.dr & 0xFF00) | v as u16
        };
        self.access(true);
    }

    /// A byte has gone over the port.
    fn access(&mut self, written: bool) {
        let quiet = self.clock.saturating_sub(self.ready);
        self.ready = self.clock;
        if self.lost && quiet < QUIET {
            self.dr = 0x80;
            return;
        }
        self.lost = false;
        if self.phase == COMMAND {
            if let Some(command) = known(self.dr as u8) {
                self.command = command;
                self.begin(INPUT, shape(command).0);
            } else {
                self.dr = 0x80;
            }
            return;
        }
        self.half = !self.half;
        if self.half {
            return;
        }
        let at = self.at as usize;
        self.at += 1;
        if self.phase == INPUT {
            self.input[at] = self.dr as i16;
            if self.at == self.of {
                self.execute();
            }
            return;
        }
        let streams = matches!(self.command, 0x0A | 0x1A);
        if self.at < self.of {
            self.dr = self.output[self.at as usize & 3] as u16;
        } else if streams && !(written && self.dr >> 8 == 0x80) {
            // Raster goes on line after line until $8000 is written over a D; Super Mario Kart
            // also ends it with nothing but $80s.
            self.raster = self.raster.wrapping_add(1);
            self.output = Camera::new(&self.camera).raster(self.raster);
            self.wait(NEXT_LINE);
            self.begin(OUTPUT, 4);
        } else {
            self.finish();
        }
    }

    fn begin(&mut self, phase: u8, of: u16) {
        self.phase = phase;
        self.at = 0;
        self.of = of;
        if phase == OUTPUT {
            self.dr = self.output[0] as u16;
        }
    }

    fn finish(&mut self) {
        self.phase = COMMAND;
        self.dr = 0x80;
    }

    fn wait(&mut self, cycles: u16) {
        self.ready = self.clock + master(cycles as u64);
    }

    fn execute(&mut self) {
        let [a, b, c, d, e, f, _] = self.input;
        let set = (self.command >> 4) as usize * 9;
        let mut out = [0; 4];
        match self.command {
            0x00 | 0x20 => out[0] = ((a as i32 * b as i32) >> 15) as i16,
            0x10 => (out[0], out[1]) = inverse(a, b),
            0x01 | 0x11 | 0x21 => {
                // Half the size given: Pilotwings' lift, turned through it, then carries its weight.
                let size = (a >> 1) as f64;
                for (to, from) in self.attitudes[set..].iter_mut().zip(attitude([b, c, d]).as_flattened()) {
                    *to = nearest(from * size);
                }
            }
            0x02 => {
                self.camera = self.input;
                out = Camera::new(&self.camera).parameter();
            }
            0x03 | 0x13 | 0x23 => {
                let m = &self.attitudes[set..][..9];
                for (i, out) in out[..3].iter_mut().enumerate() {
                    *out = inner([a, b, c], [m[i], m[3 + i], m[6 + i]]);
                }
            }
            0x0D | 0x1D | 0x2D => {
                let m = &self.attitudes[set..][..9];
                for (i, out) in out[..3].iter_mut().enumerate() {
                    *out = inner([a, b, c], [m[i * 3], m[i * 3 + 1], m[i * 3 + 2]]);
                }
            }
            0x0B | 0x1B | 0x2B => {
                let m = &self.attitudes[set..][..3];
                out[0] = inner([a, b, c], [m[0], m[1], m[2]]);
            }
            0x04 => {
                let (sin, cos) = sin_cos_fixed(a);
                (out[0], out[1]) = (product(b, sin) as i16, product(b, cos) as i16);
            }
            0x14 => out[..3].copy_from_slice(&gyrate([a, b, c], [d, e, f])),
            0x06 => out[..3].copy_from_slice(&Camera::new(&self.camera).project([a, b, c])),
            0x08 => {
                let twice = (square(a) + square(b) + square(c)) * 2;
                (out[0], out[1]) = (twice as i16, (twice >> 16) as i16);
            }
            0x18 | 0x38 => {
                // The radius is unsigned.
                let within = square(a) + square(b) + square(c) - (d as u16 as i64).pow(2);
                out[0] = (within >> 15).clamp(-0x8000, 0x7FFF) as i16;
            }
            0x28 => {
                // One low for exact lengths, as measured.
                let sum = square(a) + square(b) + square(c);
                out[0] = ((sum - 1).max(0) as u64).isqrt() as u16 as i16;
            }
            0x0A | 0x1A => {
                self.raster = a;
                out = Camera::new(&self.camera).raster(a);
            }
            0x0C => {
                let (sin, cos) = sin_cos_fixed(a);
                out[0] = clamp(product(b, cos) + product(c, sin));
                out[1] = clamp(product(c, cos) - product(b, sin));
            }
            0x1C => {
                let point = [d as f64, e as f64, f as f64];
                let m = polar([a, b, c]);
                for (i, out) in out[..3].iter_mut().enumerate() {
                    *out = nearest((0..3).map(|row| point[row] * m[row][i]).sum());
                }
            }
            0x0E => out[..2].copy_from_slice(&Camera::new(&self.camera).target(a, b)),
            // The DSP-1B's version. The memory test finds no fault, and the data ROM isn't here.
            0x2F => out[0] = 0x0101,
            _ => {}
        }
        self.output = out;
        let (_, gives, cycles) = shape(self.command);
        self.wait(cycles);
        if gives == 0 {
            self.finish();
        } else {
            self.begin(OUTPUT, gives);
        }
    }
}

fn clamp(v: i32) -> i16 {
    v.clamp(-0x8000, 0x7FFF) as i16
}

/// The nearest word, or the furthest there is.
fn nearest(v: f64) -> i16 {
    // The cast stops at the ends.
    v.round() as i16
}

/// A coordinate on the map, which goes round at 16 bits.
fn wrapped(v: f64) -> i16 {
    v.round() as i64 as i16
}

fn square(v: i16) -> i64 {
    v as i64 * v as i64
}

fn product(a: i16, b: i16) -> i32 {
    (a as i32 * b as i32) >> 15
}

fn inner(a: [i16; 3], b: [i16; 3]) -> i16 {
    let sum: i64 = a.iter().zip(b).map(|(&a, b)| a as i64 * b as i64).sum();
    (sum >> 15).clamp(-0x8000, 0x7FFF) as i16
}

/// The sine and cosine of an angle, 65536 to a turn. Only sums and products, which come out
/// the same on every machine, as states and recordings played elsewhere need.
pub(super) fn sin_cos(angle: i16) -> (f64, f64) {
    // Within an eighth of a turn of a quarter's start.
    let quarter = (angle as i32 + 0x2000) >> 14;
    let x = (angle as i32 - (quarter << 14)) as f64 * (TAU / 65536.0);
    let xx = x * x;
    let sin = x * (1.0 - xx / 6.0 * (1.0 - xx / 20.0 * (1.0 - xx / 42.0 * (1.0 - xx / 72.0 * (1.0 - xx / 110.0)))));
    let cos = 1.0 - xx / 2.0 * (1.0 - xx / 12.0 * (1.0 - xx / 30.0 * (1.0 - xx / 56.0 * (1.0 - xx / 90.0))));
    match quarter & 3 {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// The same in 1.15, where 1 is $7FFF.
fn sin_cos_fixed(angle: i16) -> (i16, i16) {
    let (sin, cos) = sin_cos(angle);
    (nearest(sin * 32767.0), nearest(cos * 32767.0))
}

/// 1 / (`m` x 2^`e`) as a fraction from a half up and a power of 2.
fn inverse(m: i16, e: i16) -> (i16, i16) {
    if m == 0 {
        return (0x7FFF, 0x7FFF);
    }
    // Up to where the fraction's top bit is the half.
    let size = m.unsigned_abs() as i64;
    let up = size.leading_zeros() as i32 - 49;
    let (size, e) = if up < 0 { (0x4000, e as i32 + 1) } else { (size << up, e as i32 - up) };
    // 1/size is over 1 and up to 2: half of it is kept.
    let (half, exponent) = if size == 0x4000 { (0x4000, 2 - e) } else { ((1 << 29) / size, 1 - e) };
    (if m < 0 { -half } else { half } as i16, clamp(exponent))
}

type Matrix = [[f64; 3]; 3];

fn times(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

/// The matrices that turn a point, as a row, about Z, X and Y.
fn turns(z: i16, x: i16, y: i16) -> [Matrix; 3] {
    let ((sz, cz), (sx, cx), (sy, cy)) = (sin_cos(z), sin_cos(x), sin_cos(y));
    [
        [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]],
        [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]],
        [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]],
    ]
}

/// Polar's turn: about Y, X and Z in this order, the angles coming as Z, X and Y.
fn polar([z, x, y]: [i16; 3]) -> Matrix {
    let [z, x, y] = turns(z, x, y);
    times(&times(&y, &x), &z)
}

/// An attitude's: an object's points about its X (the way it faces), Y and Z in this order,
/// the angles coming as Z, Y and X: heading, pitch and roll.
fn attitude([z, y, x]: [i16; 3]) -> Matrix {
    let [z, x, y] = turns(z, x, y);
    times(&times(&x, &y), &z)
}

/// The angle of a sine and cosine of any size, by sums, products and roots alone as `sin_cos`.
fn angle(sin: f64, cos: f64) -> i16 {
    let (small, large) = if sin.abs() < cos.abs() { (sin.abs(), cos.abs()) } else { (cos.abs(), sin.abs()) };
    if large == 0.0 {
        return 0;
    }
    // Halved twice, to at most a 32nd of a turn, where the series is short.
    let halved = |x: f64| x / (1.0 + (1.0 + x * x).sqrt());
    let x = halved(halved(small / large));
    let xx = x * x;
    let series = x * (1.0 - xx * (1.0 / 3.0 - xx * (1.0 / 5.0 - xx * (1.0 / 7.0 - xx * (1.0 / 9.0 - xx / 11.0)))));
    let mut turned = series * 4.0 * (65536.0 / TAU);
    if sin.abs() >= cos.abs() {
        turned = 16384.0 - turned;
    }
    if cos < 0.0 {
        turned = 32768.0 - turned;
    }
    (if sin < 0.0 { -turned } else { turned }).round() as i32 as i16
}

/// The angles of an attitude after it turns by `by` about its own axes.
fn gyrate(angles: [i16; 3], by: [i16; 3]) -> [i16; 3] {
    let m = times(&attitude(by), &attitude(angles));
    let cy = (m[0][0] * m[0][0] + m[0][1] * m[0][1]).sqrt();
    let y = angle(m[0][2], cy);
    if cy < 1e-6 {
        // Nose up or down: only Z and X together are known, so X stays.
        let (sx, cx) = sin_cos(angles[2]);
        return [angle(cx * m[1][0] + sx * m[2][0], cx * m[1][1] + sx * m[2][1]), y, angles[2]];
    }
    [angle(-m[0][1], m[0][0]), y, angle(-m[1][2], m[2][2])]
}

/// The view Parameter sets up. The ground is the plane Z = 0, seen in Mode 7's own axes: X to
/// the right, Y down the map, heading 0 up the map. Screen places are from the picture's
/// middle, right and down.
struct Camera {
    eye: [f64; 3],
    /// Units along the view, to the right and down the screen.
    ahead: [f64; 3],
    right: [f64; 3],
    down: [f64; 3],
    /// How far the screen is from the eye.
    screen: f64,
    /// The view's angle from straight down.
    sin: f64,
    cos: f64,
    /// The heading on the map.
    heading: [f64; 2],
    /// The raster of the "imaginary centre", which the ground's matrices are pivoted on: the
    /// screen's middle, unless the horizon is too near.
    centre: f64,
}

/// How many rasters under the horizon the imaginary centre is at least. The chip's own rule
/// isn't documented; what it gives fits together the same wherever the centre is.
const UNDER_HORIZON: f64 = 16.0;

impl Camera {
    fn new(&[x, y, z, eye, screen, azimuth, zenith]: &[i16; 7]) -> Self {
        let (sa, ca) = sin_cos(azimuth);
        let (sin, cos) = sin_cos(zenith);
        let heading = [sa, -ca];
        let ahead = [heading[0] * sin, heading[1] * sin, -cos];
        let back = eye as f64;
        let mut camera = Self {
            eye: [x as f64 - back * ahead[0], y as f64 - back * ahead[1], z as f64 - back * ahead[2]],
            ahead,
            right: [ca, sa, 0.0],
            down: [-heading[0] * cos, -heading[1] * cos, -sin],
            screen: screen as f64,
            sin,
            cos,
            heading,
            centre: 0.0,
        };
        // Past straight down, the ground is over the horizon instead.
        camera.centre = if sin < 0.0 {
            (camera.horizon() - UNDER_HORIZON).floor().clamp(-32768.0, 0.0)
        } else {
            (camera.horizon() + UNDER_HORIZON).ceil().clamp(0.0, 32767.0)
        };
        camera
    }

    /// The horizon's raster; far off when the view is straight down.
    fn horizon(&self) -> f64 {
        if self.sin.abs() < 1e-9 { -32768.0 } else { -self.screen * self.cos / self.sin }
    }

    /// How fast a line from the eye through raster `v` falls, for each time as far as the screen.
    fn fall(&self, v: f64) -> f64 {
        let fall = self.screen * self.cos + v * self.sin;
        if fall.abs() < 1e-6 { 1e-6 } else { fall }
    }

    /// The place on the ground at a place on the screen.
    fn ground(&self, h: f64, v: f64) -> [i16; 2] {
        let far = self.eye[2] / self.fall(v);
        std::array::from_fn(|i| {
            wrapped(self.eye[i] + far * (self.screen * self.ahead[i] + h * self.right[i] + v * self.down[i]))
        })
    }

    /// The imaginary centre's raster, the horizon's from there, and the ground at the centre.
    fn parameter(&self) -> [i16; 4] {
        let [x, y] = self.ground(0.0, self.centre);
        [nearest(self.centre), nearest((self.horizon() - self.centre).floor()), x, y]
    }

    fn target(&self, h: i16, v: i16) -> [i16; 2] {
        self.ground(h as f64, self.centre + v as f64)
    }

    /// The Mode 7 matrix (8.8) of the raster `v` under the imaginary centre, which turns on the
    /// ground there: A and C are a dot's step along the raster, B and D the way from the centre
    /// shared out over the rasters in between.
    fn raster(&self, v: i16) -> [i16; 4] {
        let fall = self.fall(self.centre + v as f64);
        let across = self.eye[2] / fall * 256.0;
        let along = -self.eye[2] * self.screen / (fall * self.fall(self.centre)) * 256.0;
        [
            nearest(across * self.right[0]),
            nearest(along * self.heading[0]),
            nearest(across * self.right[1]),
            nearest(along * self.heading[1]),
        ]
    }

    /// Where a point is on the screen, and its size there (8.8). Behind the eye all three turn
    /// round.
    fn project(&self, point: [i16; 3]) -> [i16; 3] {
        // The near way round the map, which its height isn't part of.
        let from_eye: [f64; 3] = std::array::from_fn(|i| {
            if i == 2 {
                return point[2] as f64 - self.eye[2];
            }
            let eye = self.eye[i].round();
            point[i].wrapping_sub(eye as i64 as i16) as f64 + (eye - self.eye[i])
        });
        let along = |axis: &[f64; 3]| from_eye.iter().zip(axis).map(|(a, b)| a * b).sum::<f64>();
        let depth = along(&self.ahead);
        let size = self.screen / if depth.abs() < 1e-6 { 1e-6 } else { depth };
        [nearest(along(&self.right) * size), nearest(along(&self.down) * size), nearest(size * 256.0)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(chip: &mut Dsp1) -> i16 {
        i16::from_le_bytes([chip.read_dr(), chip.read_dr()])
    }

    fn give(chip: &mut Dsp1, command: u8, input: &[i16]) {
        assert_eq!(chip.phase, COMMAND);
        chip.write_dr(command);
        for v in input {
            v.to_le_bytes().into_iter().for_each(|b| chip.write_dr(b));
        }
    }

    fn ask<const N: usize>(chip: &mut Dsp1, command: u8, input: &[i16]) -> [i16; N] {
        give(chip, command, input);
        let out = std::array::from_fn(|_| word(chip));
        assert_eq!(chip.phase, COMMAND);
        out
    }

    fn near(a: &[i16], b: &[i16], by: i32) {
        let far = a.iter().zip(b).any(|(&a, &b)| (a as i32 - b as i32).abs() > by);
        assert!(!far && a.len() == b.len(), "{a:?} {b:?}");
    }

    #[test]
    fn sums_give_what_the_chip_was_measured_to() {
        let chip = &mut Dsp1::default();
        assert_eq!(ask(chip, 0x00, &[0x4000, 0x4000]), [0x2000]);
        assert_eq!(ask(chip, 0x18, &[0x3000, 0x4000, 0, 0x1000]), [0x3000]);
        assert_eq!(ask(chip, 0x18, &[3000, 4000, 0, 1000]), [732]);
        assert_eq!(ask(chip, 0x18, &[0, 0, 0, 1000]), [-31]);
        assert_eq!(ask(chip, 0x18, &[30, 40, 0, 5]), [0]);
        assert_eq!(ask(chip, 0x28, &[3, 4, 12]), [12]);
        assert_eq!(ask(chip, 0x28, &[300, 400, 0]), [499]);
        assert_eq!(ask(chip, 0x28, &[0, 0, 10000]), [9999]);
        assert_eq!(ask(chip, 0x28, &[0, 0, 0]), [0]);
        assert_eq!(ask(chip, 0x0C, &[0x4000, 100, 0]), [0, -99]);
        assert_eq!(ask(chip, 0x04, &[-0x4000, 100]), [-100, 0]);
        assert_eq!(ask(chip, 0x08, &[300, 400, 0]), [500_000u32 as u16 as i16, 7]);
        assert_eq!(ask(chip, 0x2F, &[0]), [0x0101]);
    }

    #[test]
    fn inverse_is_a_normal_fraction() {
        let chip = &mut Dsp1::default();
        assert_eq!(ask(chip, 0x10, &[0x4000, 0]), [0x4000, 2]);
        assert_eq!(ask(chip, 0x10, &[0x6000, 3]), [0x5555, -2]);
        assert_eq!(ask(chip, 0x10, &[-0x8000, 0]), [-0x4000, 1]);
        for m in (1..=0x7FFF).chain(-0x8000..0) {
            let (a, e) = inverse(m, 0);
            let one = m as f64 * a as f64 / f64::from(1 << 30) * 2f64.powi(e as i32);
            assert!((one - 1.0).abs() < 1e-4 && a.unsigned_abs() >= 0x4000, "{m}: {a} {e}");
        }
    }

    #[test]
    fn angles_go_there_and_back() {
        for a in i16::MIN..=i16::MAX {
            let (sin, cos) = sin_cos(a);
            let real = (a as f64 * TAU / 65536.0).sin_cos();
            assert!((sin - real.0).abs() < 1e-9 && (cos - real.1).abs() < 1e-9, "{a}");
            assert_eq!(angle(sin * 3.0, cos * 3.0), a);
        }
    }

    #[test]
    fn attitudes_turn_points_there_and_back() {
        let chip = &mut Dsp1::default();
        for set in [0x00, 0x10, 0x20] {
            let angles = [0x1234 + set as i16 * 100, -0x2345, 0x5678];
            give(chip, 0x01 | set, &[0x7FFF, angles[0], angles[1], angles[2]]);
            let point = [1000, -2000, 3000];
            let seen: [i16; 3] = ask(chip, 0x0D | set, &point);
            // Half the size, there and back.
            near(&ask::<3>(chip, 0x03 | set, &seen).map(|v| v * 4), &point, 8);
            assert_eq!(ask(chip, 0x0B | set, &point), [seen[0]]);
        }
    }

    #[test]
    fn an_attitude_is_heading_pitch_and_roll() {
        let chip = &mut Dsp1::default();
        let eighth = 0x2000;
        let global = |chip: &mut Dsp1, angles: [i16; 3], point: [i16; 3]| {
            give(chip, 0x01, &[0x7FFF, angles[0], angles[1], angles[2]]);
            ask::<3>(chip, 0x03, &point)
        };
        near(&global(chip, [0; 3], [2000, 0, 0]), &[1000, 0, 0], 2);
        near(&global(chip, [eighth, 0, 0], [2000, 0, 0]), &[707, -707, 0], 2);
        near(&global(chip, [0, eighth, 0], [2000, 0, 0]), &[707, 0, 707], 2);
        near(&global(chip, [0, 0, eighth], [2000, 0, 0]), &[1000, 0, 0], 2);
        near(&global(chip, [0, 0, eighth], [0, 0, 2000]), &[0, 707, 707], 2);
        // Polar, by the wiki's formula.
        near(&ask::<3>(chip, 0x1C, &[0, eighth, 0, 0, 1000, 0]), &[0, 707, -707], 1);
        near(&ask::<3>(chip, 0x1C, &[0, 0, eighth, 1000, 0, 0]), &[707, 0, 707], 1);
    }

    #[test]
    fn gyrate_turns_the_attitude_on() {
        let chip = &mut Dsp1::default();
        let angles = [0x1000, 0x2000, -0x3000];
        near(&ask::<3>(chip, 0x14, &[angles[0], angles[1], angles[2], 0, 0, 0]), &angles, 1);
        near(&ask::<3>(chip, 0x14, &[0, 0, 0, angles[0], angles[1], angles[2]]), &angles, 1);
        // Nose up: the attitude is the same one, whichever way Z and X share the turn.
        let up = [0x1000, 0x4000, 0x0800];
        let on: [i16; 3] = ask(chip, 0x14, &[up[0], up[1], up[2], 0, 0, 0]);
        let same = attitude(up).as_flattened().iter().zip(attitude(on).as_flattened()).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(same, "{on:?}");
    }

    /// A camera 100 up, tilted a little down, heading `azimuth`.
    fn view(chip: &mut Dsp1, azimuth: i16) -> [i16; 4] {
        ask(chip, 0x02, &[512, 512, 100, 96, 256, azimuth, 0x4000 - 655])
    }

    #[test]
    fn the_view_is_laid_out_as_measured() {
        let chip = &mut Dsp1::default();
        let [vof, vva, cx, cy] = view(chip, 0);
        near(&[cx], &[512], 1);
        assert!(cy < 512, "the ground ahead is up the map");
        let [_, _, east, _] = view(chip, 0x4000);
        assert!(east > 512, "a quarter turn looks right");
        view(chip, 0);
        near(&[vof + vva], &[-16], 1);
        let [ahead, right]: [[i16; 3]; 2] = [[512, 300, 0], [600, 300, 0]].map(|p| ask(chip, 0x06, &p));
        assert!(ahead[0] == 0 && ahead[1] > -16 && ahead[2] > 0, "{ahead:?}");
        assert!(right[0] > 0 && right[1] == ahead[1], "{right:?}");
        let raised: [i16; 3] = ask(chip, 0x06, &[512, 300, 40]);
        assert!(raised[1] < ahead[1], "up is up the screen");
        let behind: [i16; 3] = ask(chip, 0x06, &[600, 1000, 0]);
        assert!(behind[2] < 0 && behind[0] < 0, "{behind:?}");
    }

    #[test]
    fn the_ground_commands_agree() {
        let chip = &mut Dsp1::default();
        for azimuth in [0, 0x1000, 0x4000, -0x3000, i16::MIN] {
            let [vof, _, cx, cy] = view(chip, azimuth);
            assert_eq!(ask(chip, 0x0E, &[0, 0]), [cx, cy]);
            give(chip, 0x0A, &[10]);
            for v in 10..90 {
                let [a, b, c, d] = std::array::from_fn(|i| {
                    if (v, i) != (89, 3) {
                        return word(chip) as f64 / 256.0;
                    }
                    // Written over the last D, $8000 ends it.
                    let d = chip.dr as i16;
                    0x8000u16.to_le_bytes().into_iter().for_each(|b| chip.write_dr(b));
                    d as f64 / 256.0
                });
                // The Mode 7 sum for a dot 50 right of the centre.
                let at = [cx as f64 + 50.0 * a + v as f64 * b, cy as f64 + 50.0 * c + v as f64 * d];
                let view = Camera::new(&chip.camera);
                near(&view.target(50, v), &at.map(nearest), 2);
                let [x, y] = view.target(50, v);
                let [h, down, _] = view.project([x, y, 0]);
                near(&[h, down], &[50, vof + v], 3);
            }
            assert_eq!(chip.phase, COMMAND);
        }
    }

    #[test]
    fn a_view_near_straight_down_or_from_high_up_holds() {
        let chip = &mut Dsp1::default();
        for tilt in [-256, 0, 256] {
            let [vof, _, cx, cy] = ask(chip, 0x02, &[512, 512, 100, 96, 256, 0, tilt]);
            near(&[vof, cx, cy], &[0, 512, 512], 8);
        }
        for z in [12000, 13000] {
            let _: [i16; 4] = ask(chip, 0x02, &[512, 512, z, 20000, 256, 0, 0]);
            near(&ask::<3>(chip, 0x06, &[1512, 512, 0]), &[8, 0, 2], 1);
        }
        // A D of $8000 the chip gives itself doesn't end the lines.
        let _: [i16; 4] = ask(chip, 0x02, &[512, 512, 1000, 96, 256, i16::MIN, 0x4000 - 655]);
        give(chip, 0x0A, &[0]);
        assert_eq!([(); 4].map(|_| word(chip))[3], i16::MIN);
        assert_eq!((chip.phase, chip.raster), (OUTPUT, 1));
        (0..8).for_each(|_| chip.write_dr(0x80));
        assert_eq!(chip.phase, COMMAND);
    }

    #[test]
    fn one_put_in_amid_a_transfer_waits_for_its_end() {
        let chip = &mut Dsp1::lost(1000);
        chip.run(1100);
        // The rest of a Parameter's words, one of which looks like the command.
        [0x02, 0x00, 0x80, 0x01].into_iter().for_each(|v| chip.write_dr(v));
        assert_eq!([(); 8].map(|_| chip.read_dr()), [0x80; 8]);
        assert!(!chip.idle());
        chip.run(1100 + QUIET);
        assert_eq!(ask(chip, 0x00, &[0x4000, 0x4000]), [0x2000]);
        assert!(chip.idle());
    }

    #[test]
    fn nothing_given_breaks_it() {
        let chip = &mut Dsp1::default();
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        for i in 0..400_000u64 {
            chip.run(i * 40);
            let v = random();
            let extreme = [0x00, 0xFF, 0x80, 0x7F][v as usize & 3];
            match v >> 8 & 7 {
                0..=2 => chip.write_dr(v as u8),
                3 | 4 => chip.write_dr(extreme),
                _ => _ = chip.read_dr(),
            }
            assert!(chip.sane());
        }
        // Wherever it is, a run of $80 gets it back to waiting for a command.
        chip.command = 0x02;
        chip.half = false;
        chip.begin(INPUT, 7);
        (0..128).for_each(|_| chip.write_dr(0x80));
        assert_eq!(chip.phase, COMMAND);
    }

    #[test]
    fn results_take_the_chips_time() {
        let chip = &mut Dsp1::default();
        assert_eq!(chip.read_sr(), 0x84);
        give(chip, 0x02, &[0; 7]);
        assert_eq!(chip.read_sr() & 0x80, 0);
        chip.run(892 * 3);
        assert_eq!(chip.read_sr(), 0x80);
        assert_eq!([(); 4].map(|_| word(chip)).len(), 4);
        assert_eq!(chip.read_dr(), 0x80, "past the end");
        assert_eq!(chip.phase, COMMAND);
        assert_eq!(ask(chip, 0x06, &[1, 2, 3]), [0; 3]);
    }
}
