//! The DSP-2's commands worked out here, for when there is no dump of its program (`upd` runs
//! one). The chip turns and scales the pictures that Dungeon Master, its only game, draws its
//! dungeon from: rows of pixels packed two to a byte, the left one in the high four bits.
//!
//! fullsnes names the commands. What each takes and gives comes from how the game asks: it
//! streams the bytes without a handshake, waits for the status's two user flags to go down
//! before Replace's results alone, and does the odd pixels at a row's ends by itself, the same way.
//! How long the chip works isn't known. The rest of the results must be there by the time the game
//! reads on; Replace is given what a short program for it would take (`REPLACE`).

/// The most bytes a command gives: a row's.
const MOST: usize = 255;

/// The chip's cycles for Replace, a byte: two pixels of each row fetched, both compared with the
/// transparent colour, put together and kept. Counted out, not measured.
const REPLACE: u64 = 12;

/// The game begins much of its drawing with four or more No Operations in a row, to get the chip
/// back in step.
const RESYNC: u8 = 4;

pub struct Dsp2 {
    /// Put in halfway through a transfer it knows nothing of, it is deaf until this many No
    /// Operations in a row have come.
    lost: u8,
    /// The command whose bytes are coming, or 0.
    command: u8,
    input: Vec<u8>,
    /// Results, and how many of them have been read.
    output: Vec<u8>,
    taken: u16,
    /// The colour that Replace leaves out.
    transparent: u8,
    clock: u64,
    /// The master clock at which the user flags go down.
    ready: u64,
}

crate::state::snapshot!(Dsp2 {
    lost: u8,
    command: u8,
    input: Vec<u8>,
    output: Vec<u8>,
    taken: u16,
    transparent: u8,
    clock: u64,
    ready: u64,
});

impl Default for Dsp2 {
    fn default() -> Self {
        Self {
            lost: 0,
            command: 0,
            input: Vec::new(),
            output: Vec::new(),
            taken: 0,
            transparent: 0,
            clock: 0,
            ready: 0,
        }
    }
}

/// How many bytes a command takes after its own, as far as `input` tells: some begin with a
/// size. `None` for those that take none: No Operation ($0F), the ones no document lists, and Add
/// ($07) and Subtract ($08), which the game doesn't use and whose bytes aren't known.
fn takes(command: u8, input: &[u8]) -> Option<usize> {
    let size = |i: usize| input.get(i).map_or(0, |&n| n as usize);
    match command {
        0x01 => Some(32),
        0x03 => Some(1),
        0x05 => Some(1 + 2 * size(0)),
        0x06 => Some(1 + size(0)),
        0x09 => Some(4),
        0x0D => Some(2 + size(0).div_ceil(2)),
        _ => None,
    }
}

/// Pixel `i` of a row.
fn pixel(row: &[u8], i: usize) -> u8 {
    if i & 1 == 0 { row[i / 2] >> 4 } else { row[i / 2] & 0x0F }
}

/// A picture of 8x8 pixels as the PPU's four bitplanes.
fn planes(picture: &[u8]) -> Vec<u8> {
    let mut tile = vec![0; 32];
    for (y, row) in picture.chunks(4).enumerate() {
        for x in 0..8 {
            let colour = pixel(row, x);
            for plane in 0..4 {
                tile[plane / 2 * 16 + y * 2 + plane % 2] |= (colour >> plane & 1) << (7 - x);
            }
        }
    }
    tile
}

/// `over` drawn on `under`, but for its pixels of the colour `transparent`.
fn replace(under: &[u8], over: &[u8], transparent: u8) -> Vec<u8> {
    let draw = |(&under, &over): (&u8, &u8)| {
        let left = if over >> 4 == transparent { 0xF0 } else { 0 };
        let kept = left | if over & 0x0F == transparent { 0x0F } else { 0 };
        under & kept | over & !kept
    };
    under.iter().zip(over).map(draw).collect()
}

/// A row of `from` pixels made `to` wide, each being the one its left edge falls in. That is a
/// guess, the plainest: how the chip steps isn't known. The game asks for two pixels more than it
/// shows, so with this rule the last few columns of a picture made smaller are never seen.
fn scale(row: &[u8], from: usize, to: usize) -> Vec<u8> {
    let mut out = vec![0; to.div_ceil(2)];
    if from > 0 {
        for i in 0..to {
            out[i / 2] |= pixel(row, i * from / to) << (4 * (i & 1 ^ 1));
        }
    }
    out
}

impl Dsp2 {
    /// One that takes over from a chip that may have been amid a transfer.
    pub fn lost() -> Self {
        Self { lost: RESYNC, ..Self::default() }
    }

    /// Whether it waits for a command.
    pub fn idle(&self) -> bool {
        self.lost == 0 && self.command == 0 && self.output.is_empty()
    }

    /// What a chip put in for this one, idle, has to be told to go on alike.
    pub fn told(&self) -> [u8; 2] {
        [0x03, self.transparent]
    }

