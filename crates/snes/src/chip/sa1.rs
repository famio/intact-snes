//! The SA-1: a second 65C816 at 10.74 MHz on the cartridge, with 2 KiB of its own fast RAM
//! (I-RAM), the board's battery RAM (BW-RAM) shared with the console, a mappable ROM ("Super
//! MMC"), a timer, DMA with character conversion, a multiplier/divider and a bit-stream reader.
//! After fullsnes's "SNES Cart SA-1" chapters.

use crate::cpu::{Bus, Cpu};

/// Master clocks of one SA-1 cycle: it runs at half the master clock.
const CYCLE: u64 = 2;

/// How far a catch-up on nothing but time stays behind the console's clock: hardly an instruction
/// takes longer, so each one that runs has all the console did meanwhile to go by, wherever the
/// catch-ups fall. (One whose data a DMA holds up does take longer: what it does after is early.)
pub const LAG: u64 = 72;

/// Master clocks 64 KiB take at the slower rate.
const LONGEST_DMA: u64 = 0x1_0000 * 2 * CYCLE;

/// How far back the ROM may have been read ahead.
const BACK: u64 = 16;

/// Places of the console's bus kept: more than it can go to in the time between two catch-ups.
const HELD: usize = 64;

/// The cartridge memory the console's bus is on. The address stays there through the cycles the
/// console doesn't read in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum On {
    Elsewhere,
    Rom,
    BwRam,
    IRam,
    /// I-RAM in a DMA, whose cycles are longer than the CPU's there.
    IRamDma,
    /// The ROM at the fast speed, which the SA-1 can't fit between: it stops.
    FastRom,
}

impl On {
    /// What the console reaches at `addr`, by its CPU or by DMA; `fast` if the page is a fast one.
    pub fn at(addr: u32, cpu: bool, fast: bool) -> Self {
        let rom = if cpu && fast { Self::FastRom } else { Self::Rom };
        match ((addr >> 16) as u8, addr as u16) {
            (0x00..=0x3F | 0x80..=0xBF, 0x3000..=0x37FF) if cpu => Self::IRam,
            (0x00..=0x3F | 0x80..=0xBF, 0x3000..=0x37FF) => Self::IRamDma,
            (0x00..=0x3F | 0x80..=0xBF, 0x6000..=0x7FFF) | (0x40..=0x4F, _) => Self::BwRam,
            (0x00..=0x3F | 0x80..=0xBF, 0x8000..) | (0xC0.., _) => rom,
            _ => Self::Elsewhere,
        }
    }

    fn of(v: u64) -> Self {
        [Self::Elsewhere, Self::Rom, Self::BwRam, Self::IRam, Self::IRamDma, Self::FastRom][(v as usize & 7).min(5)]
    }
}

/// What the console does that says how the SA-1's time passes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    /// Its bus goes to a memory.
    To(On),
    /// It has the SA-1 run up to now (`System::sync_chip`).
    Sync,
    /// The same, to read its flags.
    Asks,
}

/// The console going round in a waiting loop that keeps coming to the cartridge, while the SA-1
/// waits too: a round of the one takes the other, which only passes time, from one of a few places
/// to the next. With the places known, rounds are steps in a table.
pub struct Dance {
    /// The console's moves in a round, by the clocks from its start, and how long the round is.
    pub moves: Vec<(u32, Move)>,
    pub clocks: u64,
    /// The memory its bus is on between two rounds.
    pub on: u32,
    /// For `Rounds::effects`: the SA-1 waits for the same thing yet.
    effects: u32,
    places: Vec<Place>,
}

/// Where the SA-1 is, its times all relative to the console's.
#[derive(Clone, PartialEq)]
struct Place {
    clock: u32,
    word_at: u32,
    held: [u32; PLACE_HELD],
    helds: u8,
    word: u32,
    data_word: u32,
    code: u32,
    bus: u8,
    jumped: bool,
    read_code: bool,
    idled: bool,
    cpu: Cpu,
    /// `Rounds::at`.
    at: Option<u8>,
    /// Where it is a round later, if that is known. Not compared (`Place::is`).
    next: Option<u8>,
}

const PLACE_HELD: usize = 16;

/// More than there are but in a loop that isn't one.
const PLACES: usize = 200;

impl Dance {
    pub fn new(moves: Vec<(u32, Move)>, clocks: u64, on: u32) -> Self {
        Self { moves, clocks, on, effects: 0, places: Vec::new() }
    }
}

pub struct Sa1 {
    pub cpu: Cpu,
    /// Master clocks the SA-1 has run to.
    pub clock: u64,
    pub iram: Box<[u8; 0x800]>,

    // Set by the console.
    /// CCNT ($2200): message, NMI, reset, wait, IRQ.
    ccnt: u8,
    sie: u8,
    crv: u16,
    cnv: u16,
    civ: u16,
    /// Super MMC banks C-F ($2220-$2223).
    pub mmc: [u8; 4],
    bmaps: u8,
    sbwe: u8,
    bwpa: u8,
    siwp: u8,

    // Set by the SA-1.
    scnt: u8,
    cie: u8,
    snv: u16,
    siv: u16,
    tmc: u8,
    hcnt: u16,
    vcnt: u16,
    bmap: u8,
    cbwe: u8,
    ciwp: u8,
    /// The last byte on the SA-1's data bus, which it reads where nothing answers.
    bus: u8,
    bbf: u8,

    // Interrupt flags: the console's (SFR bits 5, 7) and the SA-1's (CFR bits 4-7).
    snes_irq: bool,
    snes_char_irq: bool,
    sa1_nmi: bool,
    sa1_dma_irq: bool,
    sa1_timer_irq: bool,
    sa1_irq: bool,
    /// An NMI the SA-1 has yet to take.
    nmi_edge: bool,

    // Timer.
    h: u16,
    v: u16,
    /// Master clocks not yet a whole dot.
    dot_frac: u8,
    hcr: u16,
    vcr: u16,
    pub pal: bool,

    // DMA.
    dcnt: u8,
    cdma: u8,
    sda: u32,
    dda: u32,
    dtc: u16,
    brf: [u8; 16],
    /// Character conversion 2: the row of the tile being written, and which of the two
    /// tiles of the I-RAM buffer.
    cc2_line: u8,
    /// Character conversion 1 is on, between the console starting it and ending it.
    cc1_active: bool,

    // Arithmetic.
    mcnt: u8,
    ma: u16,
    mb: u16,
    mr: u64,
    overflow: bool,

    // Variable-length bits.
    vbd: u8,
    vaddr: u32,
    vbit: u8,

    // Waits: rules read out of the results Vitor Vilela's SnesSpeedTest gave on a console. Of
    // about 80, most come out to 0.1% and all to 1%.
    /// Where the console's bus has been and since when: `clock << 3 | On`, the latest last.
    held: [u64; HELD],
    helds: u8,
    /// The entry of `held` last looked at: where the bus was, since when and until when.
    spot: Spot,
    /// The next byte of code in line, and whether the last jump there still has to be paid for.
    code: u32,
    jumped: bool,
    /// Within an instruction: its opcode is yet to be read, and whether it is a jump.
    at_op: bool,
    leaves: bool,
    /// The ROM is read a word at a time, the next one of the code while the CPU takes the last:
    /// the word the CPU is in, and when it was there.
    word: u32,
    word_at: u64,
    /// The word of data read last.
    data_word: u32,
    /// The last cycle read code; the one before did, and the last was inside the CPU: a branch has
    /// its target by then.
    read_code: bool,
    idled: bool,
    /// When the DMA under way ends (0: none is), and the memories it keeps from the CPU.
    dma_end: u64,
    dma_rom: bool,
    dma_bwram: bool,

    /// When the instruction began, and up to when the timer has run.
    began: u64,
    timed: u64,
    /// Up to when `chase` has told where the bus goes, though the console is behind that.
    told: u64,
    rounds: Rounds,
}

/// A loop that waits for something: at a jump back with the registers it had the last time there,
/// and nothing done in between but reads that change nothing, the CPU goes round until the
/// console does something. How long a round takes goes by where in its cycle the console's bus is.
struct Rounds {
    /// Counts what the CPU does but such reads, and what the console does.
    effects: u32,
    /// Where the CPU was at the last jump back.
    cpu: Cpu,
    bus: u8,
    since: u32,
    /// It goes round, and only the console ends it.
    waits: bool,
    /// How a round's time passes, and the SA-1 at each of its instructions, the first at its head.
    steps: Vec<Step>,
    marks: Vec<Mark>,
    /// It is being written down.
    writing: bool,
    /// Which instruction of it the CPU is at, if it is known.
    at: Option<u8>,
    /// How long a round takes, by where the console's bus is all through it and how far into its
    /// cycle the round begins (`Sa1::phase`), and when the last word of the code came by its end.
    /// 0: not known.
    takes: [(u32, u32); PHASES],
    /// The same for the first instructions of a round each (`Taken`), and the steps they are of.
    each: Vec<Taken>,
    each_of: Vec<Step>,
}

/// How long an instruction takes with the console's bus staying where it is, and how long before
/// its end the last word of the code came: `KEPT` if none did. No clocks: not known.
#[derive(Clone, Copy, Default)]
struct Taken {
    clocks: u8,
    word: u8,
}

const KEPT: u8 = u8::MAX;

/// How many instructions of a round have their times in `Rounds::each`, and the entries of one: by
/// `Sa1::phase_at`, and by how long ago the last word of the code came, `BACK` or more being the same.
const EACH: usize = 8;
const AGES: usize = BACK as usize + 1;

/// Where the console's bus is, since when and until when: an entry of `held`, and the number of it.
#[derive(Clone, Copy)]
struct Spot {
    on: On,
    since: u64,
    end: u64,
    at: u8,
}

impl Spot {
    const NONE: Self = Self { on: On::Elsewhere, since: 0, end: 0, at: 0 };

    /// Goes to where the bus is at `clock`.
    #[inline(always)]
    fn go(&mut self, places: &[u64], clock: u64) {
        if clock < self.since || clock >= self.end {
            self.find(places, clock);
        }
    }

    #[inline]
    fn find(&mut self, places: &[u64], clock: u64) {
        // Mostly the next one, or the one before.
        let mut i = (self.at as usize).min(places.len() - 1);
        while i + 1 < places.len() && places[i + 1] >> 3 <= clock {
            i += 1;
        }
        while places[i] >> 3 > clock {
            if i == 0 {
                *self = Self { end: places[0] >> 3, ..Self::NONE };
                return;
            }
            i -= 1;
        }
        let end = places.get(i + 1).map_or(u64::MAX, |h| h >> 3);
        *self = Self { on: On::of(places[i]), since: places[i] >> 3, end, at: i as u8 };
    }

    /// When an access of `len` clocks to `memory` is done that could start at `from`. While the
    /// console is on that memory, it has the first 4 clocks of each of its cycles, and what the
    /// SA-1 does there must fit in the rest.
    #[inline(always)]
    fn shared(&mut self, places: &[u64], memory: On, mut from: u64, len: u64) -> u64 {
        loop {
            self.go(places, from);
            if self.on != memory && !(self.on == On::IRamDma && memory == On::IRam) {
                return from + len;
            }
            // From before the first entry on.
            let into = from.saturating_sub(self.since);
            let (period, into) = if self.on == On::IRam { (6, into % 6) } else { (8, into % 8) };
            let start = match into {
                0..4 => from + 4 - into,
                _ if into + len <= period => from,
                _ => from + period - into + 4,
            };
            if start < self.end {
                return start + len;
            }
            from = self.end;
        }
    }

