//! The DSP-3's commands worked out here, for when there is no dump of its program (`upd` runs
//! one). SD Gundam GX, its only game, has the chip unpack its data, walk the hexes of its maps, and
//! keep the objects of its battles.
//!
//! fullsnes names some of the commands. What each takes and gives comes from the game: how it
//! asks, the packed data in its ROM (442 streams, which all come out to their last bit), and the
//! code it still has to do much of the same without the chip. How long the chip works isn't known.
//! Where that would show most, for the packed data and the objects, the time is what a short program
//! for it would take (`BIT` on); the rest of the results are there at once.

use super::dsp1::sin_cos;

/// The most objects kept. The game has 34 in a battle.
const OBJECTS: usize = 128;

/// How near two objects are for the chip to tell of them, in pixels each way. This is a guess, the
/// most the game's own code for it allows: it then looks at the exact boxes itself.
const NEAR: i32 = 0x90;

/// What a cell costs that can't be entered, and how far one is that can't be reached: anything
/// from here.
const CLOSED: u8 = 0x80;

/// The chip's cycles for a bit of the packed data (it shifts one out at a time, looks at it, counts and
/// goes round), for each step's own work, and for looking at an object or a pair of them. Counted
/// out, not measured.
const BIT: u64 = 4;
const WORD: u64 = 10;
const OBJECT: u64 = 12;

pub struct Dsp3 {
    /// The command that goes on, and which of its steps comes next: 0 is the first.
    command: Option<u8>,
    step: u8,
    /// How many bytes it waits for, and those that came.
    want: u8,
    input: Vec<u8>,
    /// Results, and how many bytes of them have been read.
    output: Vec<u8>,
    taken: u32,
    /// How many pairs of rows Convert Bitmap to Bitplane still has to come.
    left: u16,
    board: Board,
    /// The cells to ask the game about for Calculate Path of Least Travel.
    asked: Vec<u16>,
    /// How far the view moved to the right, and where its top is.
    scroll: u16,
    top: u16,
    /// The objects in view, and the one that is being told.
    objects: Vec<Object>,
    object: Object,
    unpack: Unpack,
    clock: u64,
    /// The master clock at which the port waits again.
    ready: u64,
}

crate::state::snapshot!(Dsp3 {
    command: Option<u8>,
    step: u8,
    want: u8,
    input: Vec<u8>,
    output: Vec<u8>,
    taken: u32,
    left: u16,
    board: Board,
    asked: Vec<u16>,
    scroll: u16,
    top: u16,
    objects: Vec<Object>,
    object: Object,
    unpack: Unpack,
    clock: u64,
    ready: u64,
});

impl Default for Dsp3 {
    fn default() -> Self {
        Self {
            command: None,
            step: 0,
            want: 0,
            input: Vec::new(),
            output: Vec::new(),
            taken: 0,
            left: 0,
            board: Board::default(),
            asked: Vec::new(),
            scroll: 0,
            top: 0,
            objects: Vec::new(),
            object: Object::default(),
            unpack: Unpack::default(),
            clock: 0,
            ready: 0,
        }
    }
}

/// An object of a battle. The lists are 0 and 2 for the two sides' fighters, 4 and 6 for their shots.
#[derive(Clone, Copy, Default)]
struct Object {
    list: u16,
    x: u16,
    y: u16,
    /// Whether it's in view. If so, where the game keeps it, and whether it can be hit.
    seen: bool,
    at: u16,
    live: bool,
}

crate::state::snapshot!(Object { list: u16, x: u16, y: u16, seen: bool, at: u16, live: bool });

impl Object {
    fn apart(&self, other: &Self) -> (i32, i32) {
        let apart = |a: u16, b: u16| (a as i16 as i32 - b as i16 as i32).abs();
        (apart(self.x, other.x), apart(self.y, other.y))
    }
}

/// A map of hexes in columns, the odd ones half a cell lower. It has no edges: past the last column
/// comes the first, and so with the rows. (The game's maps have a row that can't be entered, and
/// those with edges to the sides a column.)
#[derive(Default)]
struct Board {
    width: u8,
    height: u8,
    /// The cell that ways start from, as column and row.
    start: (u8, u8),
    /// For each cell what the game told of it, and how far it is from the start.
    stops: Vec<bool>,
    costs: Vec<u8>,
    ways: Vec<u8>,
}

crate::state::snapshot!(Board {
    width: u8,
    height: u8,
    start: (u8, u8),
    stops: Vec<bool>,
    costs: Vec<u8>,
    ways: Vec<u8>,
});

impl Board {
    fn cells(&self) -> usize {
        self.width as usize * self.height as usize
    }

    fn offset(&self, (x, y): (u8, u8)) -> u16 {
        (y as u16).wrapping_mul(self.width as u16).wrapping_add(x as u16)
    }

    /// The cell next to one: 0 is above it, 1 above to the right, and so on around. 6 to 11 are the same,
    /// and 12 is the cell itself.
    fn beside(&self, (x, y): (u8, u8), direction: u8) -> (u8, u8) {
        let (right, down) = match direction {
            12.. => (0, 0),
            _ => [(0, -1), (1, -1), (1, 0), (0, 1), (-1, 0), (-1, -1)][direction as usize % 6],
        };
        let lower = if right != 0 { x as i32 & 1 } else { 0 };
        // A place before the first column or row counts from the last.
        let wrap = |v: u8, step: i32, size: u8| {
            let v = if v < size { v as i32 } else { v as i8 as i32 };
            (v + step).rem_euclid(size.max(1) as i32) as u8
        };
        (wrap(x, right, self.width), wrap(y, down + lower, self.height))
    }