    /// Whether a loaded state is one the chip can be in.
    pub fn sane(&self) -> bool {
        let waits = match self.command {
            0 => self.input.is_empty(),
            command => takes(command, &self.input).is_some_and(|takes| self.input.len() < takes),
        };
        let taken = self.taken as usize;
        let deaf = self.lost == 0 || self.lost <= RESYNC && self.command == 0 && self.output.is_empty();
        deaf && waits && self.output.len() <= MOST && (taken < self.output.len() || taken == 0) && self.transparent < 16
    }

    /// RQM (bit 7) as the port always waits, and DRC (bit 2) as bytes go over it. The user flags
    /// (bits 5 and 6) are up while the program works.
    pub fn read_sr(&self) -> u8 {
        0x84 | if self.clock < self.ready { 0x60 } else { 0 }
    }

    /// Until when `read_sr` says the same, with nothing else done.
    pub fn stays(&self) -> u64 {
        if self.clock < self.ready { self.ready } else { u64::MAX }
    }

    /// Whether a loaded state's times fit a console at `now`.
    pub fn timely(&self, now: u64) -> bool {
        super::dsp1::timely(self.clock, self.ready, now)
    }

    pub fn run(&mut self, until: u64) {
        self.clock = self.clock.max(until);
    }

    pub fn read_dr(&mut self) -> u8 {
        let Some(&v) = self.output.get(self.taken as usize) else {
            return 0;
        };
        self.taken += 1;
        if self.taken as usize == self.output.len() {
            self.output.clear();
            self.taken = 0;
        }
        v
    }

    pub fn write_dr(&mut self, v: u8) {
        if self.lost > 0 {
            self.lost = if v == 0x0F { self.lost - 1 } else { RESYNC };
            return;
        }
        if self.command == 0 {
            // Results not read are gone.
            self.output.clear();
            self.taken = 0;
            // The commands repeat every 16.
            let command = v & 0x0F;
            if takes(command, &[]).is_some() {
                self.command = command;
            }
            return;
        }
        self.input.push(v);
        if Some(self.input.len()) >= takes(self.command, &self.input) {
            self.execute();
            self.command = 0;
            self.input.clear();
        }
    }