    /// When a cycle that begins at `now` is over, the last word of the code having come at `word_at`.
    #[inline(always)]
    fn after(&mut self, places: &[u64], step: Step, now: u64, word_at: &mut u64) -> u64 {
        let from = match step {
            Step::Begin => return now,
            Step::Plain => return now + CYCLE,
            Step::IRam => return self.shared(places, On::IRam, now, CYCLE),
            Step::BwRam => return self.shared(places, On::BwRam, now, 2 * CYCLE),
            Step::Data => return self.shared(places, On::Rom, now, 2 * CYCLE),
            Step::Same => return (*word_at).max(now + CYCLE),
            // A branch's last cycle is inside the CPU, and the fetch is under way by then.
            Step::Jumped => now.saturating_sub(CYCLE),
            Step::Lands => now,
            Step::Next => (*word_at).max(now.saturating_sub(BACK)),
        };
        *word_at = self.shared(places, On::Rom, from, 2 * CYCLE);
        (*word_at).max(now + CYCLE)
    }
}

/// The SA-1 before an instruction of a waiting loop, but for the clock and `word_at`.
#[derive(Clone, PartialEq)]
struct Mark {
    /// Where its cycles begin in `Rounds::steps`.
    step: usize,
    cpu: Cpu,
    bus: u8,
    word: u32,
    data_word: u32,
    code: u32,
    jumped: bool,
    idled: bool,
    read_code: bool,
}

const PHASES: usize = 5 * 8;

/// The most instructions of a waiting loop looked at.
const LONGEST_ROUND: usize = 40;

impl Rounds {
    fn new() -> Self {
        Self {
            effects: 0,
            cpu: Cpu::new(),
            bus: 0,
            since: 0,
            waits: false,
            steps: Vec::new(),
            marks: Vec::new(),
            writing: false,
            at: None,
            takes: [(0, 0); PHASES],
            each: Vec::new(),
            each_of: Vec::new(),
        }
    }
}

/// A cycle, by what its length depends on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    /// An instruction begins.
    Begin,
    /// Code: the first word after a jump, fetched since the cycle before or from now on, the next
    /// word, or the same one.
    Jumped,
    Lands,
    Next,
    Same,
    /// A word of data in the ROM.
    Data,
    IRam,
    BwRam,
    /// Nothing the console could be on.
    Plain,
}

crate::state::snapshot!(Sa1 {
    cpu: Cpu,
    clock: u64,
    iram: Box<[u8; 0x800]>,
    ccnt: u8,
    sie: u8,
    crv: u16,
    cnv: u16,
    civ: u16,
    mmc: [u8; 4],
    bmaps: u8,
    sbwe: u8,
    bwpa: u8,
    siwp: u8,
    scnt: u8,
    cie: u8,
    snv: u16,
    siv: u16,
    tmc: u8,
    hcnt: u16,
    vcnt: u16,
    bmap: u8,
    cbwe: u8,
    ciwp: u8,
    bus: u8,
    bbf: u8,
    snes_irq: bool,
    snes_char_irq: bool,
    sa1_nmi: bool,
    sa1_dma_irq: bool,
    sa1_timer_irq: bool,
    sa1_irq: bool,
    nmi_edge: bool,
    h: u16,
    v: u16,
    dot_frac: u8,
    hcr: u16,
    vcr: u16,
    dcnt: u8,
    cdma: u8,
    sda: u32,
    dda: u32,
    dtc: u16,
    brf: [u8; 16],
    cc2_line: u8,
    cc1_active: bool,
    mcnt: u8,
    ma: u16,
    mb: u16,
    mr: u64,
    overflow: bool,
    vbd: u8,
    vaddr: u32,
    vbit: u8,
    held: [u64; HELD],
    helds: u8,
    code: u32,
    jumped: bool,
    word: u32,
    word_at: u64,
    data_word: u32,
    read_code: bool,
    idled: bool,
    dma_end: u64,
    dma_rom: bool,
    dma_bwram: bool,
} skip { pal, spot, at_op, leaves, began, timed, told, rounds });

impl Default for Sa1 {
    fn default() -> Self {
        Self {
            cpu: Cpu::new(),
            clock: 0,
            iram: Box::new([0; 0x800]),
            ccnt: 0x20,
            sie: 0,
            crv: 0,
            cnv: 0,
            civ: 0,
            mmc: [0, 1, 2, 3],
            bmaps: 0,
            sbwe: 0,
            bwpa: 0xFF,
            siwp: 0,
            scnt: 0,
            cie: 0,
            snv: 0,
            siv: 0,
            tmc: 0,
            hcnt: 0,
            vcnt: 0,
            bmap: 0,
            cbwe: 0,
            ciwp: 0,
            bus: 0,
            bbf: 0,
            snes_irq: false,
            snes_char_irq: false,
            sa1_nmi: false,
            sa1_dma_irq: false,
            sa1_timer_irq: false,
            sa1_irq: false,
            nmi_edge: false,
            h: 0,
            v: 0,
            dot_frac: 0,
            hcr: 0,
            vcr: 0,
            pal: false,
            dcnt: 0,
            cdma: 0,
            sda: 0,
            dda: 0,
            dtc: 0,
            brf: [0; 16],
            cc2_line: 0,
            cc1_active: false,
            mcnt: 0,
            ma: 0,
            mb: 0,
            mr: 0,
            overflow: false,
            vbd: 0,
            vaddr: 0,
            vbit: 0,
            held: [0; HELD],
            helds: 1,
            spot: Spot::NONE,
            code: 0,
            jumped: true,
            at_op: false,
            leaves: false,
            word: 0,
            word_at: 0,
            data_word: u32::MAX,
            read_code: false,
            idled: false,
            dma_end: 0,
            dma_rom: false,
            dma_bwram: false,
            began: 0,
            timed: 0,
            told: 0,
            rounds: Rounds::new(),
        }
    }
}

/// What the cartridge's memory is, to the SA-1 and to the console alike.
pub struct Mem<'a> {
    pub rom: &'a [u8],
    pub bwram: &'a mut [u8],
    /// Bumped whenever BW-RAM changes, for the battery save.
    pub generation: &'a mut u64,
}

fn bw(bwram: &[u8], offset: u32) -> Option<usize> {
    if bwram.is_empty() {
        return None;
    }
    Some(offset as usize % bwram.len())
}

impl Mem<'_> {
    fn bw_read(&self, offset: u32) -> Option<u8> {
        bw(self.bwram, offset).map(|i| self.bwram[i])
    }

    fn bw_write(&mut self, offset: u32, v: u8) {
        if let Some(i) = bw(self.bwram, offset)
            && self.bwram[i] != v
        {
            self.bwram[i] = v;
            *self.generation += 1;
        }
    }
}

impl Dance {
    /// The number of a place, a new one if it isn't there yet and there is room.
    fn find(&mut self, place: Place) -> Option<usize> {
        let same = |p: &Place| p.clock == place.clock && Place { next: None, ..p.clone() } == place;
        if let Some(at) = self.places.iter().position(same) {
            return Some(at);
        }
        if self.places.len() == PLACES {
            return None;
        }
        self.places.push(place);
        Some(self.places.len() - 1)
    }
}

impl Sa1 {
    pub fn new(pal: bool) -> Self {
        Self { pal, ..Self::default() }
    }

    /// The ROM offset of a CPU address in banks $00-$3F, $80-$BF ($8000 up) or $C0-$FF, through
    /// the Super MMC.
    pub fn rom_offset(&self, addr: u32) -> u32 {
        let bank = (addr >> 16) as u8;
        if bank >= 0xC0 {
            let block = self.mmc[((bank >> 4) & 3) as usize] as u32 & 7;
            return block << 20 | ((bank & 0x0F) as u32) << 16 | (addr & 0xFFFF);
        }
        // LoROM: $00-$1F C, $20-$3F D, $80-$9F E, $A0-$BF F.
        let which = (((bank & 0x80) >> 6) | ((bank & 0x20) >> 5)) as usize;
        let reg = self.mmc[which];
        let block = if reg & 0x80 != 0 { reg as u32 & 7 } else { which as u32 };
        block << 20 | ((bank & 0x1F) as u32) << 15 | (addr & 0x7FFF)
    }

    #[inline(always)]
    fn rom(&self, mem: &Mem, addr: u32) -> u8 {
        let o = self.rom_offset(addr);
        if let Some(v) = mem.rom.get(o as usize) {
            return *v;
        }
        let o = crate::cart::rom_offset(mem.rom.len(), o) as usize;
        mem.rom.get(o).copied().unwrap_or(0)
    }

    /// The console's IRQ line.
    pub fn snes_irq_line(&self) -> bool {
        (self.snes_irq && self.sie & 0x80 != 0) || (self.snes_char_irq && self.sie & 0x20 != 0)
    }

    fn sa1_irq_line(&self) -> bool {
        (self.sa1_irq && self.cie & 0x80 != 0)
            || (self.sa1_timer_irq && self.cie & 0x40 != 0)
            || (self.sa1_dma_irq && self.cie & 0x20 != 0)
    }

    fn halted(&self) -> bool {
        self.ccnt & 0x60 != 0
    }

    /// Whether the SA-1 does nothing until the console does something to it, though its clock runs.
    pub fn waits(&self) -> bool {
        self.tmc & 3 == 0 && self.dma_end == 0 && (self.halted() || self.rounds.waits && self.rounds.since == self.rounds.effects)
    }

    /// Whether it has to catch up before the console's bus goes elsewhere once more.
    pub fn full(&self) -> bool {
        self.helds as usize == HELD
    }

    /// Runs the SA-1 up to master clock `until`.
    pub fn run(&mut self, mem: &mut Mem, until: u64) {
        self.timed = self.clock;
        let mut cpu = std::mem::take(&mut self.cpu);
        while self.clock < until {
            self.began = self.clock;
            if self.halted() {
                self.clock = until;
            } else if let Some(end) = self.stopped_until(&cpu) {
                self.clock = end.min(until);
            } else if let Some(at) = self.known(&cpu) {
                self.go_round(&mut cpu, at, until);
            } else if let Some(end) = self.calm(until) {
                self.run_calm(&mut cpu, mem, end);
            } else {
                if self.rounds.writing && self.rounds.marks.len() == LONGEST_ROUND {
                    self.rounds.writing = false;
                    self.rounds.marks.clear();
                }
                if self.rounds.writing {
                    let mark = self.mark(&cpu, self.rounds.steps.len());
                    self.rounds.marks.push(mark);
                    self.rounds.steps.push(Step::Begin);
                }
                let pc = (cpu.pbr as u32) << 16 | cpu.pc as u32;
                self.jumped |= pc != self.code;
                self.code = pc;
                self.at_op = true;
                self.leaves = false;
                cpu.step(&mut Sa1Bus { sa1: self, mem });
                self.jumped |= self.leaves;
                if cpu.pc <= pc as u16 {
                    self.head(&cpu);
                }
            }
            if self.tmc & 3 != 0 {
                self.run_timer(self.clock);
            }
            if self.dma_end != 0 && self.clock >= self.dma_end {
                self.dma_end = 0;
                self.sa1_dma_irq = true;
                self.rounds.effects = self.rounds.effects.wrapping_add(1);
            }
        }
        self.run_timer(self.clock);
        self.cpu = cpu;
        // What the ROM may have been read ahead since is all that is looked back on.
        let past = self.places()[1..].iter().take_while(|h| (*h >> 3) + BACK <= self.clock).count();
        if past > 0 {
            let helds = self.helds as usize;
            self.held.copy_within(past..helds, 0);
            self.held[helds - past..helds].fill(0);
            self.helds -= past as u8;
            self.spot.at = self.spot.at.saturating_sub(past as u8);
        }
    }

