//! The S-DD1's decompressor.
//!
//! Andreas Naive worked out and documented the format; the facts here are after fullsnes. Bits of a picture are
//! guessed from earlier ones of the same bitplane, and the stream only says for how long the guesses are right.

/// Bytes unpacked at a time: a tile's rows of one pair of planes.
const BLOCK: usize = 16;

/// How a guess goes on: number, order of its runs, then the next state after a full run and after one cut short.
/// The state's number is its place.
const STATES: [(u8, u8, u8); 33] = [
    (0, 25, 25),
    (0, 2, 1),
    (0, 3, 1),
    (0, 4, 2),
    (0, 5, 3),
    (1, 6, 4),
    (1, 7, 5),
    (1, 8, 6),
    (1, 9, 7),
    (2, 10, 8),
    (2, 11, 9),
    (2, 12, 10),
    (2, 13, 11),
    (3, 14, 12),
    (3, 15, 13),
    (3, 16, 14),
    (3, 17, 15),
    (4, 18, 16),
    (4, 19, 17),
    (5, 20, 18),
    (5, 21, 19),
    (6, 22, 20),
    (6, 23, 21),
    (7, 24, 22),
    (7, 24, 23),
    (0, 26, 1),
    (1, 27, 2),
    (2, 28, 4),
    (3, 29, 8),
    (4, 30, 12),
    (5, 31, 16),
    (6, 32, 18),
    (7, 24, 22),
];

/// A state and a likely bit in one byte: the state's number * 2 + the bit.
type Guess = u8;

/// `STATES` by guess.
#[derive(Clone, Copy)]
struct Step {
    order: u8,
    /// The next guess after a run cut short, and after a full one.
    next: [Guess; 2],
}

/// Longer than the 66 guesses there are, so that a masked index is always inside.
const STEPS: [Step; 128] = {
    let mut steps = [Step { order: 0, next: [0; 2] }; 128];
    let mut guess = 0;
    while guess < STATES.len() * 2 {
        let (order, full, cut) = STATES[guess / 2];
        let likely = (guess % 2) as u8;
        // A guess that fails in the first two states was the wrong way round.
        let after_cut = if guess / 2 < 2 { likely ^ 1 } else { likely };
        steps[guess] = Step {
            order,
            next: [cut * 2 + after_cut, full * 2 + likely],
        };
        guess += 1;
    }
    steps
};

fn rom_at(rom: &[u8], offset: u32) -> u8 {
    match rom.get(offset as usize) {
        Some(&byte) => byte,
        None if rom.is_empty() => 0,
        None => rom[crate::cart::rom_offset(rom.len(), offset) as usize],
    }
}

/// Which of a plane's earlier bits guess the next, by bits 5-4 of the first byte. Bit 0 of a history is the last bit,
/// bit 8 the one nine ago.
#[inline(always)]
fn context<const PICK: u8>(history: u32) -> usize {
    let picked = match PICK {
        // 1, 7, 8 and 9 ago.
        0 => history >> 5 & 0b1110 | history & 1,
        // 1, 8 and 9.
        1 => history >> 6 & 0b110 | history & 1,
        // 1, 7 and 8.
        2 => history >> 5 & 0b110 | history & 1,
        // 1, 2, 8 and 9.
        _ => history >> 5 & 0b1100 | history & 0b11,
    };
    picked as usize
}

/// The odd planes have contexts of their own.
const ODD: usize = 16;

/// The compressed stream, and what has been learnt from it.
#[derive(Clone, Copy, Debug)]
struct Coder {
    /// The ROM offset of the next byte to fetch.
    at: u32,
    /// Bits fetched and not used yet, from the top down, and how many.
    bits: u64,
    held: u32,
    /// Each order's open run: likely bits left * 2, + 1 if an unlikely one ends it. 0 if none is open.
    runs: [u32; 8],
    /// By context; those of the odd planes are the upper half.
    guesses: [Guess; 32],
}

