//! The S-DSP, the sound chip: eight voices of compressed samples, their envelopes, noise and the echo.
//!
//! 32 cycles (T0-T31, numbered as in fullsnes's access chart) make one stereo sample. There are two ways through
//! them. [`Dsp::cycle_once`] does what the chip does in each cycle, so that a register written between two cycles
//! acts exactly when it would on the console. [`Dsp::batch`] makes up to 15 whole samples at once, voice by voice,
//! for the usual case that nothing is written meanwhile. Both give the same results.
//!
//! Sources: Martin Korth's fullsnes ("SNES APU DSP ..." chapters), and measurements with blargg's spc_dsp6 test ROM.

use intact_state::{snapshot, snapshot_enum};

/// The most cycles the chip is let fall behind the SPC700: 15 samples.
pub const LAG: u16 = 480;

/// Samples made at once by [`Dsp::batch`], at most.
const BATCH: usize = (LAG / 32) as usize;
/// Room for a batch and one more, a round number for vector instructions.
const ROOM: usize = BATCH + 1;
/// Room for a voice's buffer and all it may unpack in a batch.
const LINE: usize = 12 + 4 * ROOM;

// A voice's registers, at voice * $10 + these (fullsnes, "DSP Registers").
/// The left volume; the right one follows.
const VOLL: usize = 0;
const PITCHL: usize = 2;
const PITCHH: usize = 3;
const SRCN: usize = 4;
const ADSR1: usize = 5;
const ADSR2: usize = 6;
const GAIN: usize = 7;
const ENVX: usize = 8;
const OUTX: usize = 9;
// The chip's own registers.
const MVOL: [usize; 2] = [0x0C, 0x1C];
const EVOL: [usize; 2] = [0x2C, 0x3C];
const KON: usize = 0x4C;
const KOFF: usize = 0x5C;
const FLG: usize = 0x6C;
const ENDX: usize = 0x7C;
const EFB: usize = 0x0D;
const PMON: usize = 0x2D;
const NON: usize = 0x3D;
const EON: usize = 0x4D;
const DIR: usize = 0x5D;
const ESA: usize = 0x6D;
const EDL: usize = 0x7D;
const FIR: usize = 0x0F;

/// FLG: all voices off; no sound comes out; the echo doesn't write.
const FLG_RESET: u8 = 0x80;
const FLG_MUTE: u8 = 0x40;
const FLG_NO_ECHO: u8 = 0x20;

/// Samples between two steps, by rate (fullsnes, "ADSR/Gain (and Noise) Rates"). Rate 0 never steps.
#[rustfmt::skip]
const PERIODS: [u16; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80,
    64, 48, 40, 32, 24, 20, 16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
/// The sample count starts again here: the least common multiple of all periods.
const TICKS: u16 = 2048 * 15;

/// The rates (a bit each) with a period of `odd` times a power of two, up to 2 to the power of the index.
const fn rates_of(odd: u16) -> [u32; 12] {
    let mut sets = [0; 12];
    let mut power = 0;
    while power < 12 {
        let mut rate = 1;
        while rate < 32 {
            let period = PERIODS[rate];
            if period.is_multiple_of(odd) && (period / odd).is_power_of_two() && period / odd <= 1 << power {
                sets[power] |= 1 << rate;
            }
            rate += 1;
        }
        power += 1;
    }
    sets
}
const ONES: [u32; 12] = rates_of(1);
const THREES: [u32; 12] = rates_of(3);
const FIVES: [u32; 12] = rates_of(5);

const LATE_THREES: u16 = 16;
const LATE_FIVES: u16 = 24;

/// The rates that step at sample count `tick`, a bit each. The three families of periods run from the same count
/// but don't begin together: against the plain powers of two those with a 3 are 16 samples late, those with a 5 are
/// 24 (measured with blargg's spc_dsp6).
fn rates_due(tick: u16) -> u32 {
    let twos = |n: u16| n.trailing_zeros().min(11) as usize;
    let mut due = ONES[twos(tick)];
    let from_threes = tick + (TICKS - LATE_THREES);
    if from_threes.is_multiple_of(3) {
        due |= THREES[twos(from_threes)];
    }
    let from_fives = tick + (TICKS - LATE_FIVES);
    if from_fives.is_multiple_of(5) {
        due |= FIVES[twos(from_fives)];
    }
    due
}

/// The interpolation's curve (fullsnes, "4-Point Gaussian Interpolation").
#[rustfmt::skip]
const CURVE: [i16; 512] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2,
    2, 2, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 5, 5, 5, 5,
    6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 9, 9, 9, 10, 10, 10,
    11, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 15, 16, 16, 17, 17,
    18, 19, 19, 20, 20, 21, 21, 22, 23, 23, 24, 24, 25, 26, 27, 27,
    28, 29, 29, 30, 31, 32, 32, 33, 34, 35, 36, 36, 37, 38, 39, 40,
    41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56,
    58, 59, 60, 61, 62, 64, 65, 66, 67, 69, 70, 71, 73, 74, 76, 77,
    78, 80, 81, 83, 84, 86, 87, 89, 90, 92, 94, 95, 97, 99, 100, 102,
    104, 106, 107, 109, 111, 113, 115, 117, 118, 120, 122, 124, 126, 128, 130, 132,
    134, 137, 139, 141, 143, 145, 147, 150, 152, 154, 156, 159, 161, 163, 166, 168,
    171, 173, 175, 178, 180, 183, 186, 188, 191, 193, 196, 199, 201, 204, 207, 210,
    212, 215, 218, 221, 224, 227, 230, 233, 236, 239, 242, 245, 248, 251, 254, 257,
    260, 263, 267, 270, 273, 276, 280, 283, 286, 290, 293, 297, 300, 304, 307, 311,
    314, 318, 321, 325, 328, 332, 336, 339, 343, 347, 351, 354, 358, 362, 366, 370,
    374, 378, 381, 385, 389, 393, 397, 401, 405, 410, 414, 418, 422, 426, 430, 434,
    439, 443, 447, 451, 456, 460, 464, 469, 473, 477, 482, 486, 491, 495, 499, 504,
    508, 513, 517, 522, 527, 531, 536, 540, 545, 550, 554, 559, 563, 568, 573, 577,
    582, 587, 592, 596, 601, 606, 611, 615, 620, 625, 630, 635, 640, 644, 649, 654,
    659, 664, 669, 674, 678, 683, 688, 693, 698, 703, 708, 713, 718, 723, 728, 732,
    737, 742, 747, 752, 757, 762, 767, 772, 777, 782, 787, 792, 797, 802, 806, 811,
    816, 821, 826, 831, 836, 841, 846, 851, 855, 860, 865, 870, 875, 880, 884, 889,
    894, 899, 904, 908, 913, 918, 923, 927, 932, 937, 941, 946, 951, 955, 960, 965,
    969, 974, 978, 983, 988, 992, 997, 1001, 1005, 1010, 1014, 1019, 1023, 1027, 1032, 1036,
    1040, 1045, 1049, 1053, 1057, 1061, 1066, 1070, 1074, 1078, 1082, 1086, 1090, 1094, 1098, 1102,
    1106, 1109, 1113, 1117, 1121, 1125, 1128, 1132, 1136, 1139, 1143, 1146, 1150, 1153, 1157, 1160,
    1164, 1167, 1170, 1174, 1177, 1180, 1183, 1186, 1190, 1193, 1196, 1199, 1202, 1205, 1207, 1210,
    1213, 1216, 1219, 1221, 1224, 1227, 1229, 1232, 1234, 1237, 1239, 1241, 1244, 1246, 1248, 1251,
    1253, 1255, 1257, 1259, 1261, 1263, 1265, 1267, 1269, 1270, 1272, 1274, 1275, 1277, 1279, 1280,
    1282, 1283, 1284, 1286, 1287, 1288, 1290, 1291, 1292, 1293, 1294, 1295, 1296, 1297, 1297, 1298,
    1299, 1300, 1300, 1301, 1302, 1302, 1303, 1303, 1303, 1304, 1304, 1304, 1304, 1304, 1305, 1305,
];

/// The curve's four weights for each fraction of a sample, for the oldest sample first.
const WEIGHTS: [[i16; 4]; 256] = {
    let mut weights = [[0; 4]; 256];
    let mut i = 0;
    while i < 256 {
        weights[i] = [CURVE[255 - i], CURVE[511 - i], CURVE[256 + i], CURVE[i]];
        i += 1;
    }
    weights
};

/// The same times 32, cut to 16 bits: a product with a doubled sample then has the result in its upper half.
const DOUBLED: [[i16; 4]; 256] = {
    let mut weights = WEIGHTS;
    let mut i = 0;
    while i < 1024 {
        weights[i / 4][i % 4] = weights[i / 4][i % 4].wrapping_mul(32);
        i += 1;
    }
    weights
};

/// The sound between four samples (oldest first), at bits 4-11 of the pitch counter. The first three products
/// wrap when added up, only the last addition saturates (fullsnes).
#[inline(always)]
fn interpolate(samples: [i16; 4], counter: u16) -> i32 {
    let weights = &WEIGHTS[(counter >> 4) as usize & 0xFF];
    let part = |i: usize| (samples[i] as i32 * weights[i] as i32) >> 10;
    let early = (part(0) + part(1) + part(2)) as i16;
    (early.saturating_add(part(3) as i16) & !1) as i32
}