    /// Until when instructions may begin that nothing the console or a DMA does holds up, before
    /// `until`: the console's bus is and stays away from the cartridge's memories.
    fn calm(&mut self, until: u64) -> Option<u64> {
        if self.tmc & 3 != 0 || self.dma_end != 0 || self.rounds.writing {
            return None;
        }
        let (on, since, end) = self.held(self.clock);
        let end = until.min(end.saturating_sub(LAG));
        (on == On::Elsewhere && since + BACK <= self.clock && self.clock < end).then_some(end)
    }

    /// Runs instructions in a calm stretch until `end`, or up to a jump back that may be a waiting
    /// loop's, or a write that may end the calm.
    fn run_calm(&mut self, cpu: &mut Cpu, mem: &mut Mem, end: u64) {
        let mut bus = Calm { bus: Sa1Bus { sa1: self, mem }, block: u32::MAX, base: 0, over: false };
        while bus.bus.sa1.clock < end && !bus.over {
            let sa1 = &mut *bus.bus.sa1;
            sa1.began = sa1.clock;
            let pc = (cpu.pbr as u32) << 16 | cpu.pc as u32;
            sa1.jumped |= pc != sa1.code;
            sa1.code = pc;
            sa1.at_op = true;
            sa1.leaves = false;
            cpu.step(&mut bus);
            let sa1 = &mut *bus.bus.sa1;
            sa1.jumped |= sa1.leaves;
            if cpu.pc <= pc as u16 {
                sa1.head(cpu);
                if sa1.rounds.writing || sa1.rounds.at.is_some() {
                    return;
                }
            }
        }
    }

    /// Goes with the console through `n` rounds of its loop, the first of them beginning at `now`.
    /// Whether it did: else nothing has happened. Only while it `waits`.
    pub fn dance(&mut self, mem: &mut Mem, dance: &mut Dance, now: u64, n: u64) -> bool {
        if !self.waits() || self.halted() {
            return false;
        }
        if dance.effects != self.rounds.effects {
            dance.effects = self.rounds.effects;
            dance.places.clear();
        }
        let (from, timer) = (self.clock, (self.h, self.v, self.dot_frac));
        let mut at = self.place(now).and_then(|place| dance.find(place));
        // Whether it is there itself, or only `at` says so.
        let mut there = true;
        for round in 0..n {
            let start = now + round * dance.clocks;
            if let Some(next) = at.and_then(|at| dance.places[at].next) {
                at = Some(next as usize);
                there = false;
                continue;
            }
            if let Some(at) = at
                && !there
            {
                self.go_to(&dance.places[at], start);
                there = true;
            }
            for &(after, step) in &dance.moves {
                let clock = start + after as u64;
                match step {
                    Move::To(on) => {
                        if self.full() {
                            self.run(mem, clock.saturating_sub(LAG));
                        }
                        self.hold(clock, on);
                    }
                    Move::Sync | Move::Asks => self.run(mem, clock),
                }
            }
            let next = self.place(start + dance.clocks).and_then(|place| dance.find(place));
            if let (Some(at), Some(next)) = (at, next) {
                dance.places[at].next = Some(next as u8);
            }
            at = next;
        }
        if let Some(at) = at
            && !there
        {
            self.go_to(&dance.places[at], now + n * dance.clocks);
        }
        (self.h, self.v, self.dot_frac) = timer;
        self.advance_timer(self.clock - from);
        true
    }

    /// Goes with the console through up to `n` rounds of a loop that waits for its flags, while they
    /// are `flags`. How many went by: with less, the console, at the start of a round, comes to
    /// other flags in it.
    pub fn chase(&mut self, mem: &mut Mem, moves: &[(u32, Move)], clocks: u64, now: u64, n: u64, flags: u8) -> u64 {
        for round in 0..n {
            for &(after, step) in moves {
                let clock = now + round * clocks + after as u64;
                match step {
                    Move::To(on) => self.hold(clock, on),
                    Move::Sync => self.run(mem, clock),
                    Move::Asks => {
                        self.run(mem, clock);
                        if self.flags() != flags {
                            // The console is still to come here, by the same places.
                            self.told = clock;
                            return round;
                        }
                    }
                }
            }
        }
        n
    }

    /// $2300, for a console that no interrupt tells of them.
    pub fn flags(&self) -> u8 {
        (self.scnt & 0x5F) | (self.snes_char_irq as u8) << 5 | (self.snes_irq as u8) << 7
    }

    /// Whether the console hears of the flags only by asking.
    pub fn asked(&self) -> bool {
        self.sie & 0xA0 == 0
    }

    /// Where it is, seen from the console's clock.
    fn place(&self, now: u64) -> Option<Place> {
        const FAR: u64 = 1 << 20;
        let places = self.places();
        let near = |t: u64| now.wrapping_sub(t).wrapping_add(FAR) < 2 * FAR;
        if places.len() > PLACE_HELD || !near(self.clock) || !near(self.word_at) || !near(places[0] >> 3) {
            return None;
        }
        let past = |t: u64| now.wrapping_sub(t) as u32;
        let mut held = [0; PLACE_HELD];
        for (to, h) in held.iter_mut().zip(places) {
            *to = past(h >> 3) << 3 | (h & 7) as u32;
        }
        Some(Place {
            clock: past(self.clock),
            word_at: past(self.word_at),
            held,
            helds: self.helds,
            word: self.word,
            data_word: self.data_word,
            code: self.code,
            bus: self.bus,
            jumped: self.jumped,
            read_code: self.read_code,
            idled: self.idled,
            cpu: self.cpu.clone(),
            at: self.rounds.at,
            next: None,
        })
    }

    /// Puts it where `place` says with the console at `now`.
    fn go_to(&mut self, place: &Place, now: u64) {
        let at = |past: i32| now.wrapping_sub(past as i64 as u64);
        self.clock = at(place.clock as i32);
        self.word_at = at(place.word_at as i32);
        self.helds = place.helds;
        self.held = [0; HELD];
        for (to, h) in self.held.iter_mut().zip(&place.held[..place.helds as usize]) {
            *to = at(*h as i32 >> 3) << 3 | (h & 7) as u64;
        }
        (self.word, self.data_word, self.code, self.bus) = (place.word, place.data_word, place.code, place.bus);
        (self.jumped, self.read_code, self.idled) = (place.jumped, place.read_code, place.idled);
        self.cpu.clone_from(&place.cpu);
        self.spot = Spot::NONE;
        self.rounds.at = place.at;
        if std::mem::take(&mut self.rounds.writing) {
            self.rounds.marks.clear();
        }
    }

    fn run_timer(&mut self, to: u64) {
        let clocks = to - self.timed;
        self.timed = to;
        self.advance_timer(clocks);
    }

    /// The CPU has jumped back: it may be at the head of a waiting loop.
    fn head(&mut self, cpu: &Cpu) {
        let rounds = &mut self.rounds;
        if rounds.effects != rounds.since || rounds.bus != self.bus || rounds.cpu != *cpu {
            rounds.since = rounds.effects;
            rounds.bus = self.bus;
            rounds.cpu.clone_from(cpu);
            rounds.waits = false;
            rounds.writing = false;
            rounds.marks.clear();
            return;
        }
        rounds.waits = true;
        let mark = self.mark(cpu, 0);
        let written = std::mem::take(&mut self.rounds.writing);
        if self.rounds.marks.first() == Some(&mark) && written {
            if self.waits() {
                self.rounds.at = Some(0);
                self.rounds.takes = [(0, 0); PHASES];
            }
        } else if self.rounds.marks.is_empty() || written {
            // It isn't known how the round before began, or not like this one.
            self.rounds.marks.clear();
            self.rounds.steps.clear();
            self.rounds.writing = true;
        } else {
            self.rounds.at = Some(0);
        }
    }

    fn mark(&self, cpu: &Cpu, step: usize) -> Mark {
        Mark {
            step,
            cpu: cpu.clone(),
            bus: self.bus,
            word: self.word,
            data_word: self.data_word,
            code: self.code,
            jumped: self.jumped,
            idled: self.idled,
            read_code: self.read_code,
        }
    }

    /// Which instruction of its waiting loop the CPU is at, if that is known.
    #[inline(always)]
    fn known(&mut self, cpu: &Cpu) -> Option<usize> {
        let at = self.rounds.at.take()? as usize;
        let mark = self.rounds.marks.get(at)?;
        (self.waits() && *mark == self.mark(cpu, mark.step)).then_some(at)
    }