impl Coder {
    #[inline(always)]
    fn bit(&mut self, rom: &[u8], context: usize) -> u32 {
        let guess = &mut self.guesses[context & 31];
        let step = STEPS[usize::from(*guess & 127)];
        let likely = u32::from(*guess & 1);
        let run = &mut self.runs[usize::from(step.order & 7)];
        if *run > 2 {
            *run -= 2;
            return likely;
        }

        if *run == 0 {
            if self.held < 8 {
                (self.at, self.bits, self.held) = fetch(rom, self.at, self.bits, self.held);
            }
            // At most 8 bits. In a cut run each 0 after the first bit counts, with a weight that doubles.
            let zeros = !(self.bits >> 55) as u8;
            let count = u32::from(zeros.reverse_bits()) & ((1 << step.order) - 1);
            let cut = self.bits >> 63 != 0;
            *run = if cut { count * 2 + 1 } else { 2 << step.order };
            let used = if cut { 1 + u32::from(step.order) } else { 1 };
            self.bits <<= used;
            self.held -= used;
            if *run > 2 {
                *run -= 2;
                return likely;
            }
        }
        // The run ends: 1 is the unlikely bit, 2 a full run's last likely one.
        let unlikely = *run & 1;
        *run = 0;
        *guess = step.next[1 - unlikely as usize];
        likely ^ unlikely
    }

    /// For an even and an odd plane with steady histories: takes `BITS` more of the same bits for each, up to `most`
    /// times, and returns how many times it was. That goes on for as long as the guesses are of the same bits too, and
    /// the runs are open and don't end: then nothing changes but the runs' lengths.
    #[inline(always)]
    fn repeats<const PICK: u8, const BITS: u32>(&mut self, even: u32, odd: u32, most: usize) -> usize {
        let even_guess = self.guesses[context::<PICK>(even)];
        let odd_guess = self.guesses[context::<PICK>(odd) | ODD];
        if u32::from(even_guess & 1) != even & 1 || u32::from(odd_guess & 1) != odd & 1 {
            return 0;
        }
        let even_order = usize::from(STEPS[usize::from(even_guess & 127)].order & 7);
        let odd_order = usize::from(STEPS[usize::from(odd_guess & 127)].order & 7);
        // The run's last bit changes its context's state, so it is left.
        let spare = |run: u32| run.saturating_sub(1) / (BITS * 2);
        if even_order == odd_order {
            let times = (spare(self.runs[even_order]) / 2).min(most as u32);
            self.runs[even_order] -= times * BITS * 4;
            times as usize
        } else {
            let times = spare(self.runs[even_order])
                .min(spare(self.runs[odd_order]))
                .min(most as u32);
            self.runs[even_order] -= times * BITS * 2;
            self.runs[odd_order] -= times * BITS * 2;
            times as usize
        }
    }
}

/// Whether the last nine bits are the same.
#[inline(always)]
fn is_steady(history: u32) -> bool {
    matches!(history & 0x1FF, 0 | 0x1FF)
}

/// Tops up the bits in hand, to over 56.
#[inline(never)]
fn fetch(rom: &[u8], mut at: u32, mut bits: u64, mut held: u32) -> (u32, u64, u32) {
    while held <= 56 {
        bits |= u64::from(rom_at(rom, at)) << (56 - held);
        held += 8;
        at = at.wrapping_add(1);
    }
    (at, bits, held)
}

/// Unpacks one stream, a byte at a time.
#[derive(Clone, Debug)]
pub struct Unpacker {
    coder: Coder,
    /// Which earlier bits guess the next, 0 to 3.
    pick: u8,
    /// The last bits of each plane, the newest in bit 0.
    histories: [u32; 8],
    /// How many bitplanes the picture has; 0 for plain bytes.
    planes: u8,
    /// The even one of the pair of planes that comes next.
    plane: u8,
    /// Bytes unpacked ahead, and how many of them have been given.
    block: [u8; BLOCK],
    given: u8,
}

impl Unpacker {
    /// Starts on the stream at a ROM offset.
    pub fn new(rom: &[u8], at: u32) -> Self {
        let first = rom_at(rom, at);
        let planes = match first >> 6 {
            0 => 2,
            1 => 8,
            2 => 4,
            _ => 0,
        };
        // The stream begins in the lower half of the same byte.
        let bits = u64::from(first) << 60;
        let coder = Coder {
            at: at.wrapping_add(1),
            bits,
            held: 4,
            runs: [0; 8],
            guesses: [0; 32],
        };
        Self {
            coder,
            pick: first >> 4 & 3,
            histories: [0; 8],
            planes,
            plane: 0,
            block: [0; BLOCK],
            given: BLOCK as u8,
        }
    }