    fn sane(&self) -> bool {
        [self.stops.len(), self.costs.len(), self.ways.len()] == [self.cells(); 3]
    }

    /// Forgets the ways and what the cells cost, for ways from `start`.
    fn set_start(&mut self, start: (u8, u8)) {
        self.start = start;
        self.stops = vec![false; self.cells()];
        self.costs = vec![CLOSED; self.cells()];
        self.ways = vec![CLOSED; self.cells()];
        let at = self.offset(start) as usize;
        if let Some(way) = self.ways.get_mut(at) {
            *way = 0;
        }
    }

    /// The offsets of the cells more than `from` steps from the start, and up to `to`.
    fn rings(&self, from: u8, to: u8) -> Vec<u16> {
        if from >= to {
            return Vec::new();
        }
        let mut seen = vec![false; self.cells()];
        let mut ring = vec![self.start];
        let mut found = Vec::new();
        for steps in 0..=to {
            ring.retain(|&cell| {
                let seen = seen.get_mut(self.offset(cell) as usize);
                seen.is_some_and(|seen| !std::mem::replace(seen, true))
            });
            if ring.is_empty() {
                break;
            }
            if steps > from {
                found.extend(ring.iter().map(|&cell| self.offset(cell)));
            }
            ring = ring.iter().flat_map(|&cell| (0..6).map(move |direction| self.beside(cell, direction))).collect();
        }
        found
    }

    /// Finds how far the cells are. What a way costs is the sum over the cells it enters. It can end in
    /// a cell that stops it, one next to an enemy, but not go on.
    fn find_ways(&mut self) {
        let mut at = vec![Vec::new(); CLOSED as usize];
        for y in 0..self.height {
            for x in 0..self.width {
                if let Some(at) = at.get_mut(self.ways[self.offset((x, y)) as usize] as usize) {
                    at.push((x, y));
                }
            }
        }
        for way in 0..CLOSED {
            while let Some(cell) = at[way as usize].pop() {
                let from = self.offset(cell) as usize;
                if self.ways[from] != way || self.stops[from] {
                    continue;
                }
                let around: [_; 6] = std::array::from_fn(|direction| self.beside(cell, direction as u8));
                for next in around {
                    let to = self.offset(next) as usize;
                    let longer = way.saturating_add(self.costs[to]);
                    if longer < CLOSED && longer < self.ways[to] {
                        self.ways[to] = longer;
                        at[longer as usize].push(next);
                    }
                }
            }
        }
    }
}

/// What the next bits of packed data are.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Part {
    /// How many symbols the data has, and how many codes follow them.
    #[default]
    Symbols,
    Codes,
    /// How a symbol is written, and what remains of it.
    Kind,
    Symbol,
    StepOf2,
    StepOf4,
    /// Whether there are four groups of codes or eight, and how long the codes of each are.
    Groups,
    Length,
    /// The code's group, and which it is in it.
    Group,
    Code,
    /// Whether a copy comes from far, and from how far.
    Far,
    Distance,
}

crate::state::snapshot_enum!(Part {
    Symbols,
    Codes,
    Kind,
    Symbol,
    StepOf2,
    StepOf4,
    Groups,
    Length,
    Group,
    Code,
    Far,
    Distance,
});

/// Decode Shannon-Fano Bitstream's work. The data begins with the bytes and copies it uses, in the
/// order of their codes: those of the first group, which are the shortest, then the second's, and so on.
#[derive(Default)]
struct Unpack {
    part: Part,
    /// Bits not used yet, the lowest `held` of these.
    bits: u32,
    held: u8,
    /// How many symbols and codes are still to come.
    symbols_left: u16,
    codes_left: u16,
    /// Bytes, and from 256 on copies of 3 bytes and more.
    symbols: Vec<u16>,
    eight: bool,
    lengths: Vec<u8>,
    group: u8,
    far: bool,
}

crate::state::snapshot!(Unpack {
    part: Part,
    bits: u32,
    held: u8,
    symbols_left: u16,
    codes_left: u16,
    symbols: Vec<u16>,
    eight: bool,
    lengths: Vec<u8>,
    group: u8,
    far: bool,
});

impl Unpack {
    fn groups(&self) -> usize {
        if self.eight { 8 } else { 4 }
    }

    /// How many bits the next part has.
    fn size(&self) -> u8 {
        match self.part {
            Part::Symbols | Part::Codes => 16,
            Part::Kind => 2,
            Part::Symbol => 9,
            Part::StepOf2 | Part::Groups | Part::Far => 1,
            Part::StepOf4 => 4,
            Part::Length => 3,
            Part::Group => 2 + self.eight as u8,
            Part::Code => self.lengths.get(self.group as usize).map_or(1, |&length| length),
            Part::Distance => if self.far { 12 } else { 8 },
        }
    }

    fn done(&self) -> bool {
        self.part == Part::Group && self.codes_left == 0
    }

    fn feed(&mut self, word: u16) {
        self.bits = self.bits << 16 | word as u32;
        self.held += 16;
    }

    /// Goes on until there is something to give, or a word is needed, or all is done.
    fn run(&mut self) -> Option<u16> {
        while !self.done() && self.held >= self.size() {
            self.held -= self.size();
            let bits = (self.bits >> self.held) as u16 & ((1u32 << self.size()) - 1) as u16;
            if let Some(word) = self.take(bits) {
                return Some(word);
            }
        }
        None
    }