    /// Goes round in a waiting loop, from instruction `at` of it on, with the time alone.
    #[inline(never)]
    fn go_round(&mut self, cpu: &mut Cpu, mut at: usize, until: u64) {
        let steps = std::mem::take(&mut self.rounds.steps);
        let marks = std::mem::take(&mut self.rounds.marks);
        // A round that begins with a jump doesn't go by `word_at`.
        let head = &marks[0];
        let jumped = head.jumped || head.code != (head.cpu.pbr as u32) << 16 | head.cpu.pc as u32;
        let mut each = std::mem::take(&mut self.rounds.each);
        if self.rounds.each_of != steps {
            self.rounds.each_of.clone_from(&steps);
            each.clear();
            each.resize(EACH * PHASES * AGES, Taken::default());
        }
        'rounds: loop {
            // The round's beginning, for `takes`.
            let mut whole = None;
            if at == 0 && jumped {
                self.pass_rounds(until);
                whole = self.phase(self.clock).map(|(phase, end)| (phase, self.clock, end));
            }
            while let Some(mark) = marks.get(at) {
                if self.clock >= until {
                    break 'rounds;
                }
                let (on, since, stays) = self.held(self.clock);
                if on == On::FastRom {
                    break 'rounds;
                }
                let (began, word) = (self.clock, self.word_at);
                // With all it looks back on since the bus came there, it goes by these alone.
                let place = (at < EACH && word <= began && since + CYCLE <= began && (word >= since || since + BACK <= began))
                    .then(|| (at * PHASES + Self::phase_at(on, began - since)) * AGES + (began - word).min(BACK) as usize);
                if let Some(taken) = place.and_then(|place| each.get(place))
                    && taken.clocks != 0
                    && began + taken.clocks as u64 <= stays
                {
                    self.clock += taken.clocks as u64;
                    if taken.word != KEPT {
                        self.word_at = self.clock - taken.word as u64;
                    }
                    at += 1;
                    continue;
                }
                let end = marks.get(at + 1).map_or(steps.len(), |next| next.step);
                let places = &self.held[..(self.helds as usize).clamp(1, HELD)];
                let (mut spot, mut clock, mut word_at) = (self.spot, self.clock, self.word_at);
                for &step in &steps[mark.step + 1..end] {
                    clock = spot.after(places, step, clock, &mut word_at);
                }
                (self.spot, self.clock, self.word_at) = (spot, clock, word_at);
                if let Some(taken) = place.and_then(|place| each.get_mut(place))
                    && clock <= stays
                    && clock - began < KEPT as u64
                {
                    let word = if word_at == word { KEPT } else { (clock - word_at) as u8 };
                    *taken = Taken { clocks: (clock - began) as u8, word };
                }
                at += 1;
            }
            at = 0;
            if let Some((phase, since, end)) = whole
                && self.clock + 2 * BACK <= end
            {
                self.rounds.takes[phase] = ((self.clock - since) as u32, self.clock.saturating_sub(self.word_at) as u32);
            }
        }
        let mark = &marks[at];
        cpu.clone_from(&mark.cpu);
        (self.bus, self.word, self.data_word, self.code) = (mark.bus, mark.word, mark.data_word, mark.code);
        (self.jumped, self.idled, self.read_code) = (mark.jumped, mark.idled, mark.read_code);
        self.rounds.steps = steps;
        self.rounds.marks = marks;
        self.rounds.each = each;
        self.rounds.at = Some(at as u8);
    }

    /// Lets go by all the rounds that are over by `until` and that the console's bus stays where it
    /// is in, as far as it is known how long they take.
    fn pass_rounds(&mut self, until: u64) {
        let Some((first, end)) = self.phase(self.clock) else { return };
        let last = until.min(end.saturating_sub(2 * BACK));
        let from = self.clock;
        let since = self.spot.since;
        let mut phase = first;
        loop {
            let (clocks, word) = self.rounds.takes[phase];
            if clocks == 0 || self.clock + clocks as u64 > last {
                return;
            }
            self.clock += clocks as u64;
            phase = Self::phase_at(self.spot.on, self.clock - since);
            if phase == first {
                // From here on it is the same again.
                let period = self.clock - from;
                self.clock += (last - self.clock) / period * period;
                self.word_at = self.clock - word as u64;
                // Less than such a period is left.
                while let (clocks @ 1.., word) = self.rounds.takes[phase]
                    && self.clock + clocks as u64 <= last
                {
                    self.clock += clocks as u64;
                    self.word_at = self.clock - word as u64;
                    phase = Self::phase_at(self.spot.on, self.clock - since);
                }
                return;
            }
            self.word_at = self.clock - word as u64;
        }
    }

    /// All that the time of a round beginning at `clock` goes by while the console's bus stays
    /// where it is, and until when it does. None if it matters where it was before, too.
    fn phase(&mut self, clock: u64) -> Option<(usize, u64)> {
        let (on, since, end) = self.held(clock);
        (on != On::FastRom && since + BACK <= clock).then(|| (Self::phase_at(on, clock - since), end))
    }

    fn phase_at(on: On, into: u64) -> usize {
        on as usize * 8
            + match on {
                On::Elsewhere | On::FastRom => 0,
                On::IRam => into % 6,
                _ => into % 8,
            } as usize
    }

    /// Whether a loaded state's times are ones there can be with the console at `clock`.
    pub fn sane(&self, clock: u64) -> bool {
        let near = |t: u64| t <= clock.saturating_add(4 * LONGEST_DMA);
        clock.saturating_sub(self.clock) < LONGEST_DMA
            && [self.clock, self.dma_end, self.word_at].into_iter().all(near)
            && self.places().is_sorted_by_key(|h| h >> 3)
            && self.places().last().is_none_or(|h| near(h >> 3))
            && (self.h as u64) < self.counts().0
            && (self.v as u64) < self.counts().1
            && self.vbit < 8
            && [self.sda, self.dda, self.vaddr].into_iter().all(|at| at <= 0xFF_FFFF)
    }

    /// After a state is loaded.
    pub fn loaded(&mut self) {
        self.told = 0;
        self.spot = Spot::NONE;
        self.helds = self.helds.clamp(1, HELD as u8);
        self.rounds = Rounds::new();
    }

    // Sharing the cartridge's memories with the console, which always goes first.

    /// The entries of `held` in use: there is always one.
    fn places(&self) -> &[u64] {
        &self.held[..(self.helds as usize).clamp(1, HELD)]
    }

    /// The console's bus is on `on` from `clock` on.
    pub fn hold(&mut self, clock: u64, on: On) {
        if clock < self.told {
            return;
        }
        if self.helds as usize == HELD {
            self.held.copy_within(1.., 0);
            self.helds -= 1;
        }
        self.held[self.helds as usize] = clock << 3 | on as u64;
        self.helds += 1;
        self.spot.end = self.spot.end.min(clock);
    }

    /// Which memory the console's bus is on at `clock`, since when and until when.
    #[inline(always)]
    fn held(&mut self, clock: u64) -> (On, u64, u64) {
        let places = &self.held[..(self.helds as usize).clamp(1, HELD)];
        self.spot.go(places, clock);
        (self.spot.on, self.spot.since, self.spot.end)
    }

    /// How long the SA-1's CPU can't go on: while the console is on the fast ROM, or a DMA on the
    /// memory the code is in.
    #[inline(always)]
    fn stopped_until(&mut self, cpu: &Cpu) -> Option<u64> {
        let (on, _, end) = self.held(self.clock);
        if on == On::FastRom {
            return Some(end);
        }
        // Code in a memory the DMA is on waits for its end.
        if self.dma_end <= self.clock {
            return None;
        }
        let code = On::at((cpu.pbr as u32) << 16 | cpu.pc as u32, true, false);
        let kept = (code == On::Rom && self.dma_rom) || (code == On::BwRam && self.dma_bwram);
        kept.then_some(self.dma_end)
    }

    /// The time a byte of ROM takes. The next word of the code is fetched while the CPU takes the
    /// last one, so code in line runs at a byte a cycle; a jump has to wait for its word, and so
    /// does data.
    fn rom_wait(&mut self, addr: u32) {
        if self.dma_rom {
            self.clock = self.clock.max(self.dma_end);
        }
        let word = addr >> 1;
        let step = if addr == self.code {
            let step = match (self.jumped, self.idled) {
                (true, true) => Step::Jumped,
                (true, false) => Step::Lands,
                _ if word != self.word => Step::Next,
                _ => Step::Same,
            };
            self.jumped = false;
            self.word = word;
            step
        } else if addr & 1 == 0 || word != self.data_word {
            self.data_word = word;
            Step::Data
        } else {
            self.data_word = u32::MAX;
            Step::Plain
        };
        self.pass(step);
    }

    /// A cycle goes by.
    #[inline(always)]
    fn pass(&mut self, step: Step) {
        if self.rounds.writing {
            self.rounds.steps.push(step);
        }
        self.clock = self.after(step);
    }

    /// When a cycle that begins now is over.
    #[inline(always)]
    fn after(&mut self, step: Step) -> u64 {
        let places = &self.held[..(self.helds as usize).clamp(1, HELD)];
        self.spot.after(places, step, self.clock, &mut self.word_at)
    }

    fn iram_wait(&mut self) {
        self.pass(Step::IRam);
    }

    fn bwram_wait(&mut self) {
        if self.dma_bwram {
            self.clock = self.clock.max(self.dma_end);
        }
        self.pass(Step::BwRam);
    }

    // The timer: H/V counts of dots (a dot is 4 master clocks), or a linear count.

    /// How far each of them counts.
    fn counts(&self) -> (u64, u64) {
        match (self.tmc & 0x80 != 0, self.pal) {
            (true, _) => (512, 512),
            (_, true) => (341, 312),
            _ => (341, 262),
        }
    }

    fn advance_timer(&mut self, clocks: u64) {
        let total = self.dot_frac as u64 + clocks;
        self.dot_frac = (total % 4) as u8;
        let mut dots = total / 4;
        if self.tmc & 3 == 0 && self.h as u64 + dots < 341 && self.v < 262 {
            self.h += dots as u16;
            return;
        }
        let (width, height) = self.counts();
        let watching = self.tmc & 3 != 0;
        if !watching {
            let pos = self.v as u64 * width + self.h as u64 + dots;
            self.h = (pos % width) as u16;
            self.v = ((pos / width) % height) as u16;
            return;
        }
        while dots > 0 {
            // Jump straight to the next dot that could match.
            let step = if self.tmc & 1 != 0 {
                let target = self.hcnt as u64 % width;
                (target + width - self.h as u64 - 1) % width + 1
            } else {
                width - self.h as u64
            };
            let step = step.min(dots);
            dots -= step;
            let pos = self.h as u64 + step;
            self.h = (pos % width) as u16;
            self.v = ((self.v as u64 + pos / width) % height) as u16;
            let h_ok = self.tmc & 1 == 0 || self.h == self.hcnt;
            let v_ok = self.tmc & 2 == 0 || self.v == self.vcnt;
            let at_target = if self.tmc & 1 != 0 { self.h == self.hcnt } else { self.h == 0 };
            if at_target && h_ok && v_ok {
                self.sa1_timer_irq = true;
            }
        }
    }

    // The console's side.

    /// A console read of `addr` on the cartridge's side or in $2200-$23FF / $3000-$37FF.
    pub fn snes_read(&mut self, mem: &mut Mem, addr: u32, open: u8) -> u8 {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0x40 == 0 {
            match a {
                0x2300 => return self.flags(),
                0x3000..=0x37FF => return self.iram[(a & 0x7FF) as usize],
                0x6000..=0x7FFF => {
                    if self.cc1_active {
                        return self.cc1_read(mem, (self.bmaps as u32 & 0x1F) * 0x2000 + (a as u32 & 0x1FFF));
                    }
                    return mem.bw_read((self.bmaps as u32 & 0x1F) * 0x2000 + (a as u32 & 0x1FFF)).unwrap_or(open);
                }
                0x8000..=0xFFFF => {
                    if bank & 0x7F == 0 {
                        if self.scnt & 0x10 != 0 && (a == 0xFFEA || a == 0xFFEB) {
                            return (self.snv >> ((a & 1) * 8)) as u8;
                        }
                        if self.scnt & 0x40 != 0 && (a == 0xFFEE || a == 0xFFEF) {
                            return (self.siv >> ((a & 1) * 8)) as u8;
                        }
                    }
                    return self.rom(mem, addr);
                }
                _ => return open,
            }
        }
        match bank {
            0x40..=0x4F => {
                let o = (addr & 0xF_FFFF) as u32;
                if self.cc1_active {
                    return self.cc1_read(mem, o);
                }
                mem.bw_read(o).unwrap_or(open)
            }
            0xC0..=0xFF => self.rom(mem, addr),
            _ => open,
        }
    }

    /// Whatever the SA-1 waits for may have come.
    pub fn wake(&mut self) {
        self.rounds.effects = self.rounds.effects.wrapping_add(1);
        self.rounds.waits = false;
        self.rounds.at = None;
    }

    /// Whether the console reads the ROM at `addr`, which is the same whatever the SA-1 does: not
    /// where its vectors may be.
    pub fn rom_only(addr: u32) -> bool {
        match ((addr >> 16) as u8, addr as u16) {
            (0x00 | 0x80, 0xFFEA..=0xFFEF) => false,
            (0x00..=0x3F | 0x80..=0xBF, 0x8000..) | (0xC0.., _) => true,
            _ => false,
        }
    }

    /// What the console reads at `addr`, if it is always the same until the console writes to the
    /// SA-1's side: its CPU waits, and reading does nothing.
    pub fn still(&self, bwram: &[u8], addr: u32) -> Option<u8> {
        let a = addr as u16;
        let io = addr & 0x40_0000 == 0;
        if !self.waits() || self.cc1_active {
            return None;
        }
        match ((addr >> 16) as u8, a) {
            (_, 0x2300) if io => Some((self.scnt & 0x5F) | (self.snes_char_irq as u8) << 5 | (self.snes_irq as u8) << 7),
            (_, 0x3000..=0x37FF) if io => Some(self.iram[(a & 0x7FF) as usize]),
            (_, 0x6000..=0x7FFF) if io => bw(bwram, (self.bmaps as u32 & 0x1F) * 0x2000 + (a as u32 & 0x1FFF)).map(|i| bwram[i]),
            (0x40..=0x4F, _) => bw(bwram, addr & 0xF_FFFF).map(|i| bwram[i]),
            _ => None,
        }
    }

    /// A console write; `true` when the ROM's mapping changed.
    pub fn snes_write(&mut self, mem: &mut Mem, addr: u32, v: u8) -> bool {
        self.wake();
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0x40 == 0 {
            match a {
                0x2200 => {
                    let was = self.ccnt;
                    self.ccnt = v;
                    if v & 0x80 != 0 {
                        self.sa1_irq = true;
                    }
                    if v & 0x10 != 0 {
                        self.sa1_nmi = true;
                        if self.cie & 0x10 != 0 {
                            self.nmi_edge = true;
                        }
                    }
                    if v & 0x20 != 0 {
                        // A reset takes back the SA-1's own write enables: measured for I-RAM
                        // (SA1RamProtectionTest), taken to be so for BW-RAM.
                        self.ciwp = 0;
                        self.cbwe = 0;
                    }
                    // Letting go of reset starts the SA-1 at its reset vector.
                    if was & 0x20 != 0 && v & 0x20 == 0 {
                        let mut cpu = Cpu::new();
                        cpu.reset(&mut Sa1Bus { sa1: self, mem });
                        self.cpu = cpu;
                    }
                }
                0x2201 => self.sie = v,
                0x2202 => {
                    if v & 0x80 != 0 {
                        self.snes_irq = false;
                    }
                    if v & 0x20 != 0 {
                        self.snes_char_irq = false;
                    }
                }
                0x2203 => self.crv = (self.crv & 0xFF00) | v as u16,
                0x2204 => self.crv = (self.crv & 0x00FF) | (v as u16) << 8,
                0x2205 => self.cnv = (self.cnv & 0xFF00) | v as u16,
                0x2206 => self.cnv = (self.cnv & 0x00FF) | (v as u16) << 8,
                0x2207 => self.civ = (self.civ & 0xFF00) | v as u16,
                0x2208 => self.civ = (self.civ & 0x00FF) | (v as u16) << 8,
                0x2220..=0x2223 => {
                    self.mmc[(a - 0x2220) as usize] = v;
                    return true;
                }
                0x2224 => self.bmaps = v,
                0x2226 => self.sbwe = v,
                0x2228 => self.bwpa = v,
                0x2229 => self.siwp = v,
                0x2231..=0x2237 => self.shared_write(mem, a, v, true),
                0x3000..=0x37FF => {
                    let o = a & 0x7FF;
                    if self.siwp & (1 << (o >> 8)) != 0 {
                        self.iram[o as usize] = v;
                    }
                }
                0x6000..=0x7FFF => {
                    let o = (self.bmaps as u32 & 0x1F) * 0x2000 + (a as u32 & 0x1FFF);
                    self.bw_write_checked(mem, o, v);
                }
                _ => {}
            }
            return false;
        }
        if (0x40..=0x4F).contains(&bank) {
            self.bw_write_checked(mem, addr & 0xF_FFFF, v);
        }
        false
    }

    /// Either side's enable opens the protected area to both. The area is counted in the 256 KiB
    /// the chip addresses, whatever RAM is there (absindx's SA1RamProtectionTest).
    fn bw_write_checked(&self, mem: &mut Mem, offset: u32, v: u8) {
        let protected = 0x100u32 << (self.bwpa & 0x0F);
        if (self.sbwe | self.cbwe) & 0x80 != 0 || offset & 0x3_FFFF >= protected {
            mem.bw_write(offset, v);
        }
    }

    /// The registers both sides write: character conversion and DMA addresses.
    fn shared_write(&mut self, mem: &mut Mem, a: u16, v: u8, from_snes: bool) {
        match a {
            0x2231 => {
                self.cdma = v;
                if v & 0x80 != 0 {
                    self.cc1_active = false;
                }
            }
            0x2232 => self.sda = (self.sda & 0xFFFF00) | v as u32,
            0x2233 => self.sda = (self.sda & 0xFF00FF) | (v as u32) << 8,
            0x2234 => self.sda = (self.sda & 0x00FFFF) | (v as u32) << 16,
            0x2235 => self.dda = (self.dda & 0xFFFF00) | v as u32,
            0x2236 => {
                self.dda = (self.dda & 0xFF00FF) | (v as u32) << 8;
                if self.dcnt & 0x80 != 0 {
                    if self.dcnt & 0x30 == 0x30 {
                        // Character conversion 1: the first tile is ready at once.
                        self.cc1_active = true;
                        self.snes_char_irq = true;
                    } else if self.dcnt & 0x20 == 0 && self.dcnt & 0x04 == 0 {
                        self.normal_dma(mem);
                    }
                }
            }
            0x2237 => {
                self.dda = (self.dda & 0x00FFFF) | (v as u32) << 16;
                if self.dcnt & 0xA4 == 0x84 {
                    self.normal_dma(mem);
                }
            }
            _ => {}
        }
        let _ = from_snes;
    }

    /// A DMA within the cartridge: the bytes are moved at once, and the end comes when it would.
    /// The CPU runs on meanwhile, but for the memories the DMA is on.
    fn normal_dma(&mut self, mem: &mut Mem) {
        // One asked for amid another comes after it; more than that isn't lined up, or done.
        if self.dma_end > self.clock + LONGEST_DMA {
            return;
        }
        let source = self.dcnt & 3;
        let to_bwram = self.dcnt & 4 != 0;
        let len = if self.dtc == 0 { 0x10000 } else { self.dtc as u32 };
        for i in 0..len {
            let v = match source {
                0 => self.rom(mem, self.sda.wrapping_add(i) & 0xFF_FFFF),
                1 => mem.bw_read((self.sda + i) & 0x3_FFFF).unwrap_or(0),
                2 => self.iram[((self.sda + i) & 0x7FF) as usize],
                _ => 0,
            };
            if to_bwram {
                if source != 1 {
                    mem.bw_write((self.dda + i) & 0x3_FFFF, v);
                }
            } else if source != 2 {
                self.iram[((self.dda + i) & 0x7FF) as usize] = v;
            }
        }
        // A byte a cycle from ROM to I-RAM, two otherwise.
        let per = if source == 0 && !to_bwram { 1 } else { 2 };
        let from = self.dma_end.max(self.clock);
        self.dma_end = from + len as u64 * per * CYCLE;
        self.dma_rom = source == 0;
        self.dma_bwram = source == 1 || to_bwram;
    }

    /// Bits per pixel of character conversion.
    fn cc_bpp(&self) -> u32 {
        match self.cdma & 3 {
            0 => 8,
            1 => 4,
            _ => 2,
        }
    }

    /// Character conversion 1: the console reads the bitmap in BW-RAM at `sda` as tiles. The
    /// byte at `offset` of that view comes out bit-planed.
    fn cc1_read(&self, mem: &Mem, offset: u32) -> u8 {
        let bpp = self.cc_bpp();
        let base = self.sda & 0x3_FFFF;
        let rel = (offset & 0x3_FFFF).wrapping_sub(base) & 0x3_FFFF;
        let per_char = 8 * bpp;
        let chars_per_line = 1u32 << ((self.cdma >> 2) & 7).min(5);
        let c = rel / per_char;
        let b = rel % per_char;
        let plane = (b / 16) * 2 + (b & 1);
        let row = (b % 16) / 2;
        let (cx, cy) = (c % chars_per_line, c / chars_per_line);
        let line_bytes = chars_per_line * bpp;
        let y = cy * 8 + row;
        let mut out = 0u8;
        for i in 0..8 {
            let x = cx * 8 + i;
            let bit = x * bpp;
            let at = base + y * line_bytes + bit / 8;
            let byte = mem.bw_read(at).unwrap_or(0) as u32;
            let pixel = (byte >> (bit % 8)) & ((1 << bpp) - 1);
            if pixel >> plane & 1 != 0 {
                out |= 0x80 >> i;
            }
        }
        out
    }

    /// Character conversion 2: a row of eight pixels written to BRF goes to the tile buffer in
    /// I-RAM.
    fn cc2_row(&mut self, half: usize) {
        let bpp = self.cc_bpp();
        let per_char = 8 * bpp;
        let row = (self.cc2_line & 7) as u32;
        let tile = ((self.cc2_line >> 3) & 1) as u32;
        let base = (self.dda & 0x7FF) + tile * per_char;
        let pixels = &self.brf[half * 8..half * 8 + 8];
        for plane in 0..bpp {
            let mut byte = 0u8;
            for (i, &p) in pixels.iter().enumerate() {
                if p >> plane & 1 != 0 {
                    byte |= 0x80 >> i;
                }
            }
            let at = base + (plane / 2) * 16 + row * 2 + (plane & 1);
            self.iram[(at & 0x7FF) as usize] = byte;
        }
        self.cc2_line = (self.cc2_line + 1) & 15;
    }

    // The SA-1's own side.

    fn sa1_read_io(&mut self, mem: &Mem, a: u16, open: u8) -> u8 {
        // The timer runs on, and the bits may.
        if matches!(a, 0x2302..=0x2305 | 0x230C..=0x230D) {
            self.run_timer(self.began);
            self.rounds.effects = self.rounds.effects.wrapping_add(1);
        }
        match a {
            0x2301 => {
                (self.ccnt & 0x0F)
                    | (self.sa1_nmi as u8) << 4
                    | (self.sa1_dma_irq as u8) << 5
                    | (self.sa1_timer_irq as u8) << 6
                    | (self.sa1_irq as u8) << 7
            }
            0x2302 => {
                self.hcr = self.h;
                self.vcr = self.v;
                self.hcr as u8
            }
            0x2303 => (self.hcr >> 8) as u8,
            0x2304 => self.vcr as u8,
            0x2305 => (self.vcr >> 8) as u8,
            0x2306..=0x230A => (self.mr >> ((a - 0x2306) * 8)) as u8,
            0x230B => (self.overflow as u8) << 7,
            0x230C => self.bits(mem) as u8,
            0x230D => {
                let v = (self.bits(mem) >> 8) as u8;
                if self.vbd & 0x80 != 0 {
                    self.advance_bits();
                }
                v
            }
            _ => open,
        }
    }

    fn bits(&self, mem: &Mem) -> u16 {
        let byte = |i: u32| self.rom(mem, (self.vaddr + i) & 0xFF_FFFF) as u32;
        let word = byte(0) | byte(1) << 8 | byte(2) << 16;
        (word >> self.vbit) as u16
    }

    fn advance_bits(&mut self) {
        let len = match self.vbd & 0x0F {
            0 => 16,
            n => n,
        };
        let pos = self.vbit as u32 + len as u32;
        self.vaddr = (self.vaddr + pos / 8) & 0xFF_FFFF;
        self.vbit = (pos % 8) as u8;
    }

    fn sa1_write_io(&mut self, mem: &mut Mem, a: u16, v: u8) {
        match a {
            0x2209 => {
                self.scnt = v;
                if v & 0x80 != 0 {
                    self.snes_irq = true;
                }
            }
            0x220A => {
                // Enabling the NMI with its flag up lets it through.
                if self.cie & 0x10 == 0 && v & 0x10 != 0 && self.sa1_nmi {
                    self.nmi_edge = true;
                }
                self.cie = v;
            }
            0x220B => {
                if v & 0x10 != 0 {
                    self.sa1_nmi = false;
                }
                if v & 0x20 != 0 {
                    self.sa1_dma_irq = false;
                }
                if v & 0x40 != 0 {
                    self.sa1_timer_irq = false;
                }
                if v & 0x80 != 0 {
                    self.sa1_irq = false;
                }
            }
            0x220C => self.snv = (self.snv & 0xFF00) | v as u16,
            0x220D => self.snv = (self.snv & 0x00FF) | (v as u16) << 8,
            0x220E => self.siv = (self.siv & 0xFF00) | v as u16,
            0x220F => self.siv = (self.siv & 0x00FF) | (v as u16) << 8,
            0x2210 => {
                self.run_timer(self.began);
                self.tmc = v;
                // From the linear count to dots: where that goes on isn't known, but it is in range.
                let (width, height) = self.counts();
                (self.h, self.v) = (self.h % width as u16, self.v % height as u16);
            }
            0x2211 => {
                self.run_timer(self.began);
                self.h = 0;
                self.v = 0;
            }
            0x2212 => self.hcnt = (self.hcnt & 0x100) | v as u16,
            0x2213 => self.hcnt = (self.hcnt & 0xFF) | (v as u16 & 1) << 8,
            0x2214 => self.vcnt = (self.vcnt & 0x100) | v as u16,
            0x2215 => self.vcnt = (self.vcnt & 0xFF) | (v as u16 & 1) << 8,
            0x2225 => self.bmap = v,
            0x2227 => self.cbwe = v,
            0x222A => self.ciwp = v,
            0x2230 => {
                self.dcnt = v;
                if v & 0x80 == 0 {
                    self.cc1_active = false;
                    // Off, it won't tell of its end.
                    self.dma_end = 0;
                }
                self.cc2_line = 0;
            }
            0x2231..=0x2237 => self.shared_write(mem, a, v, false),
            0x2238 => self.dtc = (self.dtc & 0xFF00) | v as u16,
            0x2239 => self.dtc = (self.dtc & 0x00FF) | (v as u16) << 8,
            0x223F => self.bbf = v,
            0x2240..=0x224F => {
                let i = (a & 0xF) as usize;
                self.brf[i] = v;
                if i & 7 == 7 && self.dcnt & 0xB0 == 0xA0 {
                    self.cc2_row(i >> 3);
                }
            }
            0x2250 => {
                self.mcnt = v;
                if v & 2 != 0 {
                    self.mr = 0;
                }
            }
            0x2251 => self.ma = (self.ma & 0xFF00) | v as u16,
            0x2252 => self.ma = (self.ma & 0x00FF) | (v as u16) << 8,
            0x2253 => self.mb = (self.mb & 0xFF00) | v as u16,
            0x2254 => {
                self.mb = (self.mb & 0x00FF) | (v as u16) << 8;
                self.arithmetic();
            }
            0x2258 => {
                self.vbd = v;
                if v & 0x80 == 0 {
                    self.advance_bits();
                }
            }
            0x2259 => self.vaddr = (self.vaddr & 0xFFFF00) | v as u32,
            0x225A => self.vaddr = (self.vaddr & 0xFF00FF) | (v as u32) << 8,
            0x225B => {
                // The ROM is read by words, and $2258 goes back to 0: length and mode are to be set
                // after the address (measured: sneslab's SA-1 Hardware Behavior).
                self.vaddr = (self.vaddr & 0x00FFFE) | (v as u32) << 16;
                self.vbit = 0;
                self.vbd = 0;
            }
            _ => {}
        }
    }

    fn arithmetic(&mut self) {
        let a = self.ma as i16 as i64;
        match self.mcnt & 3 {
            0 => {
                let p = a * self.mb as i16 as i64;
                self.mr = p as u64 & 0xFF_FFFF_FFFF;
            }
            1 => {
                // The size is divided, and the quotient alone takes the sign (measured:
                // sneslab's SA-1 Hardware Behavior).
                let size = (self.ma as i16).unsigned_abs();
                let (q, r) = if self.mb == 0 { (0xFFFF, size) } else { (size / self.mb, size % self.mb) };
                let q = if a < 0 { q.wrapping_neg() } else { q };
                self.mr = (r as u64) << 16 | q as u64;
                self.ma = 0;
            }
            _ => {
                let p = a * self.mb as i16 as i64;
                // The sum is 40 bits, signed.
                let sum = ((self.mr << 24) as i64 >> 24) + p;
                self.overflow = sum >> 39 != 0 && sum >> 39 != -1;
                self.mr = sum as u64 & 0xFF_FFFF_FFFF;
            }
        }
        self.mb = 0;
    }

    fn sa1_bw_offset(&self, a: u16) -> Bw {
        if self.bmap & 0x80 != 0 {
            Bw::Bitmap((self.bmap as u32 & 0x7F) * 0x2000 + (a as u32 & 0x1FFF))
        } else {
            Bw::Plain((self.bmap as u32 & 0x1F) * 0x2000 + (a as u32 & 0x1FFF))
        }
    }

    fn bitmap_read(&self, mem: &Mem, o: u32) -> u8 {
        if self.bbf & 0x80 != 0 {
            let byte = mem.bw_read(o >> 2).unwrap_or(0);
            (byte >> ((o & 3) * 2)) & 3
        } else {
            let byte = mem.bw_read(o >> 1).unwrap_or(0);
            (byte >> ((o & 1) * 4)) & 15
        }
    }

    fn bitmap_write(&self, mem: &mut Mem, o: u32, v: u8) {
        let (at, shift, mask) = if self.bbf & 0x80 != 0 {
            (o >> 2, (o & 3) * 2, 3u8)
        } else {
            (o >> 1, (o & 1) * 4, 15u8)
        };
        let old = mem.bw_read(at).unwrap_or(0);
        let new = (old & !(mask << shift)) | ((v & mask) << shift);
        self.bw_write_checked(mem, at, new);
    }
}