    /// The next unpacked byte.
    #[inline]
    pub fn next(&mut self, rom: &[u8]) -> u8 {
        if usize::from(self.given) >= BLOCK {
            match self.pick {
                0 => self.unpack::<0>(rom),
                1 => self.unpack::<1>(rom),
                2 => self.unpack::<2>(rom),
                _ => self.unpack::<3>(rom),
            }
            self.given = 0;
        }
        let byte = self.block[usize::from(self.given) % BLOCK];
        self.given += 1;
        byte
    }

    fn unpack<const PICK: u8>(&mut self, rom: &[u8]) {
        if self.planes == 0 {
            self.unpack_bytes::<PICK>(rom);
        } else {
            self.unpack_planes::<PICK>(rom);
        }
    }

    /// Eight rows of eight pixels, of two planes.
    fn unpack_planes<const PICK: u8>(&mut self, rom: &[u8]) {
        let mut coder = self.coder;
        let plane = usize::from(self.plane & 6);
        let (mut even, mut odd) = (self.histories[plane], self.histories[plane + 1]);
        let rows = self.block.as_chunks_mut::<2>().0;
        let mut done = 0;
        while done < rows.len() {
            if is_steady(even) && is_steady(odd) {
                let same = coder.repeats::<PICK, 8>(even, odd, rows.len() - done);
                if same > 0 {
                    rows[done..done + same].fill([even as u8, odd as u8]);
                    done += same;
                    continue;
                }
            }
            for _ in 0..8 {
                even = even << 1 | coder.bit(rom, context::<PICK>(even));
                odd = odd << 1 | coder.bit(rom, context::<PICK>(odd) | ODD);
            }
            rows[done] = [even as u8, odd as u8];
            done += 1;
        }
        self.histories[plane] = even;
        self.histories[plane + 1] = odd;
        self.coder = coder;
        self.plane = if self.plane + 2 < self.planes {
            self.plane + 2
        } else {
            0
        };
    }