/// [`interpolate`] for a batch: `heard` is where in `line` each sample is to be heard, in 4096ths.
#[inline(always)]
fn interpolate_all(line: &[i16; LINE], heard: &[u32; ROOM]) -> [i16; ROOM] {
    let mut parts = [[0i16; 4]; ROOM];
    let mut weights = [[0i16; 4]; ROOM];
    for ((part, weight), &at) in parts.iter_mut().zip(&mut weights).zip(heard) {
        part.copy_from_slice(&line[(at >> 12) as usize & 63..][..4]);
        *weight = DOUBLED[(at >> 4) as usize & 0xFF];
    }
    for (part, weight) in parts.as_flattened_mut().iter_mut().zip(weights.as_flattened()) {
        let sample = *part * 2;
        let high = ((sample as i32 * *weight as i32) >> 16) as i16;
        // A weight over 1023 went in 65536 too low.
        *part = high.wrapping_add(if *weight < 0 { sample } else { 0 });
    }
    let mut sounds = [0; ROOM];
    for (sound, part) in sounds.iter_mut().zip(&parts) {
        *sound = part[0]
            .wrapping_add(part[1])
            .wrapping_add(part[2])
            .saturating_add(part[3])
            & !1;
    }
    sounds
}

/// The BRR filters' weights for the sample before, in 64ths, and the one before that, in 16ths.
const FILTERS: [[i32; 2]; 4] = [[0, 0], [60, 0], [122, -15], [115, -13]];

/// A nibble as a sample, by a block's shift: shifts over 12 leave only the sign (fullsnes, "Bit Rate Reduction
/// Format").
const NIBBLES: [[i16; 16]; 16] = {
    let mut samples = [[0; 16]; 16];
    let mut i = 0;
    while i < 256 {
        let (shift, nibble) = (i / 16, (i % 16) as i32 - if i % 16 < 8 { 0 } else { 16 });
        let shifted = if shift > 12 { nibble >> 3 << 12 } else { nibble << shift };
        samples[shift][i % 16] = (shifted >> 1) as i16;
        i += 1;
    }
    samples
};

/// Two bytes of a BRR block as four samples of 15 bits, from the two samples before (fullsnes).
#[inline(always)]
fn unpack(header: u8, bytes: [u8; 2], old: i16, older: i16) -> [i16; 4] {
    // What a sample that has faded out goes on with.
    if u16::from_le_bytes(bytes) | (old | older) as u16 == 0 {
        return [0; 4];
    }
    let nibbles = &NIBBLES[(header >> 4) as usize];
    let [first, second] = bytes.map(usize::from);
    let mut samples = [first >> 4, first & 15, second >> 4, second & 15].map(|nibble| nibbles[nibble]);
    if header & 0x0C != 0 {
        let [near, far] = FILTERS[(header >> 2 & 3) as usize];
        let (mut old, mut older) = (old as i32, older as i32);
        for sample in &mut samples {
            let sum = *sample as i32 + ((old * near) >> 6) + ((older * far) >> 4);
            // The sum is clamped to 16 bits but only 15 are kept, so loud ones turn over.
            *sample = (sum.clamp(-0x8000, 0x7FFF) << 1) as i16 >> 1;
            older = old;
            old = *sample as i32;
        }
    }
    samples
}

fn scale(sound: i16, volume: u8) -> i16 {
    ((sound as i32 * (volume as i8) as i32) >> 7) as i16
}

fn word(ram: &[u8; 0x10000], at: u16) -> u16 {
    u16::from_le_bytes([ram[at as usize], ram[at.wrapping_add(1) as usize]])
}

fn put_word(ram: &mut [u8; 0x10000], at: u16, value: i16) {
    let [low, high] = value.to_le_bytes();
    ram[at as usize] = low;
    ram[at.wrapping_add(1) as usize] = high;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    #[default]
    Release,
}
snapshot_enum!(Phase {
    Attack,
    Decay,
    Sustain,
    Release
});

/// A voice's volume over time (fullsnes, "ADSR/Gain Envelope").
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Envelope {
    phase: Phase,
    /// 11 bits.
    level: u16,
    /// Where the last step led or would have led, before it was cut to 11 bits.
    target: i16,
}
snapshot!(Envelope {
    phase: Phase,
    level: u16,
    target: i16
});

/// The registers that shape an envelope.
#[derive(Clone, Copy)]
struct Shape {
    adsr1: u8,
    adsr2: u8,
    gain: u8,
}

impl Envelope {
    /// One sample's step. Returns the rates at which the next step can change anything, with the same registers.
    #[inline(always)]
    fn step(&mut self, shape: Shape, due: u32) -> u32 {
        const ANY: u32 = !0;
        let level = self.level as i32;
        if self.phase == Phase::Release {
            self.level = self.level.saturating_sub(8);
            return if self.level == 0 { 0 } else { ANY };
        }
        let fade = level - ((level - 1) >> 8) - 1;
        let adsr = shape.adsr1 & 0x80 != 0;
        let (rate, target) = if adsr {
            match self.phase {
                Phase::Attack => match shape.adsr1 & 15 {
                    15 => (31, level + 1024),
                    rate => (rate * 2 + 1, level + 32),
                },
                Phase::Decay => ((shape.adsr1 >> 4 & 7) * 2 + 16, fade),
                _ => (shape.adsr2 & 31, fade),
            }
        } else if shape.gain & 0x80 == 0 {
            (31, shape.gain as i32 * 16)
        } else {
            let target = match shape.gain >> 5 & 3 {
                0 => level - 32,
                1 => fade,
                2 => level + 32,
                // The bend looks at the last target, not at the level (measured with blargg's spc_dsp6).
                _ if (0..0x600).contains(&self.target) => level + 32,
                _ => level + 8,
            };
            (shape.gain & 31, target)
        };
        // The phases go on under GAIN too, and whether or not the rate is due. Under GAIN the sustain level comes from
        // the wrong register (fullsnes, "Gain Notes").
        let before = *self;
        let sustain = if adsr { shape.adsr2 } else { shape.gain } >> 5;
        if self.phase == Phase::Decay && target >> 8 == sustain as i32 {
            self.phase = Phase::Sustain;
        }
        if self.phase == Phase::Attack && !(0..0x800).contains(&target) {
            self.phase = Phase::Decay;
        }
        self.target = target as i16;
        if due >> rate & 1 != 0 {
            self.level = target.clamp(0, 0x7FF) as u16;
        }
        if *self == before { 1 << rate } else { ANY }
    }
}

/// What all voices share at one sample.
#[derive(Clone, Copy, Default)]
struct Moment {
    /// See [`rates_due`].
    due: u32,
    noise: i16,
    /// Voices to start and to release now: none in the samples between two polls.
    start: u8,
    release: u8,
}

/// What the registers say about how a voice sounds.
#[derive(Clone, Copy)]
struct Manner {
    /// The voice's bit in the registers that have one for each.
    bit: u8,
    shape: Shape,
    noise: bool,
    /// The voice before bends the pitch.
    bent: bool,
    /// FLG's reset bit.
    silenced: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Voice {
    /// The last 12 samples, 15 bits each, in a ring written four at a time.
    ring: [i16; 12],
    /// Where the next four go: 0, 4 or 8.
    place: u8,
    /// Bits 12-14 are whole samples after `place`, the rest a fraction.
    counter: u16,
    /// The BRR block being played, and which of its four pairs of bytes is next.
    block: u16,
    pair: u8,
    envelope: Envelope,
    /// Samples left of the five that a start takes.
    starting: u8,

    // What the chip has read or worked out in earlier cycles for later ones.
    source: u8,
    /// Where the directory says to go after the last block or, while starting, to begin.
    next: u16,
    pitch: u16,
    adsr1: u8,
    header: u8,
    first: u8,
    /// The pitch as bent.
    step: u16,
    /// Four samples are to be unpacked.
    hungry: bool,
    output: i16,
    /// The envelope as ENVX will show it.
    shown: u8,
    /// This sample began the voice, or finished a block with the End bit.
    begun: bool,
    ended: bool,
}
snapshot!(Voice {
    ring: [i16; 12],
    place: u8,
    counter: u16,
    block: u16,
    pair: u8,
    envelope: Envelope,
    starting: u8,
    source: u8,
    next: u16,
    pitch: u16,
    adsr1: u8,
    header: u8,
    first: u8,
    step: u16,
    hungry: bool,
    output: i16,
    shown: u8,
    begun: bool,
    ended: bool,
});

impl Voice {
    fn sane(&self) -> bool {
        matches!(self.place, 0 | 4 | 8)
            && self.ring.iter().all(|sample| (-0x4000..0x4000).contains(sample))
            && self.counter < 0x8000
            && self.pair < 4
            && self.envelope.level < 0x800
            && self.starting <= 5
            && self.pitch < 0x4000
            && self.step < 0x8000
    }

    /// Reads the directory's entry: the first address while the voice is starting, else the one to loop to.
    fn look_up(&mut self, ram: &[u8; 0x10000], directory: u8) {
        let entry = entry(directory, self.source);
        self.next = word(
            ram,
            if self.starting > 0 {
                entry
            } else {
                entry.wrapping_add(2)
            },
        );
    }

    fn pair_at(&self) -> u16 {
        self.block.wrapping_add(1 + 2 * self.pair as u16)
    }

    fn read_block(&mut self, ram: &[u8; 0x10000]) {
        self.header = ram[self.block as usize];
        self.first = ram[self.pair_at() as usize];
    }