    fn take(&mut self, bits: u16) -> Option<u16> {
        let last = self.symbols.last().map_or(0, |&s| s);
        match self.part {
            Part::Symbols => {
                self.symbols_left = bits;
                self.part = Part::Codes;
            }
            Part::Codes => {
                self.codes_left = bits;
                self.part = if self.symbols_left == 0 { Part::Groups } else { Part::Kind };
            }
            Part::Kind => match bits {
                0 => self.part = Part::Symbol,
                1 => self.symbol(last + 1),
                2 => self.part = Part::StepOf2,
                _ => self.part = Part::StepOf4,
            },
            Part::Symbol => self.symbol(bits),
            Part::StepOf2 => self.symbol(last + 2 + bits),
            Part::StepOf4 => self.symbol(last + 4 + bits),
            Part::Groups => {
                self.eight = bits != 0;
                self.part = Part::Length;
            }
            Part::Length => {
                self.lengths.push(bits as u8 + 1);
                if self.lengths.len() == self.groups() {
                    self.part = Part::Group;
                }
            }
            Part::Group => {
                self.group = bits as u8;
                self.part = Part::Code;
            }
            Part::Code => {
                let before: usize = self.lengths.iter().take(self.group as usize).map(|&length| 1 << length).sum();
                let symbol = self.symbols.get(before + bits as usize).map_or(0, |&s| s);
                if symbol < 0x100 {
                    self.part = Part::Group;
                    self.codes_left -= 1;
                    return Some(symbol);
                }
                self.part = Part::Far;
                // One less than the bytes to copy, as the game's block move takes it.
                return Some(0x8000 | (symbol - 0x100 + 2));
            }
            Part::Far => {
                self.far = bits != 0;
                self.part = Part::Distance;
            }
            Part::Distance => {
                self.part = Part::Group;
                self.codes_left -= 1;
                return Some(bits);
            }
        }
        None
    }

    fn symbol(&mut self, symbol: u16) {
        self.symbols.push(symbol & 0x1FF);
        self.symbols_left -= 1;
        self.part = if self.symbols_left == 0 { Part::Groups } else { Part::Kind };
    }

    fn sane(&self) -> bool {
        let symbols = self.symbols.len() + self.symbols_left as usize <= 0xFFFF && self.symbols.iter().all(|&s| s < 0x200);
        let left = match self.part {
            Part::Kind | Part::Symbol | Part::StepOf2 | Part::StepOf4 => self.symbols_left > 0,
            Part::Code | Part::Far | Part::Distance => self.codes_left > 0,
            _ => true,
        };
        let lengths = match self.part {
            Part::Length => self.lengths.len() < self.groups(),
            Part::Group | Part::Code | Part::Far | Part::Distance => self.lengths.len() == self.groups(),
            _ => self.lengths.is_empty(),
        };
        symbols && left && lengths && self.lengths.iter().all(|&length| matches!(length, 1..=8)) && self.held < 32
    }
}

fn word(bytes: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]])
}

/// Two rows of a tile, whose bytes are its columns from the left with the upper pixel in the high four
/// bits, as the PPU's bitplanes: the lower row's planes 0 and 1, its planes 2 and 3, and the upper's.
fn planes(columns: &[u8]) -> [u8; 8] {
    let mut out = [0; 8];
    for (i, plane) in out.iter_mut().enumerate() {
        let bit = i % 4 + if i < 4 { 0 } else { 4 };
        *plane = columns.iter().fold(0, |plane, column| plane << 1 | column >> bit & 1);
    }
    out
}

/// A place turned about the origin, 128 to a turn: what the game's own code turns back by. Gives the
/// row first.
fn turn(angle: u16, x: u16, y: u16) -> [u16; 2] {
    let (sin, cos) = sin_cos((angle << 9) as i16);
    let (x, y) = (x as i16 as f64, y as i16 as f64);
    [x * sin + y * cos, x * cos - y * sin].map(|v| v.round() as i32 as u16)
}

/// How many bytes a command first waits for. `None` for those the game doesn't use, and for $04, which
/// it sends after $02 while something in the battle is on that isn't known: they are let pass.
fn first(command: u8) -> Option<u8> {
    match command {
        0x00 | 0x02 => Some(4),
        0x01 | 0x1C => Some(6),
        0x03 | 0x06 | 0x0C | 0x0F | 0x10 | 0x18 | 0x1E | 0x1F | 0x2F | 0x38 | 0x3E => Some(2),
        0x07 => Some(3),
        _ => None,
    }
}

impl Dsp3 {
    /// Whether a loaded state is one the chip can be in.
    pub fn sane(&self) -> bool {
        let goes_on = match (self.command, self.want) {
            (None, want) => want == 0 && self.output.is_empty(),
            // Results are to be read before the next step.
            (Some(command), 0) => first(command).is_some() && command != 0x10 && self.step > 0 && !self.output.is_empty(),
            (Some(0x02), 2 | 4) if self.step > 0 => true,
            (Some(0x18), 8) if self.step > 0 => true,
            (Some(0x10 | 0x1E), 2) => true,
            (Some(0x38), 2) => self.unpack.held < self.unpack.size() && !self.unpack.done(),
            (Some(command), want) => self.step == 0 && first(command) == Some(want),
        };
        let taken = self.taken as usize;
        goes_on
            && self.input.len() < (self.want as usize).max(1)
            && (taken < self.output.len() || taken == 0)
            && self.objects.len() <= OBJECTS
            && self.board.sane()
            && self.unpack.sane()
    }

    /// Whether a loaded state's times fit a console at `now`.
    pub fn timely(&self, now: u64) -> bool {
        super::dsp1::timely(self.clock, self.ready, now)
    }