    fn execute(&mut self) {
        let input = &self.input[..];
        self.output = match self.command {
            0x01 => planes(input),
            0x03 => {
                self.transparent = input[0] & 0x0F;
                Vec::new()
            }
            0x05 => {
                self.ready = self.clock + super::dsp1::master(REPLACE * input[0] as u64);
                let (under, over) = input[1..].split_at(input[0] as usize);
                replace(under, over, self.transparent)
            }
            // Mirrored: the bytes back to front, and the two pixels in each.
            0x06 => input[1..].iter().rev().map(|b| b.rotate_left(4)).collect(),
            // The product is said to be wrong for some numbers, but not for which. The game uses the
            // low word.
            0x09 => {
                let word = |i| u16::from_le_bytes([input[i], input[i + 1]]) as u32;
                (word(0) * word(2)).to_le_bytes().to_vec()
            }
            _ => scale(&input[2..], input[0] as usize, input[1] as usize),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the chip gives for `bytes`, read until there is no more.
    fn ask(chip: &mut Dsp2, bytes: &[u8]) -> Vec<u8> {
        for &b in bytes {
            assert!(chip.sane());
            chip.write_dr(b);
        }
        let mut out = Vec::new();
        while !chip.output.is_empty() {
            assert!(chip.sane());
            out.push(chip.read_dr());
        }
        assert!(chip.idle() && chip.sane());
        out
    }

    #[test]
    fn a_picture_becomes_a_tile() {
        // Row y has the colour y at x = y and 15 at the right.
        let mut bytes = vec![0x01];
        for y in 0..8u8 {
            let mut row = [0; 8];
            row[7] = 15;
            row[y as usize] = if y == 7 { 15 } else { y };
            bytes.extend(row.chunks(2).map(|p| p[0] << 4 | p[1]));
        }
        let tile = ask(&mut Dsp2::default(), &bytes);
        assert_eq!(tile.len(), 32);
        for y in 0..8 {
            for x in 0..8 {
                let bit = |byte: usize| tile[byte] >> (7 - x) & 1;
                let colour = bit(y * 2) | bit(y * 2 + 1) << 1 | bit(16 + y * 2) << 2 | bit(17 + y * 2) << 3;
                assert_eq!(colour as usize, if x == 7 { 15 } else if x == y { y } else { 0 }, "{x} {y}");
            }
        }
    }

    #[test]
    fn replace_leaves_the_transparent_colour_out() {
        let chip = &mut Dsp2::default();
        assert_eq!(ask(chip, &[0x03, 0x0A]), []);
        assert_eq!(ask(chip, &[0x05, 4, 0x12, 0x34, 0x56, 0x78, 0xAA, 0xAB, 0xCA, 0x0D]), [0x12, 0x3B, 0xC6, 0x0D]);
        // It is kept, and its high bits don't count.
        assert_eq!(ask(chip, &[0x03, 0xF0]), []);
        assert_eq!(ask(chip, &[0x05, 1, 0x12, 0x0A]), [0x1A]);
        assert_eq!(ask(chip, &[0x05, 1, 0x12, 0xA0]), [0xA2]);
        let long: Vec<u8> = [0x05, 255].into_iter().chain([0x77; 255]).chain([0x90; 255]).collect();
        assert_eq!(ask(chip, &long), [0x97; 255]);
    }

    #[test]
    fn reverse_mirrors_a_row() {
        assert_eq!(ask(&mut Dsp2::default(), &[0x06, 3, 0x12, 0x34, 0x56]), [0x65, 0x43, 0x21]);
    }

    #[test]
    fn scale_picks_pixels() {
        let chip = &mut Dsp2::default();
        let row = [0x01, 0x23, 0x45, 0x67];
        let ask = |chip: &mut Dsp2, from, to| ask(chip, &[&[0x0D, from, to], &row[..(from as usize).div_ceil(2)]].concat());
        assert_eq!(ask(chip, 8, 8), row);
        assert_eq!(ask(chip, 8, 4), [0x02, 0x46]);
        assert_eq!(ask(chip, 8, 6), [0x01, 0x24, 0x56]);
        assert_eq!(ask(chip, 4, 8), [0x00, 0x11, 0x22, 0x33]);
        // Odd widths have half a byte over.
        assert_eq!(ask(chip, 5, 3), [0x01, 0x30]);
        assert_eq!(ask(chip, 8, 0), []);

        // As the game asks for 32 pixels made 16 wide: with two more.
        let wide: Vec<u8> = (0..16).map(|i| i | 0xF0).collect();
        let out = super::tests::ask(chip, &[&[0x0D, 32, 18], &wide[..]].concat());
        assert_eq!(out, [0xF0, 0x12, 0x3F, 0xFF, 0xFF, 0x89, 0xAB, 0xFF, 0xFF]);
    }

    #[test]
    fn multiply_gives_the_whole_product() {
        assert_eq!(ask(&mut Dsp2::default(), &[0x09, 0x34, 0x12, 0x78, 0x56]), 0x1234u32.wrapping_mul(0x5678).to_le_bytes());
    }

    #[test]
    fn it_gets_back_in_step() {
        let chip = &mut Dsp2::default();
        // Commands without bytes do nothing, and they repeat every 16.
        assert_eq!(ask(chip, &[0x0F, 0x00, 0x07, 0x0F, 0x16, 1, 0x12]), [0x21]);
        // Results left unread go away with the next command.
        for b in [0x06, 2, 1, 2] {
            chip.write_dr(b);
        }
        chip.read_dr();
        assert!(!chip.idle());
        assert_eq!(ask(chip, &[0x0F; 7]), []);
        assert_eq!(chip.read_sr() & 0xE0, 0x80);

        // Put in for another chip, it's deaf until four No Operations have come in a row.
        let chip = &mut Dsp2::lost();
        for b in [0x06, 0x0F, 0x0F, 0x0F, 0x06, 1, 0x12, 0x0F, 0x0F, 0x0F] {
            chip.write_dr(b);
            assert!(!chip.idle() && chip.sane());
            assert_eq!(chip.read_dr(), 0);
        }
        assert_eq!(ask(chip, &[0x0F, 0x0F, 0x06, 1, 0x12]), [0x21]);
    }

    #[test]
    fn states_it_cannot_be_in_are_refused() {
        let good = || Dsp2 { command: 0x05, input: vec![2, 1, 2, 3], ..Dsp2::default() };
        assert!(good().sane());
        assert!(!Dsp2 { input: vec![2, 1, 2, 3, 4], ..good() }.sane());
        assert!(!Dsp2 { command: 0, ..good() }.sane());
        assert!(!Dsp2 { command: 0x07, input: vec![], ..good() }.sane());
        assert!(!Dsp2 { command: 0x16, ..good() }.sane());
        assert!(!Dsp2 { transparent: 16, ..good() }.sane());
        assert!(!Dsp2 { lost: 1, ..good() }.sane());
        assert!(!Dsp2 { lost: RESYNC + 1, ..Dsp2::default() }.sane());
        let read = |taken, len| Dsp2 { output: vec![0; len], taken, ..Dsp2::default() }.sane();
        assert!(read(0, 0) && read(3, 4) && read(0, MOST));
        assert!(!read(4, 4) && !read(1, 0) && !read(0, MOST + 1));
    }

    #[test]
    fn replace_takes_its_time() {
        let chip = &mut Dsp2::default();
        chip.run(1000);
        for b in [0x05, 2, 0x11, 0x22, 0x33, 0x44] {
            assert_eq!(chip.read_sr(), 0x84);
            chip.write_dr(b);
        }
        assert_eq!(chip.read_sr(), 0xE4);
        chip.run(1000 + 2 * 12 * 3);
        assert_eq!(chip.read_sr(), 0x84);
        assert_eq!([chip.read_dr(), chip.read_dr()], [0x33, 0x44]);
    }

    #[test]
    fn times_the_console_cannot_have_are_refused() {
        let at = |clock, ready| Dsp2 { clock, ready, ..Dsp2::default() }.timely(1_000_000);
        assert!(at(1_000_000, 1_010_000) && at(0, 0));
        assert!(!at(u64::MAX, 0) && !at(0, u64::MAX));
    }
}