    /// Makes the voice's sound for this sample, then moves the envelope on. `before` is the sound of the voice before.
    fn sound(&mut self, now: &Moment, manner: &Manner, before: i16) {
        self.step = if manner.bent {
            bend(self.pitch, before)
        } else {
            self.pitch
        };
        self.hungry = self.counter >= 0x4000;
        if self.starting > 0 {
            if self.starting == 5 {
                self.block = self.next;
                self.pair = 0;
                self.place = 0;
                self.header = 0;
            }
            // The buffer is filled with three pairs, in the second to fourth sample.
            self.hungry = (2..=4).contains(&self.starting);
            self.envelope.level = 0;
            self.envelope.target = 0;
            self.counter = 0;
            self.step = 0;
            self.starting -= 1;
        }

        let sample = if manner.noise {
            now.noise as i32
        } else {
            let from = self.place as usize + (self.counter >> 12) as usize;
            interpolate(std::array::from_fn(|i| self.ring[(from + i) % 12]), self.counter)
        };
        self.output = amplify(sample, self.envelope.level);
        self.shown = (self.envelope.level >> 4) as u8;

        if manner.silenced || self.header & 3 == 1 {
            self.envelope.phase = Phase::Release;
            self.envelope.level = 0;
        }
        if now.release & manner.bit != 0 {
            self.envelope.phase = Phase::Release;
        }
        self.begun = now.start & manner.bit != 0;
        if self.begun {
            self.envelope.phase = Phase::Attack;
            self.starting = 5;
        }
        if self.starting == 0 {
            self.envelope.step(manner.shape, now.due);
        }
    }

    /// Unpacks the next pair if it's time, and moves the pitch counter on.
    fn feed(&mut self, ram: &[u8; 0x10000]) {
        self.ended = false;
        if self.hungry {
            let place = self.place as usize;
            let bytes = [self.first, ram[self.pair_at().wrapping_add(1) as usize]];
            let new = unpack(
                self.header,
                bytes,
                self.ring[(place + 11) % 12],
                self.ring[(place + 10) % 12],
            );
            self.ring[place..place + 4].copy_from_slice(&new);
            self.place = (self.place + 4) % 12;
            self.ended = self.turn_page();
        }
        self.counter = advance(self.counter, self.step);
    }

    /// Goes to the next pair, and after the fourth to the next block. Returns whether that ended the sample.
    #[inline(always)]
    fn turn_page(&mut self) -> bool {
        self.pair = (self.pair + 1) % 4;
        if self.pair != 0 {
            return false;
        }
        let end = self.header & 1 != 0;
        self.block = if end { self.next } else { self.block.wrapping_add(9) };
        end
    }

    /// Silent, and will stay so until it is started.
    fn asleep(&self) -> bool {
        self.envelope.phase == Phase::Release && self.envelope.level == 0
    }

    /// Several samples of [`Voice::sound`] and [`Voice::feed`], for a voice that neither starts nor is starting in
    /// them, with `next` as the directory has it. Puts the sound in `out`, which is 0 before, and returns whether a
    /// block with the End bit was finished.
    fn stretch(
        &mut self,
        ram: &[u8; 0x10000],
        now: &[Moment],
        manner: &Manner,
        before: &[i16],
        out: &mut [i16],
    ) -> bool {
        // Unpacking a pair takes four samples off the pitch counter and moves the buffer on by four, so counted from
        // the buffer's oldest sample at the start, the place that is heard just goes on by the pitch.
        let count = now.len();
        let mut heard = [0; ROOM];
        if manner.bent {
            let mut at = self.counter as u32;
            for (heard, &before) in heard.iter_mut().zip(before) {
                *heard = at;
                at = (at & !0x3FFF) + advance(at as u16 & 0x3FFF, bend(self.pitch, before)) as u32;
                self.counter = (at - (*heard & !0x3FFF)) as u16;
            }
        } else {
            let step = self.pitch as u32;
            for (heard, i) in heard.iter_mut().zip(0..) {
                *heard = self.counter as u32 + i * step;
            }
            self.counter = (heard[count - 1] & 0x3FFF) as u16 + self.pitch;
        }
        let pairs = heard[count - 1] as usize >> 14;

        self.header = ram[self.block as usize];
        if self.asleep() {
            self.output = 0;
            self.shown = 0;
            return self.doze(ram, pairs);
        }

        // The buffer laid out straight, oldest first, and after it all that is unpacked.
        let mut line = [0; LINE];
        let place = self.place as usize;
        line[..12 - place].copy_from_slice(&self.ring[place..]);
        line[12 - place..12].copy_from_slice(&self.ring[..place]);
        let mut ended = false;
        // The first sample that finds the header of a block that ends without a loop.
        let mut stop = if manner.silenced || self.header & 3 == 1 {
            0
        } else {
            usize::MAX
        };
        for pair in 0..pairs.min(ROOM) {
            let recent = &mut line[pair * 4..][..16];
            let new = unpack(self.header, self.pair_bytes(ram), recent[11], recent[10]);
            recent[12..].copy_from_slice(&new);
            if self.turn_page() {
                ended = true;
            }
            self.header = ram[self.block as usize];
            if self.header & 3 == 1 && stop == usize::MAX {
                stop = 1 + heard.iter().take_while(|&&at| at as usize >> 14 <= pair).count();
            }
        }
        let recent = &line[pairs.min(ROOM) * 4..][..12];
        let place = (place + pairs * 4) % 12;
        self.place = place as u8;
        self.ring[place..].copy_from_slice(&recent[..12 - place]);
        self.ring[..place].copy_from_slice(&recent[12 - place..]);

        let mut levels = [0; ROOM];
        self.swell(now, manner, stop, &mut levels[..count]);
        let mut sounds = [0; ROOM];
        if manner.noise {
            for (sound, now) in sounds.iter_mut().zip(now) {
                *sound = now.noise;
            }
        } else {
            sounds = interpolate_all(&line, &heard);
        }
        for (sound, &level) in sounds.iter_mut().zip(&levels) {
            *sound = amplify(*sound as i32, level);
        }
        out.copy_from_slice(&sounds[..count]);
        self.output = sounds[count - 1];
        self.shown = (levels[count - 1] >> 4) as u8;
        ended
    }

    /// The envelope for several samples: puts the level each is heard at in `levels`. After sample `stop` it is cut
    /// off.
    #[inline(always)]
    fn swell(&mut self, now: &[Moment], manner: &Manner, stop: usize, levels: &mut [u16]) {
        let mut envelope = self.envelope;
        let mut wake = !0;
        for (i, (now, level)) in now.iter().zip(levels).enumerate() {
            *level = envelope.level;
            if i == stop {
                envelope.phase = Phase::Release;
                envelope.level = 0;
            }
            if now.release & manner.bit != 0 && envelope.phase != Phase::Release {
                envelope.phase = Phase::Release;
                wake = !0;
            }
            if now.due & wake != 0 {
                wake = envelope.step(manner.shape, now.due);
            }
        }
        self.envelope = envelope;
    }

    /// [`Voice::stretch`] for a sleeping voice whose pitch isn't bent: only the arithmetic, and `next` need not be
    /// read before.
    fn sleep(&mut self, ram: &[u8; 0x10000], count: usize, directory: u8) -> bool {
        self.output = 0;
        self.shown = 0;
        let last = self.counter as u32 + (count as u32 - 1) * self.pitch as u32;
        self.counter = (last & 0x3FFF) as u16 + self.pitch;
        if last < 0x4000 {
            return false;
        }
        self.look_up(ram, directory);
        self.header = ram[self.block as usize];
        self.doze(ram, last as usize >> 14)
    }

    /// Unpacks `pairs` for a voice that nobody hears: ENDX shows them, and what they leave in the buffer can be heard
    /// after the next start.
    fn doze(&mut self, ram: &[u8; 0x10000], pairs: usize) -> bool {
        let mut ended = false;
        for _ in 0..pairs {
            let place = self.place as usize;
            let new = unpack(
                self.header,
                self.pair_bytes(ram),
                self.ring[(place + 11) % 12],
                self.ring[(place + 10) % 12],
            );
            self.ring[place..place + 4].copy_from_slice(&new);
            self.place = (self.place + 4) % 12;
            ended |= self.turn_page();
            self.header = ram[self.block as usize];
        }
        ended
    }

    fn pair_bytes(&self, ram: &[u8; 0x10000]) -> [u8; 2] {
        let at = self.pair_at();
        [ram[at as usize], ram[at.wrapping_add(1) as usize]]
    }
}

/// Where the directory has a source's two addresses.
fn entry(directory: u8, source: u8) -> u16 {
    ((directory as u16) << 8).wrapping_add(source as u16 * 4)
}

/// The pitch bent by the sound of the voice before (fullsnes, "PMON").
#[inline(always)]
fn bend(pitch: u16, before: i16) -> u16 {
    let pitch = pitch as i32;
    (pitch + (((before as i32 >> 5) * pitch) >> 10)) as u16
}

#[inline(always)]
fn amplify(sample: i32, level: u16) -> i16 {
    ((sample * level as i32) >> 11) as i16 & !1
}

#[inline(always)]
fn advance(counter: u16, step: u16) -> u16 {
    ((counter & 0x3FFF) + step).min(0x7FFF)
}

/// The echo: a delay line in RAM and a filter over its last eight samples (fullsnes, "DSP Echo Registers").
#[derive(Clone, Debug, Default, PartialEq)]
struct Echo {
    /// ESA as last taken.
    page: u8,
    /// How far into the buffer, and where it ends; EDL is taken only at its start.
    position: u16,
    length: u16,
    /// Whether FLG lets it write, as last taken.
    writes: bool,
    /// Where in RAM this sample's pair is.
    at: u16,
    /// The last eight samples read, left and right; `newest` is the place of the last.
    heard: [[i16; 8]; 2],
    newest: u8,
    /// The filter's sums so far, and what goes back to RAM.
    filtered: [i16; 2],
    back: [i16; 2],
}
snapshot!(Echo {
    page: u8,
    position: u16,
    length: u16,
    writes: bool,
    at: u16,
    heard: [[i16; 8]; 2],
    newest: u8,
    filtered: [i16; 2],
    back: [i16; 2],
});

impl Echo {
    fn address(&self) -> u16 {
        ((self.page as u16) << 8).wrapping_add(self.position)
    }

