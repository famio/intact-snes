//! The SPC7110's decompressor.
//!
//! neviksti worked out the format; the facts here are after fullsnes. It is an adaptive binary arithmetic coder, fed
//! with bytes or with pixels that are guessed from their neighbours.

/// Bytes unpacked at a time: a tile of 4 bits a pixel.
const BLOCK: usize = 32;

/// Every context's state: the unlikely part's size, then the next state after an unlikely and after a likely bit.
const STATES: [(u8, u8, u8); 53] = [
    (90, 1, 1),
    (37, 6, 2),
    (17, 8, 3),
    (8, 10, 4),
    (3, 12, 5),
    (1, 15, 5),
    (90, 7, 7),
    (63, 19, 8),
    (44, 21, 9),
    (32, 22, 10),
    (23, 23, 11),
    (17, 25, 12),
    (12, 26, 13),
    (9, 28, 14),
    (7, 29, 15),
    (5, 31, 16),
    (4, 32, 17),
    (3, 34, 18),
    (2, 35, 5),
    (90, 20, 20),
    (72, 39, 21),
    (58, 40, 22),
    (46, 42, 23),
    (38, 44, 24),
    (31, 45, 25),
    (25, 46, 26),
    (21, 25, 27),
    (17, 26, 28),
    (14, 26, 29),
    (11, 27, 30),
    (9, 28, 31),
    (8, 29, 32),
    (7, 30, 33),
    (5, 31, 34),
    (4, 33, 35),
    (4, 33, 36),
    (3, 34, 37),
    (2, 35, 38),
    (2, 36, 5),
    (88, 39, 40),
    (77, 47, 41),
    (67, 48, 42),
    (59, 49, 43),
    (52, 50, 44),
    (46, 51, 45),
    (41, 44, 46),
    (37, 45, 24),
    (86, 47, 48),
    (79, 47, 49),
    (71, 48, 50),
    (65, 49, 51),
    (60, 50, 52),
    (55, 51, 43),
];

/// A state and a likely bit in one byte: the state's number * 2 + the bit.
type Guess = u8;

/// `STATES` by guess.
#[derive(Clone, Copy)]
struct Step {
    unlikely_size: u8,
    unlikely: Guess,
    likely: Guess,
}

/// Longer than the 106 guesses there are, so that a masked index is always inside.
const STEPS: [Step; 128] = {
    let mut steps = [Step {
        unlikely_size: 1,
        unlikely: 0,
        likely: 0,
    }; 128];
    let mut guess = 0;
    while guess < STATES.len() * 2 {
        let (unlikely_size, unlikely, likely) = STATES[guess / 2];
        let bit = (guess % 2) as u8;
        // Where the odds are nearly even, a miss turns the guess round.
        let after_miss = if unlikely_size > 80 { bit ^ 1 } else { bit };
        steps[guess] = Step {
            unlikely_size,
            unlikely: unlikely * 2 + after_miss,
            likely: likely * 2 + bit,
        };
        guess += 1;
    }
    steps
};

/// The arithmetic decoder.
#[derive(Clone)]
struct Coder {
    /// The address of the next byte to fetch.
    at: u32,
    /// How many code values are possible: 128 to 256 between decisions.
    range: u32,
    /// The code value in the top 8 bits, and below it the bits that come next.
    code: u32,
    /// How many of those there are.
    held: u32,
    guesses: [Guess; 32],
}

impl Coder {
    #[inline(always)]
    fn bit(&mut self, data: &dyn Fn(u32) -> u8, context: usize) -> usize {
        let guess = &mut self.guesses[context & 31];
        let step = STEPS[usize::from(*guess & 127)];
        let mut bit = usize::from(*guess & 1);

        let unlikely_size = u32::from(step.unlikely_size);
        let likely_size = self.range - unlikely_size;
        if self.code >> 24 < likely_size {
            self.range = likely_size;
            if likely_size >= 128 {
                return bit;
            }
            *guess = step.likely;
        } else {
            self.code -= likely_size << 24;
            self.range = unlikely_size;
            *guess = step.unlikely;
            bit ^= 1;
        }

        // Double the range until it is 128 or more. It is 1 or more here, so that is 7 times at most.
        let doublings = (self.range | 1).leading_zeros().saturating_sub(24);
        if self.held < doublings {
            self.code |= u32::from(data(self.at)) << (16 - self.held);
            self.at = self.at.wrapping_add(1);
            self.held += 8;
        }
        self.range <<= doublings;
        self.code <<= doublings;
        self.held -= doublings;
        bit
    }
}

/// The 16 pixel values, a nibble each, the last used in the lowest. With 2 bits a pixel the upper 12 stay put.
#[derive(Clone, Copy)]
struct Recent(u64);