    /// Bytes that aren't a picture: each bit has a history of its own, and bit 0 comes first.
    fn unpack_bytes<const PICK: u8>(&mut self, rom: &[u8]) {
        let mut coder = self.coder;
        let mut histories = self.histories;
        let mut done = 0;
        while done < BLOCK {
            // All planes alike is the one case worth a look ahead: a stretch of $00 or $FF. Two planes stand for all.
            if is_steady(histories[0]) && histories.iter().all(|history| (history ^ histories[0]) & 0x1FF == 0) {
                let same = coder.repeats::<PICK, 4>(histories[0], histories[1], BLOCK - done);
                if same > 0 {
                    self.block[done..done + same].fill(histories[0] as u8);
                    done += same;
                    continue;
                }
            }
            let mut byte = 0;
            for (pair, [even, odd]) in histories.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let low = coder.bit(rom, context::<PICK>(*even));
                *even = *even << 1 | low;
                let high = coder.bit(rom, context::<PICK>(*odd) | ODD);
                *odd = *odd << 1 | high;
                byte |= (high << 1 | low) << (pair * 2);
            }
            self.block[done] = byte as u8;
            done += 1;
        }
        self.histories = histories;
        self.coder = coder;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashMap};

    /// Packs bytes in one of the 16 formats, plainly and by the book.
    #[derive(Default)]
    struct Packer {
        /// Every plane's bits so far.
        planes: [Vec<u8>; 8],
        /// State and likely bit by context.
        contexts: HashMap<(bool, Vec<u8>), (usize, u8)>,
        /// Runs in the order they were opened: order, likely bits, and whether an unlikely one came.
        runs: Vec<(u8, u32, bool)>,
        open: [Option<usize>; 8],
        seen: BTreeSet<usize>,
    }

    impl Packer {
        fn put(&mut self, ago: &[usize], plane: usize, bit: u8) {
            let past = &mut self.planes[plane];
            let earlier = ago
                .iter()
                .map(|&n| if n <= past.len() { past[past.len() - n] } else { 0 })
                .collect();
            past.push(bit);
            let (state, likely) = self.contexts.entry((plane % 2 == 1, earlier)).or_default();
            self.seen.insert(*state);
            let (order, full, cut) = STATES[*state];
            let run = *self.open[usize::from(order)].get_or_insert_with(|| {
                self.runs.push((order, 0, false));
                self.runs.len() - 1
            });
            if bit == *likely {
                self.runs[run].1 += 1;
                if self.runs[run].1 == 1 << order {
                    self.open[usize::from(order)] = None;
                    *state = full.into();
                }
            } else {
                self.runs[run].2 = true;
                self.open[usize::from(order)] = None;
                if *state < 2 {
                    *likely ^= 1;
                }
                *state = cut.into();
            }
        }

        fn stream(&self, format: u8) -> Vec<u8> {
            let mut bits: Vec<u8> = (0..4).map(|n| format >> (3 - n) & 1).collect();
            for &(order, count, cut) in &self.runs {
                bits.push(cut.into());
                if cut {
                    bits.extend((0..order).map(|n| (count >> n & 1 == 0) as u8));
                }
            }
            bits.chunks(8)
                .map(|byte| byte.iter().enumerate().map(|(n, bit)| bit << (7 - n)).sum())
                .collect()
        }
    }

    fn pack(format: u8, data: &[u8]) -> (Vec<u8>, BTreeSet<usize>) {
        let ago: &[usize] = [&[1, 7, 8, 9][..], &[1, 8, 9], &[1, 7, 8], &[1, 2, 8, 9]][usize::from(format & 3)];
        let mut packer = Packer::default();
        let planes = [2, 8, 4, 0][usize::from(format >> 2)];
        if planes == 0 {
            for byte in data {
                (0..8).for_each(|bit| packer.put(ago, bit, byte >> bit & 1));
            }
        } else {
            for (row, bytes) in data.chunks(2).enumerate() {
                let plane = row / 8 * 2 % planes;
                for bit in (0..8).rev() {
                    packer.put(ago, plane, bytes[0] >> bit & 1);
                    packer.put(ago, plane + 1, bytes[1] >> bit & 1);
                }
            }
        }
        (packer.stream(format), packer.seen)
    }

    /// Stretches of blank, of patterns, and of noise from thin to thick.
    fn mixed_data() -> Vec<u8> {
        let mut seed = 0x1234_5678_u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed >> 8
        };
        let mut data = Vec::new();
        for stretch in 0..160 {
            let fill = [0, 0xFF, 0, 0x55][stretch / 2 % 4];
            let rarity = [1, 2, 4, 9, 30, 200, 5000][stretch % 7];
            for _ in 0..256 {
                let noise = if random().is_multiple_of(rarity) {
                    1 << (random() % 8)
                } else {
                    0
                };
                data.push(fill ^ noise);
            }
        }
        data
    }

    fn unpack(rom: &[u8], at: u32, count: usize) -> Vec<u8> {
        let mut unpacker = Unpacker::new(rom, at);
        (0..count).map(|_| unpacker.next(rom)).collect()
    }

    #[test]
    fn round_trips_in_every_format_through_every_state() {
        let data = mixed_data();
        let mut seen = BTreeSet::new();
        for format in 0..16 {
            let (packed, states) = pack(format, &data);
            assert!(packed.len() < data.len());
            assert!(unpack(&packed, 0, data.len()) == data, "format {format:X}");
            seen.extend(states);
        }
        assert!(seen.into_iter().eq(0..33));
    }

    #[test]
    fn zeros_unpack_to_zeros() {
        for format in 0..16 {
            let mut rom = vec![0; 0x400];
            rom[0] = format << 4;
            assert_eq!(unpack(&rom, 0, 0x4000), vec![0; 0x4000]);
        }
    }

    #[test]
    fn follows_the_rom_past_its_end() {
        let data: Vec<u8> = mixed_data().into_iter().take(0x800).collect();
        let mut rom = pack(2, &data).0;
        let length = rom.len().next_power_of_two();
        rom.resize(length, 0);
        rom.rotate_left(5);
        assert!(unpack(&rom, (length - 5) as u32, data.len()) == data);
        // Offsets wrap at 32 bits.
        let mut rom = pack(2, &data).0;
        rom.resize(0x4000, 0);
        rom.rotate_left(3);
        assert!(unpack(&rom, u32::MAX - 2, data.len()) == data);
    }

    #[test]
    fn an_empty_rom_reads_as_zeros() {
        assert_eq!(unpack(&[], 5, 100), [0; 100]);
    }
}