    /// Goes to the next pair of the buffer. `edl` is the register.
    #[inline(always)]
    fn move_on(&mut self, edl: u8) {
        if self.position == 0 {
            self.length = buffer_length(edl);
        }
        self.position += 4;
        if self.position >= self.length {
            self.position = 0;
        }
    }
}

fn buffer_length(edl: u8) -> u16 {
    (edl as u16 & 15) << 11
}

/// The echo's filter: tap 0 weighs the oldest of eight samples of 15 bits. The last addition alone saturates
/// (fullsnes).
#[inline(always)]
fn filter(heard: &[i16; 8], taps: &[i8; 8]) -> i16 {
    let part = |i: usize| ((heard[i] as i32 * taps[i] as i32) >> 6) as i16;
    (0..7)
        .fold(0i16, |sum, i| sum.wrapping_add(part(i)))
        .saturating_add(part(7))
        & !1
}

/// [`filter`] for a batch: `heard` has the eight samples before it, then its own.
fn filter_all(heard: &[i16; 8 + ROOM], taps: &[i8; 8]) -> [i16; ROOM] {
    let mut sums = [0i16; ROOM];
    for (tap, &weight) in taps.iter().enumerate() {
        let part = |sample: i16| ((sample as i32 * weight as i32) >> 6) as i16;
        for (sum, &sample) in sums.iter_mut().zip(&heard[1 + tap..][..ROOM]) {
            *sum = if tap < 7 {
                sum.wrapping_add(part(sample))
            } else {
                sum.saturating_add(part(sample)) & !1
            };
        }
    }
    sums
}

/// Adds a voice's samples to a channel; the sum is clamped after each voice.
fn mix(sums: &mut [i16; ROOM], sounds: &[i16; ROOM], volume: u8) {
    for (sum, &sound) in sums.iter_mut().zip(sounds) {
        *sum = sum.saturating_add(scale(sound, volume));
    }
}

#[derive(Clone, Debug)]
pub struct Dsp {
    pub regs: [u8; 128],
    /// The next of the 32 to run.
    pub cycle: u8,
    /// The sound made, left and right in turn. The caller takes it out.
    pub samples: Vec<i16>,
    voices: [Voice; 8],
    echo: Echo,
    /// Counts samples, for the rates; KON and KOFF are polled when it becomes even.
    tick: u16,
    /// 15 bits.
    noise: u16,
    /// KON as written and not yet acted on; KON and KOFF as polled.
    key_on: u8,
    starts: u8,
    releases: u8,
    // Registers as last taken.
    bent: u8,
    noisy: u8,
    echoing: u8,
    directory: u8,
    // On their way to OUTX, ENVX and ENDX.
    next_outx: u8,
    next_envx: u8,
    next_endx: u8,
    /// This sample's sums, left and right: all voices, and those with echo.
    direct: [i16; 2],
    to_echo: [i16; 2],
    left: i16,
}
snapshot!(Dsp {
    regs: [u8; 128],
    cycle: u8,
    voices: [Voice; 8],
    echo: Echo,
    tick: u16,
    noise: u16,
    key_on: u8,
    starts: u8,
    releases: u8,
    bent: u8,
    noisy: u8,
    echoing: u8,
    directory: u8,
    next_outx: u8,
    next_envx: u8,
    next_endx: u8,
    direct: [i16; 2],
    to_echo: [i16; 2],
    left: i16,
} skip { samples });

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Self {
        let mut regs = [0; 128];
        regs[FLG] = FLG_RESET | FLG_MUTE | FLG_NO_ECHO;
        Self {
            regs,
            cycle: 2,
            samples: Vec::new(),
            voices: Default::default(),
            echo: Echo::default(),
            // The chip's own count at power on, as far as the families' phases tell it.
            tick: 2048,
            noise: 0x4000,
            key_on: 0,
            starts: 0,
            releases: 0,
            bent: 0,
            noisy: 0,
            echoing: 0,
            directory: 0,
            next_outx: 0,
            next_envx: 0,
            next_endx: 0,
            direct: [0; 2],
            to_echo: [0; 2],
            left: 0,
        }
    }

    /// Whether a loaded state can be run: every value that is used as an index or could overflow is in range.
    pub fn sane(&self) -> bool {
        self.cycle < 32
            && self.tick < TICKS
            && self.echo.position < 0x7800
            && self.echo.length <= 0x7800
            && self.echo.newest < 8
            && self.voices.iter().all(Voice::sane)
    }

    pub fn read(&self, addr: u8) -> u8 {
        self.regs[addr as usize & 0x7F]
    }

    pub fn write(&mut self, addr: u8, v: u8) {
        let addr = addr as usize;
        if addr >= 0x80 {
            return;
        }
        self.regs[addr] = v;
        match addr {
            KON => self.key_on = v,
            // Any write acknowledges all voices, and what was about to appear.
            ENDX => {
                self.regs[ENDX] = 0;
                self.next_endx = 0;
            }
            // One latch serves all voices, so a write just before the chip's own takes its place.
            _ if addr & 15 == ENVX => self.next_envx = v,
            _ if addr & 15 == OUTX => self.next_outx = v,
            _ => {}
        }
    }

    /// Whether the chip itself writes the register.
    pub fn writes(addr: u8) -> bool {
        let addr = addr as usize & 0x7F;
        addr == ENDX || matches!(addr & 15, ENVX | OUTX)
    }

    /// Whether writing `v` now would change nothing.
    pub fn ignores(&self, addr: u8, v: u8) -> bool {
        addr >= 0x80 || (addr as usize != KON && !Self::writes(addr) && self.regs[addr as usize] == v)
    }

    pub fn run(&mut self, mut cycles: u32, ram: &mut [u8; 0x10000], writable: bool) {
        while cycles > 0 {
            if self.cycle == 0 && cycles >= 32 && self.settled() {
                let mut count = (cycles / 32).min(BATCH as u32) as usize;
                // Within one sample all voices read before the echo writes, but not within several.
                if count > 1 && writable && self.regs[FLG] & FLG_NO_ECHO == 0 && self.echo_feeds_voices(ram) {
                    count = 1;
                }
                self.batch(count, ram, writable);
                cycles -= count as u32 * 32;
            } else {
                self.cycle_once(ram, writable);
                cycles -= 1;
            }
        }
    }

    /// Whether, at T0, everything taken from registers earlier is what they still say.
    fn settled(&self) -> bool {
        self.voices[1].source == self.regs[0x10 + SRCN]
            && self.bent == self.regs[PMON]
            && self.noisy == self.regs[NON]
            && self.echoing == self.regs[EON]
            && self.directory == self.regs[DIR]
            && self.echo.page == self.regs[ESA]
    }

    fn manner(&self, v: usize, adsr1: u8) -> Manner {
        let regs = &self.regs[v * 16..][..16];
        let bit = 1 << v;
        Manner {
            bit,
            shape: Shape {
                adsr1,
                adsr2: regs[ADSR2],
                gain: regs[GAIN],
            },
            noise: self.noisy & bit != 0,
            bent: self.bent & bit != 0 && v > 0,
            silenced: self.regs[FLG] & FLG_RESET != 0,
        }
    }

    /// What the voices share, as things stand now.
    fn moment(&self) -> Moment {
        let polled = self.tick.is_multiple_of(2);
        Moment {
            due: rates_due(self.tick),
            noise: (self.noise << 1) as i16,
            start: if polled { self.starts } else { 0 },
            release: if polled { self.releases } else { 0 },
        }
    }

    /// The part of T30 and T31 that begins the voices' next sample.
    fn next_moment(&mut self) -> Moment {
        self.tick = if self.tick + 1 == TICKS { 0 } else { self.tick + 1 };
        if self.tick.is_multiple_of(2) {
            self.starts = self.key_on;
            self.releases = self.regs[KOFF];
        }
        let moment = self.moment();
        if moment.due >> (self.regs[FLG] & 31) & 1 == 0 {
            return moment;
        }
        self.noise = self.noise >> 1 & 0x3FFF | ((self.noise ^ self.noise >> 1) & 1) << 14;
        self.moment()
    }

    /// Forgets the starts that were polled, right before the next poll.
    fn drop_starts(&mut self) {
        if !self.tick.is_multiple_of(2) {
            self.key_on &= !self.starts;
        }
    }