    pub fn run(&mut self, until: u64) {
        self.clock = self.clock.max(until);
    }

    fn wait(&mut self, cycles: u64) {
        self.ready = self.clock + super::dsp1::master(cycles);
    }

    /// RQM (bit 7) while the port waits, and the first user flag (bit 6) while it's packed
    /// data that is waited for. The game also waits for that flag to go down before it asks which
    /// objects are near each other.
    pub fn read_sr(&self) -> u8 {
        ((self.clock >= self.ready) as u8) << 7 | ((self.command == Some(0x38) && self.want > 0) as u8) << 6
    }

    /// Until when `read_sr` says the same, with nothing else done.
    pub fn stays(&self) -> u64 {
        if self.clock < self.ready { self.ready } else { u64::MAX }
    }

    /// The next byte of the results, or $80 after them.
    pub fn read_dr(&mut self) -> u8 {
        let Some(&v) = self.output.get(self.taken as usize) else {
            return 0x80;
        };
        self.taken += 1;
        if self.taken as usize == self.output.len() {
            self.output.clear();
            self.taken = 0;
            if self.want == 0 {
                self.go_on(&[]);
            }
        }
        v
    }

    pub fn write_dr(&mut self, v: u8) {
        if self.command.is_none() {
            self.begin(v);
            return;
        }
        // The results come first.
        if self.want == 0 {
            return;
        }
        self.input.push(v);
        if self.input.len() == self.want as usize {
            self.want = 0;
            let input = std::mem::take(&mut self.input);
            self.go_on(&input);
        }
    }

    fn begin(&mut self, command: u8) {
        let Some(want) = first(command) else {
            return;
        };
        if command == 0x38 {
            self.unpack = Unpack::default();
        }
        (self.command, self.step, self.want) = (Some(command), 0, want);
    }

    fn give(&mut self, words: &[u16]) {
        self.output.extend(words.iter().flat_map(|w| w.to_le_bytes()));
    }

    /// The next step of a command that has the bytes it waited for, or whose results were read.
    /// Without more to wait for or to give, the command is over.
    fn go_on(&mut self, input: &[u8]) {
        let step = self.step;
        self.step = 1;
        match (self.command.unwrap_or(0xFF), step) {
            // Two sizes to their product.
            (0x00, 0) => {
                let product = word(input, 0) as u32 * word(input, 1) as u32;
                self.give(&[product as u16, (product >> 16) as u16]);
            }
            (0x01, 0) => self.give(&turn(word(input, 0), word(input, 1), word(input, 2))),
            (0x02, _) => self.see(step, input),
            // Calculate Cell Offset.
            (0x03, 0) => self.give(&[self.board.offset((input[0], input[1]))]),
            // Set Board Dimensions.
            (0x06, 0) => {
                (self.board.width, self.board.height) = (input[0], input[1]);
                self.board.set_start((0, 0));
            }
            // Calculate Adjacent Cell.
            (0x07, 0) => {
                let (x, y) = self.board.beside((input[1], input[2]), input[0]);
                self.give(&[u16::from_le_bytes([x, y]), self.board.offset((x, y))]);
            }
            (0x0C, 0) => self.meet(word(input, 0)),
            // How many objects each list can have, before the battle.
            (0x10, _) if word(input, 0) != 0xFFFF => self.want = 2,
            (0x10, _) => self.objects.clear(),
            // Convert Bitmap to Bitplane: how many pairs of rows, then each.
            (0x18, _) => {
                if step == 0 {
                    self.left = word(input, 0);
                } else if !input.is_empty() {
                    self.output.extend(planes(input));
                    self.left = self.left.saturating_sub(1);
                    return;
                }
                self.want = if self.left > 0 { 8 } else { 0 };
            }
            (0x1C, 0) => self.find_nearest(word(input, 0), word(input, 1), word(input, 2)),
            (0x1E, _) => self.find_ways(step, input),
            // Test Memory, Test Transfer DATA ROM and ROM version. The game reads the answers but
            // doesn't look at them.
            (0x0F, 0) => self.give(&[0]),
            (0x1F, 0) => self.give(&[0; 0x400]),
            (0x2F, 0) => self.give(&[0x0300]),
            // Decode Shannon-Fano Bitstream.
            (0x38, _) => {
                if !input.is_empty() {
                    self.unpack.feed(word(input, 0));
                }
                let before = self.unpack.held as u64;
                let word = self.unpack.run();
                self.wait(WORD + BIT * (before - self.unpack.held as u64));
                match word {
                    Some(word) => self.give(&[word]),
                    None if !self.unpack.done() => self.want = 2,
                    None => {}
                }
            }
            // Set Start Cell.
            (0x3E, 0) => {
                self.board.set_start((input[0], input[1]));
                self.give(&[self.board.offset((input[0], input[1]))]);
            }
            _ => {}
        }
        if self.want == 0 && self.output.is_empty() {
            self.command = None;
        }
    }