enum Bw {
    Plain(u32),
    Bitmap(u32),
}

/// The SA-1 CPU's view of the cartridge.
struct Sa1Bus<'a, 'b> {
    sa1: &'a mut Sa1,
    mem: &'a mut Mem<'b>,
}

impl Sa1Bus<'_, '_> {
    /// The value at `addr` and the cycles reaching it takes.
    fn access(&mut self, addr: u32, write: Option<u8>) -> u8 {
        let sa1 = &mut *self.sa1;
        let mem = &mut *self.mem;
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        let open = sa1.bus;
        if bank & 0x40 == 0 {
            match a {
                0x0000..=0x07FF | 0x3000..=0x37FF => {
                    sa1.iram_wait();
                    let o = a & 0x7FF;
                    if let Some(v) = write {
                        if sa1.ciwp & (1 << (o >> 8)) != 0 {
                            sa1.iram[o as usize] = v;
                        }
                        return v;
                    }
                    return sa1.iram[o as usize];
                }
                0x2200..=0x23FF => {
                    sa1.pass(Step::Plain);
                    if let Some(v) = write {
                        sa1.sa1_write_io(mem, a, v);
                        return v;
                    }
                    return sa1.sa1_read_io(mem, a, open);
                }
                0x6000..=0x7FFF => {
                    sa1.bwram_wait();
                    return match sa1.sa1_bw_offset(a) {
                        Bw::Plain(o) => match write {
                            Some(v) => {
                                sa1.bw_write_checked(mem, o, v);
                                v
                            }
                            None => mem.bw_read(o).unwrap_or(open),
                        },
                        Bw::Bitmap(o) => match write {
                            Some(v) => {
                                sa1.bitmap_write(mem, o, v);
                                v
                            }
                            None => sa1.bitmap_read(mem, o),
                        },
                    };
                }
                0x8000..=0xFFFF => {
                    if write.is_some() {
                        sa1.pass(Step::Plain);
                        return 0;
                    }
                    if bank == 0 {
                        let vector = match a {
                            0xFFEA | 0xFFEB => Some(sa1.cnv),
                            0xFFEE | 0xFFEF => Some(sa1.civ),
                            0xFFFC | 0xFFFD => Some(sa1.crv),
                            _ => None,
                        };
                        if let Some(v) = vector {
                            sa1.pass(Step::Plain);
                            return (v >> ((a & 1) * 8)) as u8;
                        }
                    }
                    sa1.rom_wait(addr);
                    return sa1.rom(mem, addr);
                }
                _ => {
                    sa1.pass(Step::Plain);
                    return open;
                }
            }
        }
        match bank {
            0x40..=0x5F => {
                sa1.bwram_wait();
                let o = addr & 0xF_FFFF;
                match write {
                    Some(v) => {
                        sa1.bw_write_checked(mem, o, v);
                        v
                    }
                    None => mem.bw_read(o).unwrap_or(open),
                }
            }
            0x60..=0x6F => {
                sa1.bwram_wait();
                let o = addr & 0xF_FFFF;
                match write {
                    Some(v) => {
                        sa1.bitmap_write(mem, o, v);
                        v
                    }
                    None => sa1.bitmap_read(mem, o),
                }
            }
            0xC0..=0xFF => {
                if write.is_some() {
                    sa1.pass(Step::Plain);
                    return 0;
                }
                sa1.rom_wait(addr);
                sa1.rom(mem, addr)
            }
            _ => {
                sa1.pass(Step::Plain);
                open
            }
        }
    }
}