    /// One cycle, as in fullsnes's "Register and RAM Access Timing Chart".
    fn cycle_once(&mut self, ram: &mut [u8; 0x10000], writable: bool) {
        let time = self.cycle as usize;
        self.cycle = (self.cycle + 1) % 32;
        match time {
            0 => (self.direct, self.to_echo) = ([0; 2], [0; 2]),
            23 => {
                self.take_pitch_high(0);
                self.echo.at = self.echo.address();
                self.echo.newest = (self.echo.newest + 1) % 8;
                self.echo.filtered = [0; 2];
                self.hear(ram, 0);
                self.tap(0);
            }
            24 => {
                self.hear(ram, 1);
                self.tap(1);
                self.tap(2);
            }
            25 => (3..6).for_each(|i| self.tap(i)),
            26 => {
                self.voices[0].read_block(ram);
                self.tap(6);
                self.tap(7);
            }
            27 => {
                self.left = self.master(0);
                for side in 0..2 {
                    let feedback = scale(self.echo.filtered[side], self.regs[EFB]);
                    self.echo.back[side] = self.to_echo[side].saturating_add(feedback) & !1;
                }
            }
            28 => {
                self.bent = self.regs[PMON];
                let sound = [self.left, self.master(1)];
                self.samples
                    .extend(if self.regs[FLG] & FLG_MUTE == 0 { sound } else { [0; 2] });
            }
            29 => {
                self.noisy = self.regs[NON];
                self.echoing = self.regs[EON];
                self.directory = self.regs[DIR];
                self.echo.writes = self.regs[FLG] & FLG_NO_ECHO == 0;
            }
            30 => {
                if self.echo.writes && writable {
                    put_word(ram, self.echo.at, self.echo.back[0]);
                }
                self.echo.writes = self.regs[FLG] & FLG_NO_ECHO == 0;
                self.echo.page = self.regs[ESA];
                self.echo.move_on(self.regs[EDL]);
                self.drop_starts();
            }
            31 => {
                if self.echo.writes && writable {
                    put_word(ram, self.echo.at.wrapping_add(2), self.echo.back[1]);
                }
                self.next_moment();
            }
            _ => {}
        }
        // The voices take turns, three cycles each, from T31 on. The ends of a voice's work overlap with the next two.
        let turn = (time + 1) % 32;
        if turn < 28 {
            self.voice_cycle(turn / 3, turn % 3, ram);
        }
    }

    /// A third of voice `v`'s turn, and what is left to do for the voices before.
    fn voice_cycle(&mut self, v: usize, third: usize, ram: &[u8; 0x10000]) {
        let last = v.checked_sub(1).filter(|&last| last < 8);
        let base = v * 16;
        match third {
            0 => {
                if v < 8 {
                    if v > 0 {
                        self.take_pitch_high(v);
                        self.voices[v].read_block(ram);
                    }
                    let manner = self.manner(v, self.voices[v].adsr1);
                    let before = if v > 0 { self.voices[v - 1].output } else { 0 };
                    let now = self.moment();
                    self.voices[v].sound(&now, &manner, before);
                }
                if let Some(last) = last {
                    self.next_outx = (self.voices[last].output >> 8) as u8;
                }
                if v >= 2 {
                    self.regs[base - 32 + ENVX] = self.next_envx;
                }
            }
            1 => {
                if v < 8 {
                    self.voices[v].feed(ram);
                    self.mix_one(v, 0);
                    // Voices 0 and 1 of the next sample follow after voice 7.
                    let soon = (v + 2) % 8;
                    self.voices[soon].source = self.regs[soon * 16 + SRCN];
                }
                if let Some(last) = last {
                    self.regs[ENDX] = self.next_endx;
                    self.next_envx = self.voices[last].shown;
                }
            }
            _ => {
                if v < 8 {
                    self.mix_one(v, 1);
                    let voice = &self.voices[v];
                    self.next_endx = (self.regs[ENDX] | (voice.ended as u8) << v) & !((voice.begun as u8) << v);
                    let next = (v + 1) % 8;
                    let regs = &self.regs[next * 16..][..16];
                    let voice = &mut self.voices[next];
                    voice.look_up(ram, self.directory);
                    voice.pitch = voice.pitch & 0x3F00 | regs[PITCHL] as u16;
                    voice.adsr1 = regs[ADSR1];
                }
                if let Some(last) = last {
                    self.regs[last * 16 + OUTX] = self.next_outx;
                }
            }
        }
    }

    fn take_pitch_high(&mut self, v: usize) {
        let pitch = &mut self.voices[v].pitch;
        *pitch = *pitch & 0xFF | (self.regs[v * 16 + PITCHH] as u16 & 0x3F) << 8;
    }

    fn mix_one(&mut self, v: usize, side: usize) {
        let part = scale(self.voices[v].output, self.regs[v * 16 + VOLL + side]);
        self.direct[side] = self.direct[side].saturating_add(part);
        if self.echoing >> v & 1 != 0 {
            self.to_echo[side] = self.to_echo[side].saturating_add(part);
        }
    }

    /// Reads one side of the echo.
    fn hear(&mut self, ram: &[u8; 0x10000], side: usize) {
        let sample = word(ram, self.echo.at.wrapping_add(2 * side as u16)) as i16;
        self.echo.heard[side][self.echo.newest as usize] = sample >> 1;
    }

    /// One of the filter's eight products, for both sides. Tap 0 has the oldest sample.
    fn tap(&mut self, tap: usize) {
        let weight = self.regs[tap * 16 + FIR] as i8 as i32;
        for (sum, heard) in self.echo.filtered.iter_mut().zip(&self.echo.heard) {
            let part = ((heard[(self.echo.newest as usize + 1 + tap) % 8] as i32 * weight) >> 6) as i16;
            *sum = if tap < 7 {
                sum.wrapping_add(part)
            } else {
                sum.saturating_add(part) & !1
            };
        }
    }

    /// One side of the final mix.
    fn master(&self, side: usize) -> i16 {
        let direct = scale(self.direct[side], self.regs[MVOL[side]]);
        direct.saturating_add(scale(self.echo.filtered[side], self.regs[EVOL[side]]))
    }

    /// `count` whole samples from T0 on, when [`Dsp::settled`].
    fn batch(&mut self, count: usize, ram: &mut [u8; 0x10000], writable: bool) {
        // Voice 0 is a step ahead: its sound for the first of these samples was made at T31, and its sound for the
        // one after the last still belongs to this batch.
        let mut now = [Moment::default(); ROOM];
        now[0] = self.moment();
        for now in &mut now[1..=count] {
            self.drop_starts();
            *now = self.next_moment();
        }
        let started = now[..=count].iter().fold(0, |all, now| all | now.start);

        let mut direct = [[0; ROOM]; 2];
        let mut to_echo = [[0; ROOM]; 2];
        let mut before = [0; ROOM];
        let mut endx = self.regs[ENDX];
        for v in 0..8 {
            let base = v * 16;
            let regs = &self.regs[base..][..16];
            let manner = self.manner(v, regs[ADSR1]);
            let voice = &mut self.voices[v];
            let mut out = [0; ROOM];
            let mut from = 0;
            let mut ended = endx & manner.bit != 0;
            if v == 0 {
                out[0] = voice.output;
                voice.feed(ram);
                ended = (ended || voice.ended) && !voice.begun;
                from = 1;
            }
            voice.source = regs[SRCN];
            voice.pitch = u16::from_le_bytes([regs[PITCHL], regs[PITCHH] & 0x3F]);
            voice.adsr1 = regs[ADSR1];
            if started & manner.bit == 0 && voice.starting == 0 && !manner.bent && voice.asleep() && from < count {
                ended |= voice.sleep(ram, count - from, self.directory);
                from = count;
            }
            while from < count {
                let plain = |now: &Moment| now.start & manner.bit == 0;
                let until = if voice.starting > 0 {
                    from
                } else if started & manner.bit == 0 {
                    count
                } else {
                    from + now[from..count].iter().take_while(|now| plain(now)).count()
                };
                voice.look_up(ram, self.directory);
                if until > from {
                    let range = from..until;
                    let (now, before) = (&now[range.clone()], &before[range.clone()]);
                    ended |= voice.stretch(ram, now, &manner, before, &mut out[range]);
                    from = until;
                } else {
                    voice.read_block(ram);
                    voice.sound(&now[from], &manner, before[from]);
                    voice.feed(ram);
                    ended = (ended || voice.ended) && !voice.begun;
                    out[from] = voice.output;
                    from += 1;
                }
            }
            endx = endx & !manner.bit | if ended { manner.bit } else { 0 };
            self.next_envx = voice.shown;
            self.next_outx = (voice.output >> 8) as u8;
            if v == 0 {
                voice.look_up(ram, self.directory);
                voice.read_block(ram);
                voice.sound(&now[count], &manner, 0);
            }
            if out != [0; ROOM] {
                for side in 0..2 {
                    let volume = self.regs[base + VOLL + side];
                    mix(&mut direct[side], &out, volume);
                    if self.echoing & manner.bit != 0 {
                        mix(&mut to_echo[side], &out, volume);
                    }
                }
            }
            self.regs[base + ENVX] = self.next_envx;
            self.regs[base + OUTX] = self.next_outx;
            before = out;
        }
        self.regs[ENDX] = endx;
        self.next_endx = endx;
        self.voices[1].source = self.regs[0x10 + SRCN];

        let filtered = self.batch_echo(count, ram, writable, &to_echo);
        let mut sound = [[0; 2]; ROOM];
        if self.regs[FLG] & FLG_MUTE == 0 {
            for side in 0..2 {
                let (master, echo) = (self.regs[MVOL[side]], self.regs[EVOL[side]]);
                for (i, sound) in sound.iter_mut().enumerate() {
                    sound[side] = scale(direct[side][i], master).saturating_add(scale(filtered[side][i], echo));
                }
            }
        }
        self.samples.extend_from_slice(sound[..count].as_flattened());
    }