    /// $02 moves the battle's objects with the view, and keeps those in it. The game has the same
    /// for when it does without the chip.
    fn see(&mut self, step: u8, input: &[u8]) {
        match (step, input.len()) {
            (0, _) => {
                (self.scroll, self.top) = (word(input, 0), word(input, 1));
                self.objects.clear();
                self.want = 2;
            }
            // The object's list, or the end.
            (_, 2) if !self.object.seen => {
                self.object.list = word(input, 0);
                self.want = if self.object.list == 0xFFFF { 0 } else { 4 };
            }
            (_, 4) => {
                // The arena goes round after 1024.
                let mut x = (word(input, 0) as i16).wrapping_sub(self.scroll as i16);
                let y = word(input, 1);
                let row = y.wrapping_sub(self.top);
                let seen = (-0x20..0x120).contains(&x) && (-0x20..0x100).contains(&(row as i16));
                match x {
                    0x200.. => x -= 0x400,
                    ..-0x200 => x += 0x400,
                    _ => {}
                }
                self.object = Object { list: self.object.list, x: x as u16, y, seen, ..Object::default() };
                if seen {
                    self.give(&[0, x as u16, row]);
                } else {
                    self.give(&[0x8000, x as u16]);
                }
            }
            // Its address, for one in view, with bit 14 if it can be hit.
            (_, 2) => {
                let at = word(input, 0);
                let object = Object { at: at & !0x4000, live: at & 0x4000 != 0, ..self.object };
                self.object.seen = false;
                if self.objects.len() < OBJECTS {
                    self.objects.push(object);
                }
                self.want = 2;
            }
            _ => self.want = 2,
        }
    }

    /// $0C tells which objects are near each other: each of one list, with those of the other near
    /// it and a 0, and a last 0. The first list is one side's fighters or shots, by bit 2, and the
    /// second the other side's, by bit 1. (The game looks itself at what can be hit by what.)
    fn meet(&mut self, lists: u16) {
        let (one, other) = (lists >> 1 & 2, lists & 2 | 1);
        let mut words = Vec::new();
        let of = |list: u16| self.objects.iter().filter(|a| a.list / 2 == list).count() as u64;
        let pairs = of(one) * of(other);
        for a in self.objects.iter().filter(|a| a.list / 2 == one) {
            let start = words.len();
            words.push(a.at);
            for b in self.objects.iter().filter(|b| b.list / 2 == other) {
                let (x, y) = a.apart(b);
                if x < NEAR && y < NEAR {
                    words.push(b.at);
                }
            }
            if words.len() == start + 1 {
                words.pop();
            } else {
                words.push(0);
            }
        }
        words.push(0);
        self.wait(OBJECT * pairs);
        self.give(&words);
    }

    /// $1C gives the object of a list that is nearest to a place, of those that can be hit, and how far
    /// it is: across and down together, as the game counts by itself.
    fn find_nearest(&mut self, list: u16, x: u16, y: u16) {
        let place = Object { x, y, ..Object::default() };
        let far = |object: &Object| {
            let (x, y) = object.apart(&place);
            (x + y).min(0x7FFF) as u16
        };
        let in_list = self.objects.iter().filter(|object| object.list == list && object.live);
        let nearest = in_list.min_by_key(|object| far(object)).map_or([0, 0xFFFF], |object| [object.at, far(object)]);
        self.wait(OBJECT * self.objects.len() as u64);
        self.give(&nearest);
    }