/// The same in a calm stretch (`Sa1::calm`), where code and the I-RAM take what time they do with
/// nobody else there.
struct Calm<'a, 'b> {
    bus: Sa1Bus<'a, 'b>,
    /// The 32 KiB of the address space the code is in, and where in the ROM they are.
    block: u32,
    base: u32,
    /// An instruction has done what may end the calm.
    over: bool,
}

impl Calm<'_, '_> {
    /// The byte of code at `addr`, if it is an ordinary one in the ROM.
    #[inline(always)]
    fn code(&mut self, addr: u32) -> Option<u8> {
        if addr >> 15 != self.block {
            self.enter(addr);
        }
        // Bank 0's last bytes are vectors.
        if addr >> 5 == 0xFFFF >> 5 {
            return None;
        }
        self.bus.mem.rom.get((self.base | addr & 0x7FFF) as usize).copied()
    }

    #[inline(never)]
    fn enter(&mut self, addr: u32) {
        self.block = addr >> 15;
        let rom = addr & 0x40_8000 == 0x8000 || addr >= 0xC0_0000;
        // Past the ROM's end where there is none, or it is another's to find.
        self.base = if rom { self.bus.sa1.rom_offset(addr & !0x7FFF) } else { 1 << 31 };
    }
}

impl Bus for Calm<'_, '_> {
    #[inline]
    fn read(&mut self, addr: u32) -> u8 {
        if addr == self.bus.sa1.code
            && let Some(value) = self.code(addr)
        {
            let sa1 = &mut *self.bus.sa1;
            // As `Spot::after` has it.
            let (now, word) = (sa1.clock, addr >> 1);
            if sa1.jumped {
                sa1.word_at = if sa1.idled { now.saturating_sub(CYCLE) } else { now } + 2 * CYCLE;
                sa1.jumped = false;
            } else if word != sa1.word {
                sa1.word_at = sa1.word_at.max(now.saturating_sub(BACK)) + 2 * CYCLE;
            }
            sa1.word = word;
            sa1.clock = sa1.word_at.max(now + CYCLE);
            sa1.was_code(addr, value);
            return value;
        }
        if addr & 0x40_F800 == 0 {
            let sa1 = &mut *self.bus.sa1;
            sa1.clock += CYCLE;
            let value = sa1.iram[addr as usize & 0x7FF];
            sa1.bus = value;
            sa1.idled = false;
            sa1.read_code = false;
            if addr == sa1.code {
                sa1.was_code(addr, value);
            }
            return value;
        }
        self.bus.read(addr)
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.over |= addr & 0x40_FE00 == 0x2200;
        self.bus.write(addr, value);
    }

    #[inline]
    fn idle(&mut self) {
        let sa1 = &mut *self.bus.sa1;
        sa1.clock += CYCLE;
        sa1.idled = std::mem::take(&mut sa1.read_code);
    }

    fn take_nmi(&mut self) -> bool {
        self.bus.take_nmi()
    }

    fn irq(&self) -> bool {
        self.bus.irq()
    }
}