    /// The echo's part of a batch. Returns the filter's output.
    fn batch_echo(
        &mut self,
        count: usize,
        ram: &mut [u8; 0x10000],
        writable: bool,
        to_echo: &[[i16; ROOM]; 2],
    ) -> [[i16; ROOM]; 2] {
        let feedback = self.regs[EFB];
        let used = feedback | self.regs[EVOL[0]] | self.regs[EVOL[1]] != 0;
        let taps: [i8; 8] = std::array::from_fn(|i| self.regs[i * 16 + FIR] as i8);
        let echo = &mut self.echo;
        echo.writes = self.regs[FLG] & FLG_NO_ECHO == 0;
        let writes = echo.writes && writable;

        // The last eight samples, oldest first, and after them the batch's own.
        let mut heard = [[0i16; 8 + ROOM]; 2];
        let oldest = (echo.newest as usize + 1) % 8;
        for (line, ring) in heard.iter_mut().zip(&echo.heard) {
            line[..8 - oldest].copy_from_slice(&ring[oldest..]);
            line[8 - oldest..8].copy_from_slice(&ring[..oldest]);
        }
        let mut filtered = [[0; ROOM]; 2];
        let mut places = [0u16; ROOM];
        let mut from = 0;
        while from < count {
            // As long as the buffer doesn't come round, no sample hears what another of them wrote.
            let mut until = from;
            while until < count {
                places[until] = echo.address();
                echo.move_on(self.regs[EDL]);
                until += 1;
                if writes && echo.position == 0 {
                    break;
                }
            }
            for i in from..until {
                heard[0][8 + i] = word(ram, places[i]) as i16 >> 1;
                heard[1][8 + i] = word(ram, places[i].wrapping_add(2)) as i16 >> 1;
            }
            for side in 0..2 {
                if !used {
                    continue;
                }
                if until - from < 4 {
                    for i in from..until {
                        let last = heard[side][1 + i..]
                            .first_chunk()
                            .expect("eight samples up to this one");
                        filtered[side][i] = filter(last, &taps);
                    }
                } else if heard[side] != [0; 8 + ROOM] {
                    let all = filter_all(&heard[side], &taps);
                    filtered[side][from..until].copy_from_slice(&all[from..until]);
                }
            }
            if writes {
                for i in from..until {
                    for side in 0..2 {
                        let back = to_echo[side][i].saturating_add(scale(filtered[side][i], feedback)) & !1;
                        put_word(ram, places[i].wrapping_add(2 * side as u16), back);
                    }
                }
            }
            from = until;
        }
        echo.at = places[count - 1];
        echo.newest = 7;
        for (line, ring) in heard.iter().zip(&mut echo.heard) {
            ring.copy_from_slice(&line[count..count + 8]);
        }
        filtered
    }

    /// The stretch of RAM, as (from, length), with every place the echo reads or may write in the next `LAG` cycles;
    /// none if ESA was written and not yet taken.
    fn echo_reach(&self) -> Option<(u16, u16)> {
        const PAIRS: u16 = 4 * ROOM as u16;
        let echo = &self.echo;
        if echo.page != self.regs[ESA] {
            return None;
        }
        let base = (echo.page as u16) << 8;
        let new_length = buffer_length(self.regs[EDL]);
        // At T31 the position has moved on, but half a pair is still to be written.
        let split = self.cycle == 31;
        let start = if split {
            echo.position.wrapping_sub(4)
        } else {
            echo.position
        };
        let length = if echo.position == 0 { new_length } else { echo.length };
        let reach = if start < 0x7800 && start + PAIRS <= length {
            (base.wrapping_add(start), PAIRS)
        } else {
            (base, new_length.max(echo.length).max(echo.position + 4))
        };
        (!split || within(reach, echo.at)).then_some(reach)
    }

    fn echo_may_write(&self) -> bool {
        self.regs[FLG] & FLG_NO_ECHO == 0 || (self.cycle >= 30 && self.echo.writes)
    }

    /// The (from, length) of the RAM the echo may write to in the next [`LAG`] cycles, if no register changes. It may
    /// wrap.
    pub fn echo_span(&self) -> (u16, u16) {
        if self.echo_may_write() {
            self.echo_reach().unwrap_or((0xF1, 0xFFFF))
        } else {
            (0, 0)
        }
    }

    /// Gives `hit` each stretch of RAM that voice `v` may read, to some effect, in the next `LAG` cycles, until it
    /// says yes.
    #[inline(always)]
    fn voice_reach(&self, v: usize, ram: &[u8; 0x10000], mut hit: impl FnMut((u16, u16)) -> bool) -> bool {
        let voice = &self.voices[v];
        let regs = &self.regs[v * 16..][..16];
        let begins = voice.starting > 0 || (self.key_on | self.starts) >> v & 1 != 0;
        // The most the pitch can be, with its two bytes taken in different cycles.
        let high = (regs[PITCHH] as u16 & 0x3F) << 8;
        let pitch = voice
            .pitch
            .max(high | regs[PITCHL] as u16)
            .max(high | voice.pitch & 0xFF) as u32;
        let bent = v > 0 && (self.bent | self.regs[PMON]) >> v & 1 != 0;
        let travel = voice.counter as u32 + voice.step as u32 + ((ROOM as u32 * pitch) << bent as u32);
        // Pairs unpacked, at most one a sample; a start takes three more.
        let pairs = (travel >> 14).min(ROOM as u32) as u16 + if begins { 3 } else { 0 };
        // A sleeping voice that unpacks nothing does look at its block's header, but nothing comes of it.
        if pairs == 0 && voice.asleep() {
            return false;
        }
        let length = ((voice.pair as u16 + pairs) / 4 + 1) * 9;
        if hit((voice.block, length)) {
            return true;
        }
        if pairs == 0 {
            return false;
        }
        if hit((voice.next, length)) {
            return true;
        }
        let mut look_up = |source| {
            let entry = entry(self.directory, source);
            hit((entry, 4))
                || hit((word(ram, entry.wrapping_add(2)), length))
                || (begins && hit((word(ram, entry), length)))
        };
        look_up(voice.source) || (voice.source != regs[SRCN] && look_up(regs[SRCN]))
    }

    /// Whether the echo may write, within a batch, what a voice reads later in it.
    fn echo_feeds_voices(&self, ram: &[u8; 0x10000]) -> bool {
        let Some(echo) = self.echo_reach() else { return true };
        (0..8).any(|v| self.voice_reach(v, ram, |stretch| overlap(stretch, echo)))
    }

    /// Whether it can't be said where the chip will read: a register was written and not yet taken, or the echo may
    /// write over the addresses of samples.
    fn unsure(&self) -> bool {
        if self.directory != self.regs[DIR] {
            return true;
        }
        let Some(echo) = self.echo_reach() else { return true };
        self.echo_may_write()
            && (0..8).any(|v| {
                let covers = |source| overlap((entry(self.directory, source), 4), echo);
                covers(self.voices[v].source) || covers(self.regs[v * 16 + SRCN])
            })
    }

    /// Whether the chip may read RAM at `addr`, and it matters, in the next [`LAG`] cycles.
    pub fn reads(&self, addr: u16, ram: &[u8; 0x10000]) -> bool {
        self.echo_reach().is_none_or(|echo| within(echo, addr))
            || self.unsure()
            || (0..8).any(|v| self.voice_reach(v, ram, |stretch| within(stretch, addr)))
    }

    /// Sets the entry of each page where [`Dsp::reads`] may be true or the echo may write to 1, the others to 0.
    /// Returns whether `reads` may be true below $200.
    pub fn mark(&self, ram: &[u8; 0x10000], pages: &mut [u8; 0x100]) -> bool {
        let echo = self.echo_reach();
        let (Some(echo), false) = (echo, self.unsure()) else {
            pages.fill(1);
            return true;
        };
        pages.fill(0);
        let mut mark = |(from, length): (u16, u16)| {
            let first = from >> 8;
            for page in first..=(first + ((from & 0xFF) + length - 1) / 0x100) {
                pages[page as usize & 0xFF] = 1;
            }
            false
        };
        mark(echo);
        for v in 0..8 {
            self.voice_reach(v, ram, &mut mark);
        }
        pages[0] | pages[1] != 0
    }
}

/// Whether `addr` is in the stretch (from, length), which may wrap.
#[inline(always)]
fn within((from, length): (u16, u16), addr: u16) -> bool {
    addr.wrapping_sub(from) < length
}