impl Recent {
    const IN_ORDER: Self = Self(0xFEDC_BA98_7654_3210);
    const ONES: u64 = 0x1111_1111_1111_1111;

    #[inline(always)]
    fn with_first(self, value: u64) -> Self {
        if self.0 & 0xF == value {
            return self;
        }
        // The nibble that holds the value is the lowest that becomes 0.
        let differs = self.0 ^ (value * Self::ONES);
        let zeros = differs.wrapping_sub(Self::ONES) & !differs & (Self::ONES << 3);
        let place = zeros.trailing_zeros() & 0x3C;
        let before = self.0 & !(u64::MAX << place);
        let after = self.0 & (u64::MAX << place << 4);
        Self(after | before << 4 | value)
    }

    #[inline(always)]
    fn at(self, place: usize) -> u64 {
        self.0 >> (place * 4) & 0xF
    }
}

/// Which of three neighbours are the same.
#[inline(always)]
fn alikeness(a: u64, b: u64, c: u64) -> usize {
    match (a == b, b == c, a == c) {
        (true, true, _) => 0,
        (true, ..) => 1,
        (_, true, _) => 2,
        (.., true) => 3,
        _ => 4,
    }
}

/// Unpacks one stream, a byte at a time.
#[derive(Clone)]
pub struct Unpacker {
    coder: Coder,
    mode: u8,
    /// The last 16 pixels, a nibble each and the newest in the lowest. In mode 0 the last two bytes.
    past: u64,
    recent: Recent,
    /// Bytes unpacked ahead, and how many of them have been given.
    block: [u8; BLOCK],
    given: u8,
}

impl Unpacker {
    /// Starts on the stream at an address of the data ROM. Mode 0 unpacks bytes, 1 pixels of 2 bits and 2 (or 3)
    /// pixels of 4 bits.
    pub fn new(data: &dyn Fn(u32) -> u8, mode: u8, at: u32) -> Self {
        let code = u32::from(data(at)) << 24;
        let coder = Coder {
            at: at.wrapping_add(1),
            range: 256,
            code,
            held: 0,
            guesses: [0; 32],
        };
        Self {
            coder,
            mode,
            past: 0,
            recent: Recent::IN_ORDER,
            block: [0; BLOCK],
            given: BLOCK as u8,
        }
    }

    /// The next unpacked byte.
    #[inline]
    pub fn next(&mut self, data: &dyn Fn(u32) -> u8) -> u8 {
        if usize::from(self.given) >= BLOCK {
            match self.mode {
                0 => self.unpack_bytes(data),
                1 => self.unpack_two_bits(data),
                _ => self.unpack_four_bits(data),
            }
            self.given = 0;
        }
        let byte = self.block[usize::from(self.given) % BLOCK];
        self.given += 1;
        byte
    }

    fn unpack_bytes(&mut self, data: &dyn Fn(u32) -> u8) {
        for byte in &mut self.block {
            // The high nibble, then the low one, each with contexts of its own: a 1 and the nibble's bits so far.
            for half in [0, 16] {
                let mut nibble = 1;
                for _ in 0..4 {
                    nibble = nibble << 1 | self.coder.bit(data, half | nibble);
                }
                // What is coded is the change from the byte two before.
                let changed = nibble as u64 & 0xF;
                self.past = self.past << 4 | (self.past >> 12 & 0xF ^ changed);
            }
            *byte = self.past as u8;
        }
    }

    fn unpack_two_bits(&mut self, data: &dyn Fn(u32) -> u8) {
        for row in self.block.as_chunks_mut::<2>().0 {
            for _ in 0..8 {
                let (alike, order) = guess_pixel(self.past >> 4 & 0xF, self.past, &mut self.recent);
                let high = self.coder.bit(data, alike);
                let low = self.coder.bit(data, 8 + alike * 2 + high);
                self.past = self.past << 4 | order.at(high * 2 + low);
            }
            *row = [plane(self.past, 1), plane(self.past, 0)];
        }
    }

    fn unpack_four_bits(&mut self, data: &dyn Fn(u32) -> u8) {
        let (upper, lower) = self.block.split_at_mut(BLOCK / 2);
        for (upper, lower) in upper
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(lower.as_chunks_mut::<2>().0)
        {
            for _ in 0..8 {
                let (alike, order) = guess_pixel(self.past & 0xF, self.past, &mut self.recent);
                // The neighbours matter while the bits before are 0, or for the third bit only the first of them.
                let coder = &mut self.coder;
                let first = coder.bit(data, 0);
                let second = coder.bit(data, 1 + first);
                let third = coder.bit(
                    data,
                    if first == 0 {
                        3 + alike * 2 + second
                    } else {
                        13 + second
                    },
                );
                let top = first * 2 + second;
                let fourth = coder.bit(data, if top == 0 { 15 + alike * 2 } else { 23 + top * 2 } + third);
                self.past = self.past << 4 | order.at(top * 4 + third * 2 + fourth);
            }
            *upper = [plane(self.past, 3), plane(self.past, 2)];
            *lower = [plane(self.past, 1), plane(self.past, 0)];
        }
    }
}