    /// $1E, Calculate Path of Least Travel: asks about the cells between two distances, then tells
    /// how far those are to get to.
    fn find_ways(&mut self, step: u8, input: &[u8]) {
        match (step, input) {
            // From where on and up to where, in steps.
            (0, &[from, to]) => self.asked = self.board.rings(from, to),
            // What was asked last: whether ways end there, and what it costs to enter.
            (_, &[flags, cost]) if !self.asked.is_empty() => {
                let cell = self.asked.remove(0) as usize;
                if let (Some(stops), Some(costs)) = (self.board.stops.get_mut(cell), self.board.costs.get_mut(cell)) {
                    (*stops, *costs) = (flags & 0x80 != 0, cost);
                }
            }
            (_, &[from, to]) => {
                self.board.find_ways();
                for cell in self.board.rings(from, to) {
                    self.output.extend(cell.to_le_bytes());
                    self.output.push(self.board.ways[cell as usize]);
                }
                self.give(&[0xFFFF]);
                self.step = 2;
                return;
            }
            // The question was read. (After step 2, so were the answers.)
            _ => {
                self.want = if step == 2 { 0 } else { 2 };
                return;
            }
        }
        self.give(&[self.asked.first().map_or(0xFFFF, |&cell| cell)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(chip: &mut Dsp3, bytes: &[u8]) {
        for &b in bytes {
            assert!(chip.sane());
            chip.write_dr(b);
        }
        assert!(chip.sane());
    }

    fn write_words(chip: &mut Dsp3, words: &[u16]) {
        for w in words {
            write(chip, &w.to_le_bytes());
        }
    }

    fn read(chip: &mut Dsp3, count: usize) -> Vec<u8> {
        (0..count)
            .map(|i| {
                assert!(chip.sane() && !chip.output.is_empty(), "{i}");
                chip.read_dr()
            })
            .collect()
    }

    fn read_words(chip: &mut Dsp3, count: usize) -> Vec<u16> {
        read(chip, count * 2).chunks(2).map(|w| word(w, 0)).collect()
    }

    fn over(chip: &Dsp3) -> bool {
        chip.sane() && chip.command.is_none() && chip.output.is_empty()
    }

    /// Bits from the highest down, given as text with spaces to tell the parts apart.
    fn stream(bits: &str) -> Vec<u16> {
        let bits: Vec<u16> = bits.bytes().filter(|b| *b != b' ').map(|b| (b - b'0') as u16).collect();
        bits.chunks(16).map(|w| w.iter().fold(0, |v, b| v << 1 | b) << (16 - w.len())).collect()
    }

    /// Asks for `count` words of an archive, and says how many words of it that took.
    fn unpack(chip: &mut Dsp3, archive: &[u16], count: usize) -> (Vec<u16>, usize) {
        write(chip, &[0x38]);
        let (mut out, mut used) = (Vec::new(), 0);
        while out.len() < count {
            if chip.read_sr() & 0x40 != 0 {
                write_words(chip, &archive[used..=used]);
                used += 1;
            } else {
                out.extend(read_words(chip, 1));
            }
        }
        assert!(over(chip));
        chip.run(chip.ready);
        assert_eq!(chip.read_sr(), 0x80);
        (out, used)
    }

    #[test]
    fn an_archive_comes_out() {
        let chip = &mut Dsp3::default();
        // The bytes $41, $42, $44, $4A and copies of 3 and 18 bytes. Codes of 1, 1, 1 and 2 bits.
        let archive = stream(concat!(
            "0000000000000110 0000000000000111",
            " 00001000001 01 100 110010 00100000000 111011",
            " 0 000 000 000 001",
            " 00 0  00 1  01 0  01 1  10 0 0 00000011  10 1 1 100000000001  00 0",
        ));
        let words = [0x41, 0x42, 0x44, 0x4A, 0x8002, 3, 0x8011, 0x801, 0x41];
        assert_eq!(unpack(chip, &archive, 9), (words.to_vec(), archive.len()));
        // Eight groups, whose codes have a bit, but the last's 2. These are 0 and 3, 4 and 7, and so on.
        let archive = stream(concat!(
            "0000000000010001 0000000000000011",
            " 00000000000 101 01 101 01 101 01 101 01 101 01 101 01 101 01 101 01",
            " 1 000 000 000 000 000 000 000 001",
            " 001 1  111 10  000 1",
        ));
        assert_eq!(unpack(chip, &archive, 3), (vec![7, 32, 3], archive.len()));
    }

    #[test]
    fn packed_pixels_become_bitplanes() {
        let chip = &mut Dsp3::default();
        write(chip, &[0x18, 2, 0]);
        // The upper row counts from 0, the lower from 8.
        write(chip, &[0x08, 0x19, 0x2A, 0x3B, 0x4C, 0x5D, 0x6E, 0x7F]);
        assert_eq!(read(chip, 8), [0x55, 0x33, 0x0F, 0xFF, 0x55, 0x33, 0x0F, 0x00]);
        write(chip, &[0x10, 0, 0, 0, 0, 0, 0, 0x08]);
        assert_eq!(read(chip, 8), [0, 0, 0, 0x01, 0x80, 0, 0, 0]);
        assert!(over(chip));
        write(chip, &[0x18, 0, 0]);
        assert!(over(chip));
    }

    #[test]
    fn cells_are_hexes_on_a_map_without_edges() {
        let chip = &mut Dsp3::default();
        write(chip, &[0x06, 10, 8]);
        assert!(over(chip));
        write(chip, &[0x03, 3, 2]);
        assert_eq!(read_words(chip, 1), [23]);
        let mut beside = |x, y| {
            (0..13u8)
                .map(|direction| {
                    write(chip, &[0x07, direction, x, y]);
                    let cell = read(chip, 4);
                    assert_eq!(word(&cell, 1), cell[1] as u16 * 10 + cell[0] as u16);
                    (cell[0], cell[1])
                })
                .collect::<Vec<_>>()
        };
        let even = [(4, 2), (5, 2), (5, 3), (4, 4), (3, 3), (3, 2)];
        assert_eq!(beside(4, 3), [&even[..], &even, &[(4, 3)]].concat());
        assert_eq!(beside(5, 3)[..6], [(5, 2), (6, 3), (6, 4), (5, 4), (4, 4), (4, 3)]);
        assert_eq!(beside(0, 0)[..6], [(0, 7), (1, 7), (1, 0), (0, 1), (9, 0), (9, 7)]);
        assert_eq!(beside(9, 7)[..6], [(9, 6), (0, 7), (0, 0), (9, 0), (8, 0), (8, 7)]);
        assert_eq!(beside(0xFF, 0xFF)[..6], beside(9, 7)[..6]);
        assert!(over(chip));
        write(chip, &[0x06, 200, 200, 0x07, 3, 150, 150]);
        assert_eq!(read(chip, 2), [150, 151]);
    }

    /// Asks for ways and tells what cells cost, and whether they stop. Gives how far each asked is.
    fn ways(chip: &mut Dsp3, (from, to): (u8, u8), cell: impl Fn(u16) -> (bool, u8)) -> Vec<(u16, u8)> {
        write(chip, &[0x1E, from, to]);
        loop {
            let at = read_words(chip, 1)[0];
            if at == 0xFFFF {
                break;
            }
            let (stops, cost) = cell(at);
            write(chip, &[(stops as u8) << 7, cost]);
        }
        write(chip, &[from, to]);
        let mut found = Vec::new();
        loop {
            let at = read_words(chip, 1)[0];
            if at == 0xFFFF {
                break;
            }
            found.push((at, read(chip, 1)[0]));
        }
        assert!(over(chip));
        found.sort();
        found
    }

    #[test]
    fn ways_go_round_what_is_closed() {
        let chip = &mut Dsp3::default();
        write(chip, &[0x06, 20, 20]);
        write(chip, &[0x3E, 10, 10]);
        assert_eq!(read_words(chip, 1), [210]);
        // On open ground each ring is a step further.
        let open = ways(chip, (0, 3), |_| (false, 2));
        assert_eq!(open.len(), 6 + 12 + 18);
        for (way, count) in [(2, 6), (4, 12), (6, 18)] {
            assert_eq!(open.iter().filter(|(_, w)| *w == way).count(), count);
        }
        // The next ring goes on from there.
        assert_eq!(ways(chip, (3, 4), |_| (false, 5)).iter().map(|(_, way)| *way).collect::<Vec<_>>(), [11; 24]);

        // The cell above is closed, so the one behind it is reached around it. The one below stops.
        write(chip, &[0x3E, 10, 10]);
        read(chip, 2);
        let walled = ways(chip, (0, 2), |at| (at == 230, if at == 190 { 0xFF } else { 1 }));
        let way = |at| walled.iter().find(|(cell, _)| *cell == at).unwrap().1;
        assert_eq!([190, 170, 230, 250].map(way), [0x80, 3, 1, 3]);

        // All around is closed.
        write(chip, &[0x3E, 10, 10]);
        read(chip, 2);
        let shut = ways(chip, (0, 2), |at| (false, if [190, 191, 211, 230, 209, 189].contains(&at) { 0x80 } else { 1 }));
        assert!(shut.iter().all(|(_, way)| *way == 0x80));
        // No cell is asked for twice on a map this small, and it ends.
        write(chip, &[0x06, 3, 2]);
        assert_eq!(ways(chip, (0, 255), |_| (false, 1)).len(), 5);
        write(chip, &[0x06, 0, 0]);
        assert_eq!(ways(chip, (0, 255), |_| (false, 1)), []);
    }

    /// Tells the chip of a battle's objects with the view at 100, 50: each a list, place and address.
    fn show(chip: &mut Dsp3, objects: &[(u16, i16, i16, u16)]) {
        write(chip, &[0x02]);
        write_words(chip, &[100, 50]);
        for &(list, x, y, at) in objects {
            write_words(chip, &[list, x as u16, y as u16]);
            assert_eq!(read_words(chip, 3), [0, (x - 100) as u16, (y - 50) as u16]);
            write_words(chip, &[at]);
        }
        write_words(chip, &[0xFFFF]);
        assert!(over(chip));
    }

    #[test]
    fn objects_move_with_the_view() {
        let chip = &mut Dsp3::default();
        write(chip, &[0x10]);
        write_words(chip, &[2, 32, 0xFFFF]);
        assert!(over(chip));
        write(chip, &[0x02]);
        write_words(chip, &[100, 50]);
        let mut place = |x: i16, y: i16| {
            write_words(chip, &[0, x as u16, y as u16]);
            let hidden = read_words(chip, 1)[0] & 0x8000 != 0;
            let x = read_words(chip, 1)[0] as i16;
            if !hidden {
                read(chip, 2);
                write_words(chip, &[0x4100]);
            }
            (x, !hidden)
        };
        for (at, result) in [
            ((68, 18), (-32, true)),
            ((67, 18), (-33, false)),
            ((68, 17), (-32, false)),
            ((387, 305), (287, true)),
            ((388, 305), (288, false)),
            ((387, 306), (287, false)),
            ((611, 50), (511, false)),
            // Past half of the arena it is nearer from the other side.
            ((612, 50), (-512, false)),
            ((-412, 50), (-512, false)),
            ((-413, 50), (511, false)),
        ] {
            assert_eq!(place(at.0, at.1), result, "{at:?}");
        }
        write_words(chip, &[0xFFFF]);
        assert!(over(chip));
        assert_eq!(chip.objects.len(), 2);
    }

    #[test]
    fn near_objects_are_told_in_pairs() {
        let chip = &mut Dsp3::default();
        show(chip, &[
            (0, 150, 100, 0x4100),
            (2, 200, 100, 0x4200),
            (2, 150 + 0x90, 100, 0x4300),
            (4, 160, 100, 0x0400),
            (6, 170, 110, 0x4500),
            (6, 170, 110, 0x0600),
        ]);
        let mut pairs = |lists: u16, count| {
            write(chip, &[0x0C]);
            write_words(chip, &[lists]);
            let words = read_words(chip, count);
            assert!(over(chip));
            words
        };
        assert_eq!(pairs(0, 4), [0x100, 0x200, 0, 0]);
        assert_eq!(pairs(2, 5), [0x100, 0x500, 0x600, 0, 0]);
        assert_eq!(pairs(4, 5), [0x400, 0x200, 0x300, 0, 0]);
        assert_eq!(pairs(6, 5), [0x400, 0x500, 0x600, 0, 0]);
        // Nearness is up to $8F each way.
        show(chip, &[(0, 100, 60, 0x4100), (2, 100 + 0x8F, 60 + 0x8F, 0x4200), (2, 100, 60 + 0x90, 0x4300)]);
        write(chip, &[0x0C, 0, 0]);
        assert_eq!(read_words(chip, 4), [0x100, 0x200, 0, 0]);
        // There is no room for more than so many.
        show(chip, &[(0, 150, 100, 0x4100); OBJECTS + 1]);
        assert_eq!(chip.objects.len(), OBJECTS);
        show(chip, &[]);
        write(chip, &[0x0C, 0, 0]);
        assert_eq!(read_words(chip, 1), [0]);
        assert!(over(chip));
    }

    #[test]
    fn the_nearest_object_is_found() {
        let chip = &mut Dsp3::default();
        show(chip, &[(2, 200, 100, 0x4200), (2, 160, 120, 0x4300), (2, 150, 100, 0x0400), (0, 150, 100, 0x4500)]);
        for (list, answer) in [(2, [0x300, 30]), (0, [0x500, 0]), (4, [0, 0xFFFF])] {
            write(chip, &[0x1C]);
            write_words(chip, &[list, 50, 100]);
            assert_eq!(read_words(chip, 2), answer);
            assert!(over(chip));
        }
    }

    #[test]
    fn products_and_turns() {
        let chip = &mut Dsp3::default();
        write(chip, &[0x00]);
        write_words(chip, &[0xFFFF, 0xFFFE]);
        assert_eq!(read_words(chip, 2), [2, 0xFFFD]);
        for (angle, x, y, row, column) in [
            (0, 100, -7, -7, 100),
            (16, 100, 0, 71, 71),
            (32, 100, 7, 100, -7),
            (64, 100, 7, -7, -100),
        ] {
            write(chip, &[0x01]);
            write_words(chip, &[angle, x as u16, y as u16]);
            assert_eq!(read_words(chip, 2), [row as u16, column as u16], "{angle}");
            assert!(over(chip));
        }
    }

    #[test]
    fn the_boot_tests_have_answers() {
        let chip = &mut Dsp3::default();
        for (command, words) in [(0x2F, 1), (0x0F, 1), (0x1F, 0x400)] {
            write(chip, &[command, 0, 0]);
            read_words(chip, words);
            assert!(over(chip));
        }
        // Unknown ones do nothing.
        write(chip, &[0x04]);
        assert!(over(chip));
    }

    #[test]
    fn a_state_amid_a_command_goes_on() {
        use intact_state::{Layout, Reader, Snapshot};
        let archive = stream("0000000000000001 0000000000000010 00 001000001 0 000 000 000 000 00 0 00 0");
        let mut unpacking = vec![0x38];
        unpacking.extend(archive[..3].iter().flat_map(|w| w.to_le_bytes()));
        unpacking.push(archive[3] as u8);
        for (bytes, reads, more) in [
            (unpacking, 0, vec![(archive[3] >> 8) as u8]),
            (vec![0x1E, 0, 1], 1, vec![0, 3]),
            (vec![0x02, 0, 0, 0, 0, 2, 0, 5, 0, 5, 0], 6, vec![0, 0x41, 0xFF, 0xFF, 0x1C, 2, 0, 5, 0, 5, 0]),
            (vec![0x18, 1, 0, 1, 2, 3], 0, vec![4, 5, 6, 7, 8]),
        ] {
            let mut chip = Dsp3::default();
            write(&mut chip, &[0x06, 5, 5, 0x3E, 2, 2]);
            read(&mut chip, 2);
            write(&mut chip, &bytes);
            read(&mut chip, reads);
            let mut state = Vec::new();
            chip.save_to(&mut state);
            let mut layout = String::new();
            Dsp3::layout(&mut layout);
            let mut other = Dsp3::default();
            other.load_from(&mut Reader::new(&state), &Layout::parse(&layout).unwrap()).unwrap();
            let results = [chip, other].map(|mut chip| {
                assert!(chip.command.is_some());
                let rest = chip.output.len() - chip.taken as usize;
                let mut out = read(&mut chip, rest);
                write(&mut chip, &more);
                let rest = chip.output.len();
                assert!(rest > 0);
                out.extend(read(&mut chip, rest));
                out
            });
            assert_eq!(results[0], results[1]);
        }
    }

    #[test]
    fn states_it_cannot_be_in_are_refused() {
        let broken: [fn(&mut Dsp3); 7] = [
            |chip| chip.want = 2,
            |chip| chip.command = Some(0x03),
            |chip| (chip.command, chip.want) = (Some(0x03), 3),
            |chip| (chip.board.width, chip.board.height) = (3, 3),
            |chip| chip.output.push(0),
            |chip| chip.taken = 1,
            |chip| (chip.command, chip.want, chip.unpack.part) = (Some(0x38), 2, Part::Code),
        ];
        for (i, spoil) in broken.iter().enumerate() {
            let mut chip = Dsp3::default();
            assert!(chip.sane());
            spoil(&mut chip);
            assert!(!chip.sane(), "{i}");
        }
    }

    #[test]
    fn any_bytes_leave_it_sane() {
        // A simple generator, that also reads now and then.
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(0x41C6_4E6D).wrapping_add(12345);
            (seed >> 16) as u8
        };
        for _ in 0..300 {
            let chip = &mut Dsp3::default();
            for _ in 0..2000 {
                let commands = [
                    0x38, 0x18, 0x1E, 0x02, 0x06, 0x0C, 0x1C, 0x3E, 0x07, 0x10, 0x00, 0x01, 0x03, 0x0F, 0x2F, 0x04,
                ];
                match next() % 4 {
                    0 if chip.command.is_none() => chip.write_dr(commands[next() as usize % commands.len()]),
                    // Small numbers keep the maps small.
                    0 | 1 => chip.write_dr(next() & 0x1F),
                    2 => chip.write_dr(next() & next()),
                    _ => {
                        chip.read_dr();
                    }
                }
                assert!(chip.sane());
            }
        }
    }

    #[test]
    fn unpacking_takes_its_time() {
        let chip = &mut Dsp3::default();
        chip.run(1000);
        write(chip, &[0x38]);
        assert_eq!(chip.read_sr(), 0xC0);
        // The first word is a count: 16 bits.
        write(chip, &[6, 0]);
        assert_eq!(chip.read_sr(), 0x40);
        let took = crate::chip::dsp1::master(10 + 16 * 4);
        chip.run(1000 + took - 1);
        assert_eq!(chip.read_sr(), 0x40);
        chip.run(1000 + took);
        assert_eq!(chip.read_sr(), 0xC0);
    }
}