impl Sa1 {
    /// `value` was the next byte of code, at `addr`.
    #[inline(always)]
    fn was_code(&mut self, addr: u32, value: u8) {
        // A jump may go to the very next byte.
        if self.at_op {
            self.at_op = false;
            self.leaves = matches!(
                value,
                0x00 | 0x02 | 0x20 | 0x22 | 0x40 | 0x4C | 0x5C | 0x60 | 0x6B | 0x6C | 0x7C | 0x80 | 0x82 | 0xDC | 0xFC
            );
        }
        self.bus = value;
        self.code = addr & 0xFF_0000 | (addr as u16).wrapping_add(1) as u32;
        self.idled = false;
        self.read_code = true;
    }
}

impl Bus for Sa1Bus<'_, '_> {
    fn read(&mut self, addr: u32) -> u8 {
        let value = self.access(addr, None);
        let sa1 = &mut *self.sa1;
        sa1.bus = value;
        sa1.idled = false;
        sa1.read_code = false;
        if addr == sa1.code {
            sa1.was_code(addr, value);
        }
        value
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.sa1.rounds.effects = self.sa1.rounds.effects.wrapping_add(1);
        self.access(addr, Some(value));
        self.sa1.bus = value;
        self.sa1.idled = false;
        self.sa1.read_code = false;
    }

    fn idle(&mut self) {
        self.sa1.pass(Step::Plain);
        self.sa1.idled = std::mem::take(&mut self.sa1.read_code);
    }

    fn take_nmi(&mut self) -> bool {
        if self.sa1.nmi_edge {
            self.sa1.rounds.effects = self.sa1.rounds.effects.wrapping_add(1);
        }
        std::mem::take(&mut self.sa1.nmi_edge)
    }

    fn irq(&self) -> bool {
        self.sa1.sa1_irq_line()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom_with(code: &[u8]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x10_0000];
        rom[..code.len()].copy_from_slice(code);
        rom
    }

    #[test]
    fn the_mmc_maps_lorom_and_hirom_blocks() {
        let mut sa1 = Sa1::default();
        assert_eq!(sa1.rom_offset(0x00_8000), 0);
        assert_eq!(sa1.rom_offset(0x01_8000), 0x8000);
        assert_eq!(sa1.rom_offset(0x20_8000), 0x10_0000);
        assert_eq!(sa1.rom_offset(0xC0_0000), 0);
        assert_eq!(sa1.rom_offset(0xD1_2345), 0x11_2345);
        sa1.mmc[0] = 0x84;
        assert_eq!(sa1.rom_offset(0x00_8000), 0x40_0000);
        sa1.mmc[0] = 0x04;
        assert_eq!(sa1.rom_offset(0x00_8000), 0);
        assert_eq!(sa1.rom_offset(0xC0_0000), 0x40_0000);
    }

    #[test]
    fn the_sa1_runs_from_its_reset_vector_and_signals_the_console() {
        // LDA #$80 ; STA $2209 ; STP
        let rom = rom_with(&[0xA9, 0x80, 0x8D, 0x09, 0x22, 0xDB]);
        let mut bwram = vec![0u8; 0x2000];
        let mut generation = 0;
        let mut mem = Mem { rom: &rom, bwram: &mut bwram, generation: &mut generation };
        let mut sa1 = Sa1::default();
        sa1.snes_write(&mut mem, 0x2201, 0x80);
        sa1.snes_write(&mut mem, 0x2203, 0x00);
        sa1.snes_write(&mut mem, 0x2204, 0x80);
        assert!(!sa1.snes_irq_line());
        sa1.snes_write(&mut mem, 0x2200, 0x00);
        sa1.run(&mut mem, 200);
        assert!(sa1.snes_irq_line());
        assert_eq!(sa1.snes_read(&mut mem, 0x2300, 0) & 0x80, 0x80);
        sa1.snes_write(&mut mem, 0x2202, 0x80);
        assert!(!sa1.snes_irq_line());
    }

    #[test]
    fn nothing_there_reads_as_the_last_byte_on_the_bus() {
        // LDA $230E ; STA $00 ; LDA $80230E ; STA $01 ; STP
        let rom = rom_with(&[0xAD, 0x0E, 0x23, 0x85, 0x00, 0xAF, 0x0E, 0x23, 0x80, 0x85, 0x01, 0xDB]);
        let mut generation = 0;
        let mut mem = Mem { rom: &rom, bwram: &mut [], generation: &mut generation };
        let mut sa1 = Sa1::default();
        sa1.snes_write(&mut mem, 0x2204, 0x80);
        sa1.snes_write(&mut mem, 0x2200, 0x00);
        sa1.ciwp = 0xFF;
        sa1.run(&mut mem, 200);
        assert_eq!(sa1.iram[..2], [0x23, 0x80]);
    }

    #[test]
    fn arithmetic_multiplies_divides_and_sums() {
        let rom = rom_with(&[]);
        let mut bwram = vec![];
        let mut generation = 0;
        let mut mem = Mem { rom: &rom, bwram: &mut bwram, generation: &mut generation };
        let mut sa1 = Sa1::default();
        let set = |sa1: &mut Sa1, mem: &mut Mem, mode: u8, a: i16, b: u16| {
            sa1.sa1_write_io(mem, 0x2250, mode);
            sa1.sa1_write_io(mem, 0x2251, a as u8);
            sa1.sa1_write_io(mem, 0x2252, (a as u16 >> 8) as u8);
            sa1.sa1_write_io(mem, 0x2253, b as u8);
            sa1.sa1_write_io(mem, 0x2254, (b >> 8) as u8);
        };
        set(&mut sa1, &mut mem, 0, -3, 7);
        assert_eq!(sa1.mr as u32 as i32, -21);
        // Dividend, divisor, quotient, remainder: all but the first and last measured on the chip
        // (sneslab's SA-1 Hardware Behavior).
        for (a, b, q, r) in [
            (0xFFF9, 2, 0xFFFD, 1),
            (0x87F8, 0xFFFB, 0, 0x7808),
            (0x87F8, 0, 1, 0x7808),
            (0x80F8, 0, 1, 0x7F08),
            (0x8000, 0, 1, 0x8000),
            (0x8000, 0x8000, 0xFFFF, 0),
            (0x8000, 0x492A, 0xFFFF, 0x36D6),
            (0x8000, 0x0101, 0xFF81, 0x0081),
            (1234, 0, 0xFFFF, 1234),
        ] {
            set(&mut sa1, &mut mem, 1, a as u16 as i16, b);
            assert_eq!((sa1.mr & 0xFFFF, sa1.mr >> 16), (q, r), "{a:04x} / {b:04x}");
        }
        set(&mut sa1, &mut mem, 2, 100, 3);
        sa1.sa1_write_io(&mut mem, 0x2250, 0);
        sa1.mcnt = 2;
        sa1.ma = 100;
        sa1.mb = 3;
        sa1.arithmetic();
        assert_eq!(sa1.mr, 600);
        // A sum below zero, and back above it, is no overflow; leaving 40 signed bits is.
        let mut sum = 0i64;
        sa1.sa1_write_io(&mut mem, 0x2250, 2);
        for (a, b) in [(-5, 1), (-300, 700), (10, 1), (0x7FFF, 0x7FFF)] {
            (sa1.ma, sa1.mb) = (a as i16 as u16, b);
            sa1.arithmetic();
            sum += a as i64 * b as i64;
            assert_eq!((sa1.mr, sa1.overflow), (sum as u64 & 0xFF_FFFF_FFFF, false));
        }
        sa1.sa1_write_io(&mut mem, 0x2250, 2);
        for n in 1..=512 {
            (sa1.ma, sa1.mb) = (0x8000, 0x8000);
            sa1.arithmetic();
            assert_eq!(sa1.overflow, n == 512, "2^30, {n} times");
        }
    }

    /// A byte that differs from its neighbours, for memory to be told apart by.
    fn own(i: usize) -> u8 {
        (i as u32).wrapping_mul(0x9E37_79B1).to_be_bytes()[0]
    }

    /// An eight-pixel row's bit planes, from its pixels.
    fn planes(pixels: [u8; 8]) -> [u8; 8] {
        std::array::from_fn(|p| pixels.iter().fold(0, |byte, v| byte << 1 | (v >> p & 1)))
    }

    #[test]
    fn dma_moves_between_every_pair() {
        let rom: Vec<u8> = (0..0x10_0000).map(own).collect();
        for (source, to_bwram) in [(0, false), (0, true), (1, false), (2, true)] {
            let mut bwram: Vec<u8> = (0..0x2000).map(|i| own(i + 0x20_0000)).collect();
            let before = bwram.clone();
            let mut generation = 0;
            let mut mem = Mem { rom: &rom, bwram: &mut bwram, generation: &mut generation };
            let mut sa1 = Sa1::default();
            *sa1.iram = std::array::from_fn(|i| own(i + 0x30_0000));
            let iram = sa1.iram.clone();
            // ROM by its HiROM address; 0x123 bytes from $0234 to $0456.
            let bank = if source == 0 { 0xC0 } else { 0 };
            let control = 0x80 | source | (to_bwram as u8) << 2;
            for (reg, v) in [(0x2230, control), (0x2232, 0x34), (0x2233, 0x02), (0x2234, bank)] {
                sa1.sa1_write_io(&mut mem, reg, v);
            }
            for (reg, v) in [(0x2238, 0x23), (0x2239, 0x01), (0x2235, 0x56), (0x2236, 0x04)] {
                sa1.sa1_write_io(&mut mem, reg, v);
            }
            assert_eq!(sa1.dma_end != 0, !to_bwram, "I-RAM starts at $2236, BW-RAM at $2237");
            if to_bwram {
                sa1.sa1_write_io(&mut mem, 0x2237, 0);
            }
            // The bytes are there; the end comes a cycle a byte later, or two.
            let took = 0x123 * if source == 0 && !to_bwram { 2 } else { 4 };
            assert!(!sa1.sa1_dma_irq);
            sa1.run(&mut mem, took - 2);
            assert!(!sa1.sa1_dma_irq);
            sa1.run(&mut mem, took);
            assert!(sa1.sa1_dma_irq);
            let from: &[u8] = [&rom[..], &before[..], &iram[..]][source as usize];
            let to = if to_bwram { &mem.bwram[..] } else { &sa1.iram[..] };
            assert_eq!(to[0x456..0x456 + 0x123], from[0x234..0x234 + 0x123]);
            let old = if to_bwram { &before[..] } else { &iram[..] };
            assert_eq!((&to[..0x456], &to[0x579..]), (&old[..0x456], &old[0x579..]));
        }
    }

    #[test]
    fn character_conversion_1_reads_a_bitmap_as_tiles() {
        for (depth, bpp) in [(0u8, 8usize), (1, 4), (2, 2)] {
            for width in 0..=5u8 {
                let chars = 1usize << width;
                let mut bwram: Vec<u8> = (0..0x10000).map(own).collect();
                let bitmap = bwram.clone();
                let mut generation = 0;
                let mut mem = Mem { rom: &[], bwram: &mut bwram, generation: &mut generation };
                let mut sa1 = Sa1::default();
                sa1.sa1_write_io(&mut mem, 0x2230, 0xB0);
                for (reg, v) in [(0x2231, width << 2 | depth), (0x2232, 0), (0x2233, 0x20), (0x2234, 0)] {
                    sa1.snes_write(&mut mem, reg, v);
                }
                sa1.snes_write(&mut mem, 0x2235, 0);
                sa1.snes_write(&mut mem, 0x2236, 0);
                assert_eq!(sa1.snes_read(&mut mem, 0x2300, 0) & 0x20, 0x20);
                // Two rows of tiles.
                for tile in 0..chars * 2 {
                    for y in 0..8 {
                        let pixel = |x: usize| {
                            let bit = ((tile / chars * 8 + y) * chars * 8 + tile % chars * 8 + x) * bpp;
                            bitmap[0x2000 + bit / 8] >> (bit % 8) & ((1u16 << bpp) - 1) as u8
                        };
                        let want = planes(std::array::from_fn(pixel));
                        for plane in 0..bpp {
                            let at = 0x2000 + tile * bpp * 8 + plane / 2 * 16 + y * 2 + plane % 2;
                            let got = sa1.snes_read(&mut mem, 0x40_0000 + at as u32, 0);
                            assert_eq!(got, want[plane], "{bpp} bpp, {chars} wide, tile {tile}, {y}, {plane}");
                        }
                    }
                }
                sa1.snes_write(&mut mem, 0x2231, 0x80);
                assert_eq!(sa1.snes_read(&mut mem, 0x40_2001, 0), bitmap[0x2001], "over: BW-RAM again");
            }
        }
    }