/// How alike the neighbours of the next pixel are, and the values it may have, the likeliest first.
#[inline(always)]
fn guess_pixel(a: u64, past: u64, recent: &mut Recent) -> (usize, Recent) {
    let b = past >> 28 & 0xF;
    let c = past >> 32 & 0xF;
    *recent = recent.with_first(a);
    let alike = alikeness(a, b, c);
    let order = if alike == 0 {
        *recent
    } else {
        recent.with_first(c).with_first(b).with_first(a)
    };
    (alike, order)
}

/// One bit of each of the last eight pixels, the oldest in bit 7.
#[inline(always)]
fn plane(past: u64, bit: u32) -> u8 {
    let mut bits = (past >> bit) as u32 & 0x1111_1111;
    bits = (bits | bits >> 3) & 0x0303_0303;
    bits = (bits | bits >> 6) & 0x000F_000F;
    (bits | bits >> 12) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashMap};

    /// Packs bytes, plainly and by the book: a context is named by what it depends on.
    struct Packer {
        /// State and likely bit by context.
        contexts: HashMap<Vec<usize>, (usize, usize)>,
        seen: BTreeSet<usize>,
        /// The lowest code value of what is coded so far, in bits, of which the last 8 are still moving.
        low: Vec<u32>,
        range: u32,
    }

    impl Packer {
        fn new() -> Self {
            Self {
                contexts: HashMap::new(),
                seen: BTreeSet::new(),
                low: vec![0; 8],
                range: 256,
            }
        }

        fn put(&mut self, context: &[usize], bit: usize) {
            let (state, likely) = self.contexts.entry(context.to_vec()).or_default();
            self.seen.insert(*state);
            let (size, unlikely, after_likely) = STATES[*state];
            let size = u32::from(size);
            let mut raise = 0;
            if bit == *likely {
                self.range -= size;
                if self.range < 128 {
                    *state = after_likely.into();
                }
            } else {
                raise = self.range - size;
                self.range = size;
                *state = unlikely.into();
                if size > 80 {
                    *likely ^= 1;
                }
            }
            // Long addition, from the last bit up.
            for place in self.low.iter_mut().rev() {
                if raise == 0 {
                    break;
                }
                raise += *place;
                *place = raise & 1;
                raise >>= 1;
            }
            while self.range < 128 {
                self.range *= 2;
                self.low.push(0);
            }
        }

        fn number(&mut self, bits: usize, value: usize, context: impl Fn(&[usize]) -> Vec<usize>) {
            let mut so_far = Vec::new();
            for n in (0..bits).rev() {
                let bit = value >> n & 1;
                self.put(&context(&so_far), bit);
                so_far.push(bit);
            }
        }

        fn stream(&self) -> Vec<u8> {
            self.low
                .chunks(8)
                .map(|byte| byte.iter().enumerate().map(|(n, bit)| (bit << (7 - n)) as u8).sum())
                .collect()
        }
    }

    fn pack(mode: u8, data: &[u8]) -> (Vec<u8>, BTreeSet<usize>) {
        let mut packer = Packer::new();
        if mode == 0 {
            for (n, byte) in data.iter().enumerate() {
                let coded = usize::from(byte ^ if n < 2 { 0 } else { data[n - 2] });
                for (half, nibble) in [coded >> 4, coded & 15].into_iter().enumerate() {
                    packer.number(4, nibble, |so_far| [&[half], so_far].concat());
                }
            }
            return (packer.stream(), packer.seen);
        }

        let mut pixels = Vec::new();
        let depth = usize::from(mode) * 2;
        for tile in data.chunks(depth * 8) {
            for row in 0..8 {
                for x in (0..8).rev() {
                    let bit = |at: usize| usize::from(tile[at] >> x & 1);
                    let halves = [row * 2, row * 2 + 16];
                    pixels.push(
                        halves[..depth / 2]
                            .iter()
                            .fold(0, |p, &at| p << 2 | bit(at) << 1 | bit(at + 1)),
                    );
                }
            }
        }
        let mut list: Vec<usize> = (0..1 << depth).collect();
        let to_front = |list: &mut Vec<usize>, value| {
            list.retain(|&other| other != value);
            list.insert(0, value);
        };
        for (n, pixel) in pixels.iter().enumerate() {
            let ago = |back: usize| if back <= n { pixels[n - back] } else { 0 };
            let (a, b, c) = (ago(if mode == 1 { 2 } else { 1 }), ago(8), ago(9));
            let alike = match BTreeSet::from([a, b, c]).len() {
                1 => 0,
                3 => 4,
                _ if a == b => 1,
                _ if b == c => 2,
                _ => 3,
            };
            to_front(&mut list, a);
            let mut order = list.clone();
            [c, b, a].into_iter().for_each(|value| to_front(&mut order, value));
            let place = order.iter().position(|value| value == pixel).unwrap();
            packer.number(depth, place, |so_far| {
                let near = mode == 1 || so_far.len() >= 2 && so_far[..so_far.len() - 1].iter().all(|&bit| bit == 0);
                match so_far {
                    // The third decision looks at the neighbours whenever the first bit was 0.
                    _ if near => [&[so_far.len(), alike], so_far].concat(),
                    [1, second] => vec![2, 9, *second],
                    _ => [&[so_far.len(), 9], so_far].concat(),
                }
            });
        }
        (packer.stream(), packer.seen)
    }

    struct Random(u32);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 >> 8
        }
    }

    /// Stretches of blank, of patterns, and of noise from thin to thick.
    fn mixed_data() -> Vec<u8> {
        let mut random = Random(0x1234_5678);
        // A blank start takes the first states all the way down.
        let mut data = vec![0; 0x400];
        for stretch in 0..280 {
            let fill = [0, 0xFF, 0x0F, 0x55][stretch / 7 % 4];
            let rarity = [1, 2, 3, 5, 12, 50, 1000][stretch * 5 % 7];
            for _ in 0..256 {
                let noise = if random.next().is_multiple_of(rarity) {
                    1 << (random.next() % 8)
                } else {
                    0
                };
                data.push(fill ^ noise);
            }
        }
        data
    }

    fn unpack(rom: &[u8], mode: u8, at: u32, count: usize) -> Vec<u8> {
        let data = |at: u32| rom.get(at as usize).copied().unwrap_or(0);
        let mut unpacker = Unpacker::new(&data, mode, at);
        (0..count).map(|_| unpacker.next(&data)).collect()
    }

    #[test]
    fn round_trips_in_every_mode_through_every_state() {
        // The first few states come only while a context is new, so there are many short streams too.
        let mut random = Random(0x0BAD_CAFE);
        let short = (0..200).map(|n| {
            (0..256)
                .map(|_| (random.next() & random.next() >> (n % 4)) as u8)
                .collect()
        });
        let all: Vec<Vec<u8>> = [mixed_data()].into_iter().chain(short).collect();
        for mode in 0..3 {
            let mut seen = BTreeSet::new();
            for data in &all {
                let (packed, states) = pack(mode, data);
                assert!(unpack(&packed, mode, 0, data.len()) == *data, "mode {mode}");
                seen.extend(states);
            }
            assert!(seen.iter().copied().eq(0..53), "mode {mode} saw only {seen:?}");
        }
    }

    #[test]
    fn mode_3_is_mode_2() {
        let rom: Vec<u8> = (0..=255).map(|n: u8| n.wrapping_mul(73) ^ 0x5A).collect();
        assert_eq!(unpack(&rom, 3, 9, 1000), unpack(&rom, 2, 9, 1000));
    }

    #[test]
    fn addresses_wrap() {
        let packed = pack(1, &mixed_data()[..0x1000]).0;
        let data = |at: u32| packed.get(at.wrapping_add(2) as usize).copied().unwrap_or(0);
        let mut unpacker = Unpacker::new(&data, 1, u32::MAX - 1);
        assert!(mixed_data()[..0x1000].iter().all(|&byte| byte == unpacker.next(&data)));
    }

    #[test]
    fn a_clone_goes_on_by_itself() {
        let data = |at: u32| (at.wrapping_mul(0x9E37_79B1) >> 24) as u8;
        let mut one = Unpacker::new(&data, 2, 0);
        (0..45).for_each(|_| _ = one.next(&data));
        let mut two = one.clone();
        let rest: Vec<u8> = (0..500).map(|_| one.next(&data)).collect();
        assert!(rest.iter().all(|&byte| byte == two.next(&data)));
    }

    /// The hashes were taken once the results agreed with another implementation's.
    #[test]
    fn a_fixed_stream_unpacks_as_ever() {
        let mut random = Random(0xC0FF_EE11);
        let rom: Vec<u8> = (0..0x4000).map(|_| random.next() as u8).collect();
        for (mode, expected) in [
            (0, 0x923B_E8F2_DC23_A8F5),
            (1, 0x3709_ABEE_C324_880D),
            (2, 0x962B_9AE1_95B8_A2BC),
        ] {
            let hash = unpack(&rom, mode, 0, 0x4000)
                .iter()
                .fold(0xCBF2_9CE4_8422_2325_u64, |hash, &byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3)
                });
            assert_eq!(hash, expected, "mode {mode}: {hash:#018X}");
        }
    }
}