#[inline(always)]
fn overlap(a: (u16, u16), b: (u16, u16)) -> bool {
    within(a, b.0) || within(b, a.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use intact_state::{Format, Header};

    type Ram = Box<[u8; 0x10000]>;

    /// Random numbers for scripts, the same each time (a linear congruential generator).
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(0x5851_F42D_4C95_7F2D)
                .wrapping_add(0x1405_7B7E_F767_814F);
            (self.0 >> 33) as u32 % n
        }
        fn byte(&mut self) -> u8 {
            self.below(256) as u8
        }

        /// RAM with a directory at $200 whose addresses, like the echo buffer, are mostly between $400 and $13FF.
        fn ram(&mut self) -> Ram {
            let mut ram = Box::new([0; 0x10000]);
            ram.fill_with(|| self.byte());
            for at in (0x200..0x400).step_by(2) {
                put_word(&mut ram, at, 0x400 + self.below(0x1000) as i16);
            }
            // Fewer blocks that end, or voices would hardly sound.
            for at in 0x400..0x1500 {
                if self.below(4) > 0 {
                    ram[at] &= 0xFC;
                }
            }
            ram
        }

        /// A register write that a game might make, now and then one that none would.
        fn write(&mut self) -> (u8, u8) {
            let (any, few) = (self.byte(), self.byte() & self.byte());
            let one = |register: usize, value: u8| (register as u8, value);
            match self.below(24) {
                0 => (any & 0x7F, self.byte()),
                1..=3 => one(KON, few),
                4 => one(KOFF, few & 0x55),
                5 => one(FLG, if any < 32 { self.byte() } else { self.byte() & 0x3F }),
                6 => one(DIR, if any < 16 { self.byte() } else { 2 }),
                7 => one(ESA, self.below(20) as u8),
                8 => one(EDL, self.below(3) as u8),
                9 => one(PMON, few),
                10 => one(NON, few & 0x0F),
                11 => one(EON, any),
                12 => one([MVOL[0], MVOL[1], EVOL[0], EVOL[1], EFB][any as usize % 5], self.byte()),
                13 => (any & 0x70 | FIR as u8, self.byte()),
                14 => (any & 0x70 | PITCHH as u8, self.byte() & 0x1F),
                15 => (any & 0x70 | SRCN as u8, self.byte() & 0x1F),
                16 => one(ENDX, any),
                _ => (any & 0x70 | self.below(10) as u8, self.byte()),
            }
        }

        fn chip(&mut self) -> Dsp {
            let mut chip = Dsp::new();
            chip.write(FLG as u8, 0);
            chip.write(DIR as u8, 2);
            chip.write(ESA as u8, 0x10);
            for _ in 0..150 {
                let (addr, value) = self.write();
                chip.write(addr, value);
            }
            chip
        }
    }

    fn quiet_ram() -> Ram {
        Box::new([0; 0x10000])
    }

    fn write_all(chip: &mut Dsp, writes: &[(usize, u8)]) {
        writes.iter().for_each(|&(addr, value)| chip.write(addr as u8, value));
    }

    #[test]
    fn whole_samples_equal_single_cycles() {
        for seed in 0..60 {
            let mut dice = Dice(seed);
            let mut slow_ram = dice.ram();
            let mut fast_ram = slow_ram.clone();
            let mut slow = dice.chip();
            let mut fast = slow.clone();
            for step in 0..120 {
                let cycles = if dice.below(3) == 0 {
                    1 + dice.below(100)
                } else {
                    32 * (1 + dice.below(40))
                };
                let writable = dice.below(8) > 0;
                let mut left = cycles;
                while left > 0 {
                    // Never enough for a whole sample.
                    let part = (1 + dice.below(31)).min(left);
                    slow.run(part, &mut slow_ram, writable);
                    left -= part;
                }
                fast.run(cycles, &mut fast_ram, writable);
                assert!(slow.samples == fast.samples, "seed {seed}, step {step}: samples");
                assert_eq!(slow.regs, fast.regs, "seed {seed}, step {step}");
                assert_eq!(slow.cycle, fast.cycle);
                assert!(slow_ram == fast_ram, "seed {seed}, step {step}: RAM");
                assert!(fast.sane());
                slow.samples.clear();
                fast.samples.clear();
                for _ in 0..dice.below(4) {
                    let (addr, value) = dice.write();
                    slow.write(addr, value);
                    fast.write(addr, value);
                }
            }
        }
    }

    /// A chip that is caught up only when it says it must be, next to one that always is.
    #[test]
    fn lagging_makes_no_difference() {
        let mut held_back = 0;
        for seed in 0..80 {
            let mut dice = Dice(1000 + seed);
            let mut ram = dice.ram();
            let mut late_ram = ram.clone();
            let mut chip = dice.chip();
            let mut late = chip.clone();
            let mut behind = 0;
            for step in 0..1500 {
                let cycles = 1 + dice.below(60);
                if behind + cycles > LAG as u32 {
                    late.run(behind, &mut late_ram, true);
                    behind = 0;
                }
                chip.run(cycles, &mut ram, true);
                behind += cycles;

                // What the echo has written meanwhile is in its span.
                if step % 16 == 0 {
                    let span = late.echo_span();
                    let differ =
                        (0..=0xFFFF).find(|&at| ram[at as usize] != late_ram[at as usize] && !within(span, at));
                    assert_eq!(differ, None, "seed {seed}, step {step}, span {span:04X?}");
                }
                // The SPC700 writes to RAM, mostly where it may matter.
                for _ in 0..dice.below(4) {
                    let echo = chip.echo.address();
                    let voice = &chip.voices[dice.below(8) as usize];
                    let near = [
                        voice.block,
                        voice.next,
                        echo,
                        entry(chip.directory, voice.source),
                        0x400,
                        0,
                    ];
                    let addr = near[dice.below(6) as usize]
                        .wrapping_add(dice.below(100) as u16)
                        .wrapping_sub(20);
                    let mut pages = [7; 0x100];
                    let low = late.mark(&late_ram, &mut pages);
                    let reads = late.reads(addr, &late_ram);
                    assert!(pages.iter().all(|&page| page < 2));
                    if reads {
                        assert_eq!(pages[addr as usize >> 8], 1);
                        assert!(low || addr >= 0x200);
                    }
                    if within(late.echo_span(), addr) {
                        assert_eq!(pages[addr as usize >> 8], 1);
                    }
                    if reads || within(late.echo_span(), addr) {
                        late.run(behind, &mut late_ram, true);
                        behind = 0;
                    } else if behind > 0 {
                        held_back += 1;
                    }
                    let value = dice.byte();
                    ram[addr as usize] = value;
                    late_ram[addr as usize] = value;
                }
                if dice.below(12) == 0 {
                    let (addr, value) = dice.write();
                    if !late.ignores(addr, value) {
                        late.run(behind, &mut late_ram, true);
                        behind = 0;
                        late.write(addr, value);
                    }
                    chip.write(addr, value);
                }
            }
            late.run(behind, &mut late_ram, true);
            assert!(chip.samples == late.samples, "seed {seed}: samples");
            assert_eq!(chip.regs, late.regs, "seed {seed}");
            assert!(ram == late_ram, "seed {seed}: RAM");
        }
        assert!(held_back > 10_000, "only {held_back} writes were held back");
    }

    #[test]
    fn states_load_and_damaged_ones_do_no_harm() {
        const FORMAT: Format = Format::new(*b"DSPTEST\0", 1);
        let header = || Header { model: 0, game: 0 };
        let mut dice = Dice(5);
        let mut ram = dice.ram();
        let mut chip = dice.chip();
        chip.run(12_345, &mut ram, true);
        chip.samples.clear();
        let mut state = Vec::new();
        FORMAT.save(&mut state, header(), false, &chip);

        let mut copy = Dsp::new();
        FORMAT.open(&state, false).unwrap().load(&mut copy).unwrap();
        let mut copy_ram = ram.clone();
        chip.run(5_000, &mut ram, true);
        copy.run(5_000, &mut copy_ram, true);
        assert!(chip.samples == copy.samples && chip.regs == copy.regs && ram == copy_ram);

        let mut ran = 0;
        for _ in 0..3000 {
            let mut damaged = state.clone();
            for _ in 0..=dice.below(3) {
                // The values are at the end, after the list of fields.
                let at = damaged.len() - 1 - dice.below(size_of::<Dsp>() as u32) as usize;
                damaged[at] = dice.byte();
            }
            let mut other = Dsp::new();
            let loaded = FORMAT.open(&damaged, false).and_then(|state| state.load(&mut other));
            if loaded.is_ok() && other.sane() {
                ran += 1;
                let mut pages = [0; 0x100];
                for cycles in [1, 31, 480, 999] {
                    other.mark(&ram, &mut pages);
                    other.reads(0x1234, &ram);
                    other.run(cycles, &mut ram, true);
                    assert!(other.sane());
                }
            }
        }
        assert!(ran > 500, "only {ran} were sane");
    }

    #[test]
    fn rates_step_as_often_as_they_should_and_in_phase() {
        for (rate, period) in PERIODS.into_iter().enumerate().skip(1) {
            let phase = [(1, 0), (3, LATE_THREES), (5, LATE_FIVES)]
                .into_iter()
                .find(|&(odd, _)| period.is_multiple_of(odd) && (period / odd).is_power_of_two())
                .unwrap()
                .1;
            for tick in 0..TICKS {
                assert_eq!(
                    rates_due(tick) >> rate & 1 != 0,
                    tick % period == phase % period,
                    "rate {rate} at {tick}"
                );
            }
        }
        assert!((0..TICKS).all(|tick| rates_due(tick) & 1 == 0));
    }

    #[test]
    fn brr_filters_follow_fullsnes() {
        // One nibble, 1 << 4 >> 1 = 8, by each filter.
        assert_eq!(unpack(0x40, [0x10, 0], 1000, 500)[0], 8);
        assert_eq!(unpack(0x44, [0x10, 0], 1000, 500)[0], 8 + 937);
        assert_eq!(unpack(0x48, [0x10, 0], 1000, 500)[0], 8 + 1906 - 469);
        assert_eq!(unpack(0x4C, [0x10, 0], 1000, 500)[0], 8 + 1796 - 407);
        // Shifts over 12 leave the sign only.
        assert_eq!(unpack(0xC0, [0x79, 0x80], 0, 0), [0x3800, -0x3800, -0x4000, 0]);
        assert_eq!(unpack(0xD0, [0x79, 0x80], 0, 0), [0, -0x800, -0x800, 0]);
        // A loud sum turns over: $3800 + $3BFF is $73FF, which as 15 bits is negative.
        assert_eq!(unpack(0xC4, [0x70, 0], 0x3FFF, 0)[0], -0x0C01);
        // And one over 16 bits is clamped before: $7FFF is -1 in 15 bits, -$8000 is 0.
        assert_eq!(unpack(0xC8, [0x70, 0], 0x3FFF, -0x4000)[0], -1);
        assert_eq!(unpack(0xC8, [0x80, 0], -0x4000, 0x3FFF)[0], 0);
        // The weights are the exact formulas.
        for old in -0x4000..0x4000 {
            assert_eq!((old * 60) >> 6, old + (-old >> 4));
            assert_eq!((old * 122) >> 6, old * 2 + ((old * -3) >> 5));
            assert_eq!((old * 115) >> 6, old * 2 + ((old * -13) >> 6));
            assert_eq!((old * -15) >> 4, -old + (old >> 4));
            assert_eq!((old * -13) >> 4, -old + ((old * 3) >> 4));
        }
    }

    #[test]
    fn interpolating_a_batch_equals_single_samples() {
        let mut dice = Dice(9);
        for _ in 0..2000 {
            let loud = dice.below(2) == 0;
            let line: [i16; LINE] = std::array::from_fn(|_| {
                let sample = dice.below(0x8000) as i16 - 0x4000;
                if loud { sample.signum() * 0x3FFF } else { sample }
            });
            let heard = std::array::from_fn(|_| dice.below(64 << 12));
            let sounds = interpolate_all(&line, &heard);
            for (sound, at) in sounds.into_iter().zip(heard) {
                let four = line[at as usize >> 12..].first_chunk().unwrap();
                assert_eq!(sound as i32, interpolate(*four, at as u16));
            }
        }
        // Three products of -$4000 wrap (fullsnes, "Gauss").
        assert_eq!(interpolate([-0x4000; 4], 0), 0x7FF0);
    }

    /// Voice 1 with a loud sample that goes on forever, at $300.
    fn loud_voice(gain: u8) -> (Dsp, Ram) {
        let mut ram = quiet_ram();
        ram[0x204..0x208].copy_from_slice(&[0, 3, 0, 3]);
        ram[0x300] = 0xC3;
        ram[0x301..0x309].fill(0x77);
        let mut chip = Dsp::new();
        let writes = [
            (FLG, FLG_NO_ECHO),
            (DIR, 2),
            (0x10 + SRCN, 1),
            (0x10 + PITCHH, 0x10),
            (0x10 + GAIN, gain),
        ];
        write_all(&mut chip, &writes);
        // To T0.
        chip.run(30, &mut ram, true);
        (chip, ram)
    }

    #[test]
    fn a_start_takes_five_samples() {
        for whole in [true, false] {
            let (mut chip, mut ram) = loud_voice(0x7F);
            chip.write(KON as u8, 2);
            let mut sample = |chip: &mut Dsp| {
                if !whole {
                    chip.run(7, &mut ram, true);
                }
                chip.run(if whole { 32 } else { 25 }, &mut ram, true);
                [ENVX, OUTX].map(|register| chip.read((0x10 + register) as u8))
            };
            // The second T31 after power-on polls: the one at the end of this sample.
            sample(&mut chip);
            // The sample that starts it, five with nothing, and in the next it is heard.
            for i in 0..6 {
                assert_eq!(sample(&mut chip), [0, 0], "sample {i}");
            }
            let heard = sample(&mut chip);
            assert_eq!(heard[0], 0x7F);
            assert!(heard[1] > 0x30);
            // Three pairs of the block were unpacked in the start; the fourth ends it, four samples on.
            assert_eq!(chip.read(ENDX as u8), 0);
            sample(&mut chip);
            assert_eq!(chip.read(ENDX as u8), 0);
            (0..6).for_each(|_| _ = sample(&mut chip));
            assert_eq!(chip.read(ENDX as u8), 2);
            chip.write(ENDX as u8, 0xFF);
            assert_eq!(chip.read(ENDX as u8), 0);

            // KOFF: down by 8 a sample, after the next poll.
            chip.write(KOFF as u8, 2);
            let levels: Vec<u8> = (0..6).map(|_| sample(&mut chip)[0]).collect();
            assert!(levels.windows(2).all(|pair| pair[0] >= pair[1]) && levels[5] < 0x7F && levels[5] >= 0x7C);
        }
    }

    #[test]
    fn a_block_without_loop_silences_the_voice() {
        let (mut chip, mut ram) = loud_voice(0x7F);
        ram[0x300] = 0xC1;
        chip.write(KON as u8, 2);
        chip.run(32 * 40, &mut ram, true);
        assert_eq!(chip.read((0x10 + ENVX) as u8), 0);
        assert_eq!(chip.read(ENDX as u8), 2);
    }

    #[test]
    fn envelope_corners() {
        let shape = |adsr1, adsr2, gain| Shape { adsr1, adsr2, gain };
        let step = |phase, level, target, shape, due| {
            let mut envelope = Envelope { phase, level, target };
            envelope.step(shape, due);
            (envelope.phase, envelope.level, envelope.target)
        };
        use Phase::*;
        // Attack: 32 a step, 1024 at the top rate; over $7FF it is Decay's turn, even if the rate isn't due.
        assert_eq!(step(Attack, 0, 0, shape(0x80, 0, 0), !0), (Attack, 32, 32));
        assert_eq!(step(Attack, 0x3FF, 0, shape(0x8F, 0, 0), !0), (Attack, 0x7FF, 0x7FF));
        assert_eq!(step(Attack, 0x7E0, 0, shape(0x8E, 0, 0), 0), (Decay, 0x7E0, 0x800));
        // Decay: down by 1/256 and one more, to Sustain at the boundary.
        assert_eq!(step(Decay, 0x700, 0, shape(0x80, 0xBF, 0), !0), (Decay, 0x6F9, 0x6F9));
        assert_eq!(step(Decay, 0x700, 0, shape(0x80, 0xDF, 0), !0), (Sustain, 0x6F9, 0x6F9));
        assert_eq!(step(Sustain, 0, 5, shape(0x80, 0x1F, 0), !0), (Sustain, 0, 0));
        // GAIN: the level itself, down, and the bend by the last target.
        assert_eq!(step(Sustain, 0x123, 0, shape(0, 0, 0x7F), !0), (Sustain, 0x7F0, 0x7F0));
        assert_eq!(step(Sustain, 16, 0, shape(0, 0, 0x9F), !0), (Sustain, 0, -16));
        assert_eq!(
            step(Sustain, 0x700, 0x5FF, shape(0, 0, 0xFF), !0),
            (Sustain, 0x720, 0x720)
        );
        assert_eq!(
            step(Sustain, 0x100, 0x600, shape(0, 0, 0xFF), !0),
            (Sustain, 0x108, 0x108)
        );
        assert_eq!(step(Sustain, 0, -16, shape(0, 0, 0xFF), !0), (Sustain, 8, 8));
        // GAIN's own top bits stand in for the sustain level.
        assert_eq!(step(Decay, 0, 0, shape(0, 0xE0, 0x20), !0), (Decay, 0x200, 0x200));
        assert_eq!(step(Decay, 0, 0, shape(0, 0xE0, 0x10), !0), (Decay, 0x100, 0x100));
        assert_eq!(step(Decay, 0, 0, shape(0, 0xE0, 0x0F), !0), (Sustain, 0xF0, 0xF0));
        // Release goes down by 8 whatever the registers say.
        assert_eq!(step(Release, 12, 7, shape(0x8F, 0, 0), 0), (Release, 4, 7));
        assert_eq!(step(Release, 4, 7, shape(0x8F, 0, 0), 0), (Release, 0, 7));
    }

    #[test]
    fn noise_shifts_at_its_rate() {
        let mut chip = Dsp::new();
        let mut ram = quiet_ram();
        chip.write(FLG as u8, 0x3F);
        chip.run(30, &mut ram, true);
        assert_eq!(chip.noise, 0x2000);
        chip.run(32 * 13, &mut ram, true);
        // The one bit has come down, and from the lowest two places it goes in again at the top.
        assert_eq!(chip.noise, 0x4001);
        chip.run(32, &mut ram, true);
        assert_eq!(chip.noise, 0x6000);
    }

    #[test]
    fn the_echo_is_heard_and_goes_back() {
        for cycles in [32, 1] {
            let mut chip = Dsp::new();
            let mut ram = quiet_ram();
            let writes = [
                (FLG, 0),
                (ESA, 0x40),
                (0x70 + FIR, 0x7F),
                (EVOL[0], 0x40),
                (EVOL[1], 0xC0),
                (EFB, 0x40),
            ];
            write_all(&mut chip, &writes);
            // The first sample after power-on still uses the buffer at 0.
            chip.run(30, &mut ram, true);
            chip.samples.clear();
            put_word(&mut ram, 0x4000, 0x4000);
            put_word(&mut ram, 0x4002, 0x4000);
            let mut sample = |chip: &mut Dsp| (0..32 / cycles).for_each(|_| chip.run(cycles, &mut ram, true));
            // EDL 0: the same four bytes each time. $4000 / 2 * $7F / 64 = 16256, and half of it goes out and back.
            sample(&mut chip);
            assert_eq!(chip.samples, [8128, -8128]);
            sample(&mut chip);
            assert_eq!(chip.samples[2..], [4032, -4032]);
            // Not written any more: what came back last stays.
            chip.write(FLG as u8, FLG_NO_ECHO);
            sample(&mut chip);
            sample(&mut chip);
            assert_eq!(chip.samples[4..6], chip.samples[6..8]);
            assert_eq!(word(&ram, 0x4000), 4032);
        }
    }

    #[test]
    fn a_write_just_before_the_chips_own_takes_its_place() {
        let (mut chip, mut ram) = loud_voice(0x7F);
        chip.write(KON as u8, 2);
        chip.run(32 * 20, &mut ram, true);
        // Voice 1's OUTX is latched at T5 and written at T7; its ENVX at T6 and T8.
        chip.run(6, &mut ram, true);
        chip.write(0x79, 0x55);
        chip.run(1, &mut ram, true);
        chip.write(0x78, 0x66);
        chip.run(2, &mut ram, true);
        assert_eq!([chip.read(0x19), chip.read(0x18)], [0x55, 0x66]);
        assert!(Dsp::writes(0x18) && Dsp::writes(0xF9) && Dsp::writes(0x7C) && !Dsp::writes(0x6C));
        assert!(chip.ignores(0x99, 0) && !chip.ignores(0x19, 0x55) && !chip.ignores(0x4C, 2) && chip.ignores(0x5D, 2));
    }
}