    #[test]
    fn character_conversion_2_fills_two_tiles_by_turns() {
        for (depth, bpp) in [(0u8, 8usize), (1, 4), (2, 2)] {
            let mut generation = 0;
            let mut mem = Mem { rom: &[], bwram: &mut [], generation: &mut generation };
            let mut sa1 = Sa1::default();
            for (reg, v) in [(0x2230, 0xA0), (0x2231, depth), (0x2235, 0), (0x2236, 0x02)] {
                sa1.sa1_write_io(&mut mem, reg, v);
            }
            for tile in 0..3 {
                let pixel = |y: usize, x: usize| own(tile * 64 + y * 8 + x);
                for y in 0..8 {
                    for x in 0..8 {
                        sa1.sa1_write_io(&mut mem, 0x2240 + (y % 2 * 8 + x) as u16, pixel(y, x));
                    }
                }
                for y in 0..8 {
                    let want = planes(std::array::from_fn(|x| pixel(y, x)));
                    for plane in 0..bpp {
                        let at = 0x200 + tile % 2 * bpp * 8 + plane / 2 * 16 + y * 2 + plane % 2;
                        assert_eq!(sa1.iram[at], want[plane], "{bpp} bpp, tile {tile}, {y}, {plane}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_bitmap_view_has_a_pixel_a_byte() {
        for (format, bpp) in [(0x00, 4), (0x80, 2)] {
            let mut bwram: Vec<u8> = (0..0x2000).map(own).collect();
            let mut want = bwram.clone();
            let mut generation = 0;
            let mut mem = Mem { rom: &[], bwram: &mut bwram, generation: &mut generation };
            let mut sa1 = Sa1::default();
            for (reg, v) in [(0x2227, 0x80), (0x223F, format), (0x2225, 0x81)] {
                sa1.sa1_write_io(&mut mem, reg, v);
            }
            let mask = (1u8 << bpp) - 1;
            for i in 0..0x100usize {
                // $6000 shows the second 8 KiB of $600000.
                for (addr, at) in [(0x60_0000 + i, i), (0x6000 + i, 0x2000 + i)] {
                    let (byte, shift) = (at * bpp / 8, at * bpp % 8);
                    let mut bus = Sa1Bus { sa1: &mut sa1, mem: &mut mem };
                    assert_eq!(bus.read(addr as u32), want[byte] >> shift & mask);
                    let v = own(at + 0x5000);
                    bus.write(addr as u32, v);
                    want[byte] = want[byte] & !(mask << shift) | (v & mask) << shift;
                    assert_eq!(bus.read(addr as u32), v & mask);
                }
            }
            assert_eq!(*mem.bwram, want[..]);
        }
    }

    #[test]
    fn the_timer_stays_in_range_when_its_count_changes() {
        let mut generation = 0;
        let mut mem = Mem { rom: &[], bwram: &mut [], generation: &mut generation };
        let mut sa1 = Sa1::default();
        sa1.sa1_write_io(&mut mem, 0x2210, 0x83);
        sa1.advance_timer((511 * 512 + 500) * 4);
        assert_eq!((sa1.h, sa1.v), (500, 511));
        assert!(sa1.sane(0));
        // To dots, watching for one that is before where it was.
        sa1.sa1_write_io(&mut mem, 0x2210, 0x01);
        assert!(sa1.sane(0));
        sa1.advance_timer(1000 * 4);
        assert!(sa1.h < 341 && sa1.v < 262);
        sa1.h = 400;
        assert!(!sa1.sane(0));
    }

    #[test]
    fn dmas_asked_for_again_and_again_dont_pile_up() {
        let mut generation = 0;
        let mut mem = Mem { rom: &[1; 0x8000], bwram: &mut [], generation: &mut generation };
        let mut sa1 = Sa1::default();
        for i in 0..1000 {
            sa1.dda = i;
            sa1.normal_dma(&mut mem);
        }
        assert!(sa1.dma_end <= 2 * LONGEST_DMA);
        assert!(sa1.sane(0));
    }

    #[test]
    fn the_timer_counts_dots_and_interrupts_where_asked() {
        // Mode, H, V, and the dots until it goes off after a restart, twice.
        for (mode, h, v, first, again) in [
            (0x01, 100, 7, 100, 341),
            (0x02, 100, 7, 7 * 341, 262 * 341),
            (0x03, 100, 7, 7 * 341 + 100, 262 * 341),
            (0x81, 100, 7, 100, 512),
            (0x83, 500, 300, 300 * 512 + 500, 512 * 512),
        ] {
            let mut generation = 0;
            let mut mem = Mem { rom: &[], bwram: &mut [], generation: &mut generation };
            let mut sa1 = Sa1::default();
            let [hl, hh] = u16::to_le_bytes(h);
            let [vl, vh] = u16::to_le_bytes(v);
            for (reg, v) in [(0x2212, hl), (0x2213, hh), (0x2214, vl), (0x2215, vh), (0x2210, mode), (0x2211, 0)] {
                sa1.sa1_write_io(&mut mem, reg, v);
            }
            for dots in [first, again] {
                sa1.advance_timer((dots - 1) * 4);
                assert_eq!(sa1.sa1_read_io(&mem, 0x2301, 0) & 0x40, 0, "mode {mode:02x}: too soon");
                sa1.advance_timer(4);
                assert_eq!(sa1.sa1_read_io(&mem, 0x2301, 0) & 0x40, 0x40, "mode {mode:02x}: at {dots}");
                sa1.sa1_write_io(&mut mem, 0x220B, 0x40);
            }
            let got = [0x2302, 0x2303, 0x2304, 0x2305].map(|a| sa1.sa1_read_io(&mem, a, 0));
            let at_h = if mode & 1 != 0 { h } else { 0 };
            assert_eq!(u16::from_le_bytes([got[0], got[1]]), at_h);
            if mode & 2 != 0 {
                assert_eq!(u16::from_le_bytes([got[2], got[3]]), v);
            }
        }
    }

    #[test]
    fn messages_and_interrupts_go_both_ways() {
        let mut generation = 0;
        let mut mem = Mem { rom: &[0; 0x8000], bwram: &mut [], generation: &mut generation };
        let mut sa1 = Sa1::default();
        // From the console: a message, an IRQ and an NMI, each let through by its own enable.
        sa1.snes_write(&mut mem, 0x2200, 0x9A);
        assert_eq!(sa1.sa1_read_io(&mem, 0x2301, 0), 0x9A);
        assert!(!sa1.sa1_irq_line() && !sa1.nmi_edge);
        sa1.sa1_write_io(&mut mem, 0x220A, 0x90);
        assert!(sa1.sa1_irq_line() && sa1.nmi_edge);
        sa1.sa1_write_io(&mut mem, 0x220B, 0x90);
        assert_eq!(sa1.sa1_read_io(&mem, 0x2301, 0), 0x0A);
        assert!(!sa1.sa1_irq_line());
        // To the console, with the vectors it may give in the ROM's place.
        for (reg, v) in [(0x220C, 0x11), (0x220D, 0x22), (0x220E, 0x33), (0x220F, 0x44)] {
            sa1.sa1_write_io(&mut mem, reg, v);
        }
        for (control, nmi, irq) in [(0x05, 0, 0), (0x15, 0x2211, 0), (0x45, 0, 0x4433), (0x55, 0x2211, 0x4433)] {
            sa1.sa1_write_io(&mut mem, 0x2209, control);
            assert_eq!(sa1.snes_read(&mut mem, 0x2300, 0), control);
            let mut word = |a| u16::from_le_bytes([a, a + 1].map(|a| sa1.snes_read(&mut mem, a, 0)));
            assert_eq!((word(0xFFEA), word(0xFFEE)), (nmi, irq));
        }
    }

    #[test]
    fn character_conversion_2_writes_bit_planes_to_iram() {
        let rom = rom_with(&[]);
        let mut bwram = vec![];
        let mut generation = 0;
        let mut mem = Mem { rom: &rom, bwram: &mut bwram, generation: &mut generation };
        let mut sa1 = Sa1::default();
        sa1.ciwp = 0xFF;
        sa1.sa1_write_io(&mut mem, 0x2230, 0xA0);
        sa1.sa1_write_io(&mut mem, 0x2231, 0x02); // 2 bpp
        sa1.sa1_write_io(&mut mem, 0x2235, 0x00);
        sa1.sa1_write_io(&mut mem, 0x2236, 0x01);
        for (x, p) in [3u8, 0, 1, 2, 0, 0, 0, 3].into_iter().enumerate() {
            sa1.sa1_write_io(&mut mem, 0x2240 + x as u16, p);
        }
        assert_eq!(sa1.iram[0x100], 0b1010_0001);
        assert_eq!(sa1.iram[0x101], 0b1001_0001);
    }

    #[test]
    fn variable_length_bits_read_a_stream() {
        let rom = rom_with(&[0b1010_1100, 0b0101_0011, 0xFF]);
        let mut bwram = vec![];
        let mut generation = 0;
        let mut mem = Mem { rom: &rom, bwram: &mut bwram, generation: &mut generation };
        let mut sa1 = Sa1::default();
        sa1.sa1_write_io(&mut mem, 0x2259, 0x00);
        sa1.sa1_write_io(&mut mem, 0x225A, 0x00);
        sa1.sa1_write_io(&mut mem, 0x225B, 0xC0);
        assert_eq!(sa1.sa1_read_io(&mem, 0x230C, 0), 0b1010_1100);
        sa1.sa1_write_io(&mut mem, 0x2258, 0x04);
        assert_eq!(sa1.sa1_read_io(&mem, 0x230C, 0), 0b0011_1010);
        // Any length, by hand and by reading, against the same bits counted out.
        let rom: Vec<u8> = (0..0x10_0000).map(own).collect();
        let mem = &mut Mem { rom: &rom, bwram: &mut [], generation: &mut 0 };
        for auto in [0, 0x80] {
            for length in 1..=16u8 {
                // An odd address reads from the even one below it.
                for (reg, v) in [(0x2259, 0x35), (0x225A, 0x12), (0x225B, 0xC0)] {
                    sa1.sa1_write_io(mem, reg, v);
                }
                let mut at = 0x1234 * 8;
                assert_eq!(sa1.vbd, 0, "the address clears length and mode");
                if auto != 0 {
                    sa1.sa1_write_io(mem, 0x2258, auto | length & 15);
                }
                for _ in 0..40 {
                    let want = (0..16).map(|i| ((rom[(at + i) / 8] >> ((at + i) % 8) & 1) as u16) << i).sum();
                    let got = [0x230C, 0x230D].map(|a| sa1.sa1_read_io(mem, a, 0));
                    assert_eq!(u16::from_le_bytes(got), want, "{length} bits, mode {auto:02x}");
                    if auto == 0 {
                        sa1.sa1_write_io(mem, 0x2258, length & 15);
                    }
                    at += length as usize;
                }
            }
        }
    }
}
