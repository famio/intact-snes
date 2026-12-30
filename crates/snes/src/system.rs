//! Everything the 65C816 reaches: the memory map and its access speeds, work RAM, the CPU's own
//! registers ($4200-$421F), DMA and HDMA, the joypads, and the frame's timing that drives the
//! PPU and the interrupts. After fullsnes's chapters on the memory map, the I/O ports, DMA and timings,
//! and for where in a line things happen what the test ROMs named in `rom_tests.rs` measured.

use std::ops::Range;

use crate::apu::Apu;
use crate::cart::{Cart, Region, Target};
use crate::cheat::{Code, Format};
use crate::chip::sa1::{self, Dance, Move, On, Sa1};
use crate::chip::gsu::Gsu;
use crate::cpu::{Bus, Cpu, M};
use crate::dma::{self, Channel};
use crate::ppu::Ppu;
use crate::quick::Window;

/// Master clocks a line takes: 341 dots of 4, two of them 6.
pub const LINE: u16 = 1364;
pub const NTSC_HZ: i64 = 21_477_272;
pub const PAL_HZ: i64 = 21_281_370;

/// Where in the line things happen, in master clocks.
const HDMA_INIT: u16 = 12;
/// The DRAM refresh comes on the 8-clock grid at or after this, then waits for the CPU's
/// cycle under way to end (measured with paulb-nl's frame timing test).
const REFRESH: u16 = 528;
const REFRESH_LEN: u16 = 40;
/// The line's HDMA is asked for here if HDMAEN has a channel left to run; the CPU stops for it
/// a cycle later (`dma_armed`), and each channel is left out if HDMAEN has it off by the time
/// its turn comes (measured with paulb-nl's frame timing test).
const HDMA_RUN: u16 = 1100;
/// Where in the first line the CPU comes out of reset. Its reset takes 52 more clocks to
/// reach the first instruction (measured: byuu's nmi.smc matches a console's log only from here).
const POWER_ON: u64 = 130;
/// Master clocks a coprocessor runs on its own before it catches up with the console.
/// The same for the SA-1, which stays `sa1::LAG` behind besides.
const SA1_SLICE: u64 = 64;
/// The line's picture reaches the screen up to dot 22 + 256.
const DRAW_END: u16 = (22 + 256) * 4;

/// Pages that aren't all one memory to the SA-1 (`fast`).
const MIXED: u32 = 7;
/// How long the refresh keeps the SA-1 off I-RAM the console's CPU was reading, in master clocks:
/// what brings SnesSpeedTest's I-RAM results to the console's. ROM and BW-RAM stay shared through
/// it.
const IRAM_REFRESH: u64 = 14;
/// The same for a DMA from or to I-RAM.
const IRAM_DMA_REFRESH: u64 = 20;
pub(crate) const FAST_ROM: u32 = 1;
pub(crate) const FAST_WRAM: u32 = 2;
/// Battery RAM, or a coprocessor's RAM it can't touch for now: read quickly, written slowly.
pub(crate) const FAST_RAM: u32 = 3;

/// What a page of 8 KiB of the CPU's address space holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Wram(u32),
    Io,
    Rom(u32),
    Sram(u32),
    /// The cartridge's coprocessor.
    Chip,
    Open,
    /// A page a cheat patches: `patched` holds what it was.
    Patched(u16),
}

/// The buttons held on a pad. Up with down, or left with right, count as neither, as a real pad can't
/// press both.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub b: bool,
    pub y: bool,
    pub select: bool,
    pub start: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub a: bool,
    pub x: bool,
    pub l: bool,
    pub r: bool,
}

impl Buttons {
    /// The 16 bits the pad shifts out, first in the top bit.
    pub(crate) fn bits(self) -> u16 {
        let order = [
            self.b, self.y, self.select, self.start, self.up, self.down, self.left, self.right,
            self.a, self.x, self.l, self.r,
        ];
        let mut v = 0u16;
        for (i, on) in order.into_iter().enumerate() {
            if on {
                v |= 0x8000 >> i;
            }
        }
        // A pad can't press up with down or left with right.
        if self.up && self.down {
            v &= !(0x0800 | 0x0400);
        }
        if self.left && self.right {
            v &= !(0x0200 | 0x0100);
        }
        v
    }
}

/// What stopped `System::pass_lines`.
pub(crate) enum Passed {
    /// HDMA, which goes by when the cycles of the next round are: they have to be run.
    Busy,
    /// Something else, still to come.
    Over,
}

pub struct System {
    pub ppu: Ppu,
    pub apu: Apu,
    pub cart: Cart,
    pub wram: Box<[u8; 0x20000]>,
    wram_addr: u32,
    /// The data bus's last value, which open addresses read back.
    mdr: u8,
    pages: Box<[Page; 2048]>,
    /// What the pages cheats patch held.
    patched: Vec<Page>,
    cheats: Vec<Code>,
    /// Master clocks of each page's accesses, with MEMSEL's fast ROM.
    speeds: Box<[u8; 2048]>,
    /// For the CPU's quick path, each page's access time (bits 4-7, 0 where `uneven` has to
    /// see to it) and, where it is plain ROM or RAM, which (`FAST_ROM`, `FAST_WRAM`, `FAST_RAM`) and
    /// its offset there (a multiple of 8 KiB). With an SA-1, bits 8-10 are what it shares there
    /// (`On`, or `MIXED`).
    pub(crate) fast: Box<[u32; 2048]>,
    /// Where each bank's code is, for `quick`.
    pub(crate) windows: Box<[Window; 256]>,
    /// The code around the CPU when it is in work RAM, for `quick`.
    pub(crate) near: Box<[u8; crate::quick::NEAR]>,
    /// `fast`, `windows` and `maps` as they are when the Super FX does the other of running and
    /// not (`turn_fast`).
    turned: Option<(Box<[u32; 2048]>, Box<[Window; 256]>, u32)>,
    last_map: u32,
    /// Whether the cartridge has a coprocessor, and the clock by which it next catches up.
    chip: bool,
    chip_due: u64,
    /// The CPU's instruction is one that `only_asks`.
    pub(crate) only_asked: bool,
    /// With an SA-1, which of the memories it shares the bus is on (`On`), and since when.
    on: u32,
    on_since: u64,
    pub(crate) moves: Moves,
    /// The clock of the next thing `tick` must stop for: the line's next event, or the
    /// coprocessor's catching up.
    pub(crate) horizon: u64,

    // Time.
    pub clock: u64,
    /// Master clock at which the line began (`h()` is the clocks since), and the line.
    line_start: u64,
    /// `h()` as of the last save, for the state.
    pub h: std::cell::Cell<u16>,
    pub v: u16,
    /// Master clock of the next thing due in this line, and of the last one run: a long DMA can
    /// carry time past several at once.
    next_event: u16,
    last_event: i32,
    pub frame_done: bool,
    /// Where the APU was last caught up to.
    apu_clock: u64,
    pub hz: i64,
    pal: bool,
    refreshed: bool,
    /// The refresh is due, and starts when the CPU's cycle under way ends.
    refresh_due: bool,
    /// HDMA's frame start or line transfer is due, and runs when the CPU's cycle under way
    /// ends.
    hdma_init_due: bool,
    hdma_due: bool,

    // $4200-$421F.
    nmitimen: u8,
    wrio: u8,
    wrmpya: u8,
    wrdiv: u16,
    htime: u16,
    vtime: u16,
    memsel: u8,
    rddiv: u16,
    rdmpy: u16,
    /// The multiply or divide under way works a bit per CPU cycle: steps left, which, and its
    /// shifted operand.
    alu_steps: u8,
    alu_div: bool,
    alu_shift: u32,
    nmi_flag: bool,
    /// The flags are set for the rest of the dot that raises them: a read before this clock
    /// leaves them set.
    nmi_hold: u64,
    irq_hold: u64,
    /// An NMI raised by turning it on in $4200 is raised this many CPU cycles later.
    nmi_arm: u8,
    /// Some of DMA, HDMA, refresh or `nmi_arm` is waiting for the CPU's next cycle.
    cpu_work: bool,
    /// DMA or HDMA was found waiting at the start of a CPU cycle: that cycle still runs, and
    /// the CPU stops before the next.
    dma_armed: bool,
    /// HDMA was asked for at the very end of a cycle, too late for the next to see.
    hdma_late: bool,
    /// The NMI the CPU has yet to take, and the state of both lines at the start of the CPU's
    /// last cycle, which is what the instruction ending sees.
    nmi_pending: bool,
    nmi_seen: bool,
    irq_flag: bool,
    pub(crate) irq_seen: bool,
    pub pads: [Buttons; 2],
    joy: [u16; 4],
    auto_joy_until: u64,
    latch: bool,
    shift: [u16; 2],

    // DMA.
    pub channels: [Channel; 8],
    hdmaen: u8,
    dma_pending: u8,
    /// The channels of the general DMA under way that HDMA starting on them has stopped. A
    /// DMA ends within the CPU's access, so a state never holds one.
    dma_cancelled: u8,
    /// Counts everything that can make the CPU's next cycles differ from its last ones: a write,
    /// a read off the fast pages, an event, any of the rare per-cycle work. While it stays put
    /// and the CPU's registers come back to what they were, the CPU is in a loop that repeats
    /// exactly until the next event (`skip_loop`).
    pub effects: u32,
    /// Counts the events run, but for those that change nothing the CPU can see where that was
    /// looked at first.
    pub(crate) events: u32,
    /// Counts the changes of the memory map and its speeds.
    pub(crate) maps: u32,
    /// Clocks the CPU was held up by refreshes and HDMA that changed nothing a loop can see:
    /// a loop they cut into goes on the same, only later.
    pub held: u64,
    /// Such a hold changed the bus's last value, which the CPU's next read may show.
    mdr_taint: bool,
    /// Where the loop being watched must stop, for the I/O it reads (`pure_read`).
    loop_end: u64,
    /// The changes of the APU's ports counted by the first read of one since then.
    loop_ports: Option<u32>,
    /// When $2137 last latched the counters.
    latch_clock: u64,
}

crate::state::snapshot!(Buttons {
    b: bool,
    y: bool,
    select: bool,
    start: bool,
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    a: bool,
    x: bool,
    l: bool,
    r: bool,
});

crate::state::snapshot!(System {
    ppu: Ppu,
    apu: Apu,
    cart: Cart,
    wram: Box<[u8; 0x20000]>,
    wram_addr: u32,
    mdr: u8,
    clock: u64,
    h: std::cell::Cell<u16>,
    v: u16,
    next_event: u16,
    last_event: i32,
    apu_clock: u64,
    refreshed: bool,
    refresh_due: bool,
    hdma_init_due: bool,
    hdma_due: bool,
    nmitimen: u8,
    wrio: u8,
    wrmpya: u8,
    wrdiv: u16,
    htime: u16,
    vtime: u16,
    memsel: u8,
    rddiv: u16,
    rdmpy: u16,
    alu_steps: u8,
    alu_div: bool,
    alu_shift: u32,
    nmi_flag: bool,
    nmi_hold: u64,
    irq_hold: u64,
    nmi_arm: u8,
    cpu_work: bool,
    dma_armed: bool,
    hdma_late: bool,
    nmi_pending: bool,
    nmi_seen: bool,
    irq_flag: bool,
    irq_seen: bool,
    joy: [u16; 4],
    auto_joy_until: u64,
    latch: bool,
    shift: [u16; 2],
    channels: [Channel; 8],
    hdmaen: u8,
    dma_pending: u8,
    chip_due: u64,
    on: u32,
    on_since: u64,
} skip { line_start, pages, patched, cheats, speeds, fast, windows, near, turned, last_map, chip, only_asked, horizon, frame_done, hz, pal, pads, dma_cancelled, effects, events, maps, held, mdr_taint, loop_end, loop_ports, latch_clock, moves });

/// What the console does that the SA-1's time goes by, written down while a loop is watched.
#[derive(Default)]
pub(crate) struct Moves {
    pub on: bool,
    pub list: Vec<(u64, Move)>,
}

impl Moves {
    /// More of them are of no use, and one more says that there were.
    pub const MOST: usize = 64;

    #[inline(always)]
    fn note(&mut self, clock: u64, step: Move) {
        if self.on && self.list.len() <= Self::MOST {
            self.list.push((clock, step));
        }
    }
}

impl System {
    /// Master clocks since the line began.
    #[inline(always)]
    pub fn h(&self) -> u16 {
        (self.clock - self.line_start) as u16
    }

    /// Brings the saved position up to date, before a save.
    pub fn saving(&self) {
        self.h.set(self.h());
    }

    /// After a state is loaded: what follows from the registers it brought.
    pub fn loaded(&mut self) {
        self.line_start = self.clock.wrapping_sub(self.h.get() as u64);
        // A coprocessor's registers may have moved the ROM.
        self.map();
        self.set_horizon();
        self.cpu_work = true;
        self.ppu.cg_level = 16;
        self.apu.loaded();
        if let Some(sa1) = &mut self.cart.chips.sa1 {
            sa1.loaded();
        }
    }

    /// Whether a loaded state's time and positions are ones the console can be in.
    pub fn sane(&self) -> bool {
        // The clock stays far from where sums with it would overflow, at 2000 years.
        self.clock < 1 << 60
            && self.v < self.lines() + 1
            && self.h.get() < LINE + 200
            && self.clock >= self.h.get() as u64
            && self.clock.checked_sub(self.apu_clock).is_some_and(|behind| behind < 1 << 20)
            && (self.chip_due == u64::MAX || self.chip_due < self.clock + (1 << 20))
            && self.next_event <= LINE
            && self.wram_addr < 0x2_0000
            && self.ppu.sane()
            && self.cart.ram.len() == self.cart.header.ram_size
            && self.apu.sane(self.hz)
            && self.cart.chips.sa1.as_ref().is_none_or(|sa1| sa1.sane(self.clock))
            && self.cart.chips.dsp1.as_ref().is_none_or(|dsp1| dsp1.sane() && dsp1.timely(self.clock))
            && self.cart.chips.dsp2.as_ref().is_none_or(|dsp2| dsp2.sane() && dsp2.timely(self.clock))
            && self.cart.chips.dsp3.as_ref().is_none_or(|dsp3| dsp3.sane() && dsp3.timely(self.clock))
            && self.cart.chips.gsu.as_ref().is_none_or(|gsu| gsu.sane(self.clock))
            && self.cart.chips.upd.as_ref().is_none_or(|upd| upd.sane(self.clock))
            && self.cart.chips.cx4.as_ref().is_none_or(|cx4| cx4.sane(self.clock))
            && self.cart.chips.spc7110.as_ref().is_none_or(|spc| spc.sane())
            && self.cart.chips.st018.as_ref().is_none_or(|st018| st018.sane(self.clock))
    }

    pub fn new(cart: Cart, ipl: Option<&[u8; 64]>) -> Self {
        let pal = cart.header.region == Region::Pal;
        let chip = cart.chips.any();
        let mut system = Self {
            ppu: Ppu::new(pal),
            apu: Apu::new(ipl),
            cart,
            // What it holds at power on isn't known; games must not count on it.
            wram: Box::new([0x55; 0x20000]),
            wram_addr: 0,
            mdr: 0,
            pages: Box::new([Page::Open; 2048]),
            patched: Vec::new(),
            cheats: Vec::new(),
            speeds: Box::new([8; 2048]),
            fast: Box::new([0; 2048]),
            windows: Box::new([Window::UNKNOWN; 256]),
            near: Box::new([0; crate::quick::NEAR]),
            turned: None,
            last_map: 0,
            chip,
            chip_due: 0,
            only_asked: false,
            on: 0,
            on_since: 0,
            moves: Moves::default(),
            horizon: 0,
            clock: POWER_ON,
            h: Default::default(),
            line_start: 0,
            v: 0,
            next_event: 0,
            last_event: -1,
            frame_done: false,
            apu_clock: 0,
            hz: if pal { PAL_HZ } else { NTSC_HZ },
            pal,
            refreshed: false,
            refresh_due: false,
            hdma_init_due: false,
            hdma_due: false,
            nmitimen: 0,
            wrio: 0xFF,
            wrmpya: 0xFF,
            wrdiv: 0xFFFF,
            htime: 0x1FF,
            vtime: 0x1FF,
            memsel: 0,
            rddiv: 0,
            rdmpy: 0,
            alu_steps: 0,
            alu_div: false,
            alu_shift: 0,
            nmi_flag: false,
            nmi_hold: 0,
            irq_hold: 0,
            nmi_arm: 0,
            cpu_work: false,
            dma_armed: false,
            hdma_late: false,
            nmi_pending: false,
            nmi_seen: false,
            irq_flag: false,
            irq_seen: false,
            pads: [Buttons::default(); 2],
            joy: [0; 4],
            auto_joy_until: 0,
            latch: false,
            shift: [0; 2],
            channels: [Channel::default(); 8],
            hdmaen: 0,
            dma_pending: 0,
            dma_cancelled: 0,
            effects: 0,
            events: 0,
            maps: 0,
            held: 0,
            mdr_taint: false,
            loop_end: u64::MAX,
            loop_ports: None,
            latch_clock: 0,
        };
        system.map();
        system.ppu.start_line(0);
        system.next_event = system.find_next_event();
        system.set_horizon();
        system
    }

    fn map(&mut self) {
        self.map_pages(0..2048);
    }

    /// Finds anew what `pages` hold; all of them if cheats patch any.
    fn map_pages(&mut self, pages: Range<usize>) {
        let pages = if self.cheats.is_empty() { pages } else { 0..2048 };
        for page in pages.clone() {
            let bank = (page >> 3) as u8;
            let addr = ((page & 7) << 13) as u16;
            let system = bank & 0x40 == 0;
            let p = if system && addr < 0x2000 {
                Page::Wram(addr as u32)
            } else if system && addr < 0x6000 {
                Page::Io
            } else if bank & 0xFE == 0x7E {
                Page::Wram(((bank & 1) as u32) << 16 | addr as u32)
            } else {
                match self.cart.target(bank, addr) {
                    Target::Rom(o) => Page::Rom(o),
                    Target::Ram(o) => Page::Sram(o),
                    Target::Chip => Page::Chip,
                    Target::None => Page::Open,
                }
            };
            self.pages[page] = p;
        }
        self.patched.clear();
        for code in &self.cheats {
            let page = (code.address >> 13) as usize;
            if !code.in_wram() && !matches!(self.pages[page], Page::Patched(_)) {
                self.patched.push(self.pages[page]);
                self.pages[page] = Page::Patched(self.patched.len() as u16 - 1);
            }
        }
        self.set_speeds(pages);
    }

    /// Puts the cheats that are on in place of any before.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        // "7E000000" pads a Pro Action Replay's list and does nothing.
        let padding = Code { format: Format::ProActionReplay, address: 0x7E_0000, value: 0 };
        // The bus has 24 address lines.
        let reached = |code: &Code| Code { address: code.address & 0xFF_FFFF, ..*code };
        self.cheats = codes.iter().map(reached).filter(|code| *code != padding).collect();
        self.map();
    }

    fn set_speeds(&mut self, pages: Range<usize>) {
        for page in pages.clone() {
            let bank = (page >> 3) as u8;
            let addr = ((page & 7) << 13) as u16;
            let speed = if bank & 0x40 == 0 {
                match addr {
                    0x0000..=0x1FFF => 8,
                    0x2000..=0x3FFF => 6,
                    0x4000..=0x5FFF => 6,
                    0x6000..=0x7FFF => 8,
                    _ if bank & 0x80 != 0 && self.memsel & 1 != 0 => 6,
                    _ => 8,
                }
            } else if bank >= 0xC0 && self.memsel & 1 != 0 {
                6
            } else {
                8
            };
            self.speeds[page] = speed;
        }
        self.set_fast(pages);
    }

    /// The Super FX has started or stopped, and its pages are what they were the last time it did
    /// the other, but for what `set_fast` has seen since.
    fn turn_fast(&mut self) {
        if let Some(turned) = &mut self.turned {
            std::mem::swap(&mut self.fast, &mut turned.0);
            std::mem::swap(&mut self.windows, &mut turned.1);
            std::mem::swap(&mut self.maps, &mut turned.2);
            return;
        }
        let was = (self.fast.clone(), self.windows.clone(), self.maps);
        self.set_fast(0..2048);
        self.turned = Some(was);
    }

    fn set_fast(&mut self, pages: Range<usize>) {
        self.turned = None;
        self.last_map = self.last_map.wrapping_add(1);
        self.maps = self.last_map;
        self.windows[pages.start / 8..pages.end.div_ceil(8)].fill(Window::UNKNOWN);
        for page in pages {
            let addr = (page as u32) << 13;
            // The page with $4000-$41FF has two speeds, and the SA-1 wants to know of every access.
            let uneven = addr & 0x40_E000 == 0x4000 || self.cart.chips.sa1.is_some();
            let speed = if uneven { 0 } else { self.speeds[page] as u32 };
            let ram = self.cart.ram.len();
            let kind = match self.pages[page] {
                Page::Rom(base) if base as usize + 0x2000 <= self.cart.rom.len() && base & 0x1FFF == 0 => FAST_ROM | base,
                Page::Wram(base) => FAST_WRAM | base,
                Page::Sram(base) if ram >= 0x2000 && base as usize & (ram - 1) & 0x1FFF == 0 => {
                    FAST_RAM | (base as usize & (ram - 1)) as u32
                }
                Page::Chip => match self.cart.passive_page(addr) {
                    Some((true, base)) => FAST_ROM | base,
                    Some((false, base)) => FAST_RAM | base,
                    None => 0,
                },
                _ => 0,
            };
            let on = match self.cart.chips.sa1 {
                // The page with I-RAM has the console's I/O too.
                Some(_) if addr & 0x40_E000 == 0x2000 => MIXED,
                Some(_) => On::at(addr, true, self.speeds[page] == 6) as u32,
                None => 0,
            };
            self.fast[page] = on << 8 | speed << 4 | kind;
        }
    }

    /// The bus goes to `addr` at `clock`: the SA-1 may have to wait for the memory there. `fast`
    /// is the page's entry; only the CPU reads the ROM at the fast speed.
    #[inline(always)]
    fn go_on(&mut self, addr: u32, fast: u32, clock: u64, cpu: bool) {
        let mut on = fast >> 8 & 7;
        if !cpu && on == On::FastRom as u32 {
            on = On::Rom as u32;
        }
        if on != self.on {
            self.go_on_slow(addr, clock, cpu);
        }
    }

    #[inline(never)]
    fn go_on_slow(&mut self, addr: u32, clock: u64, cpu: bool) {
        let on = On::at(addr, cpu, self.speed(addr) == 6);
        if on as u32 != self.on {
            self.on = on as u32;
            self.on_since = clock;
            if self.cart.chips.sa1.as_ref().is_some_and(|sa1| sa1.full()) {
                self.cart.run_chips(self.clock, sa1::LAG);
            }
            if let Some(sa1) = &mut self.cart.chips.sa1 {
                sa1.hold(clock, on);
                self.moves.note(clock, Move::To(on));
            }
        }
    }

    /// The CPU goes to `addr`, on a page whose entry in `fast` has no speed: the access's clocks.
    #[inline(never)]
    fn uneven(&mut self, addr: u32) -> u16 {
        self.go_on(addr, self.fast[(addr >> 13) as usize], self.clock, true);
        self.speed(addr)
    }

    /// Master clocks an access to `addr` takes; $4000-$41FF (the old joypad ports) take 12.
    pub(crate) fn speed(&self, addr: u32) -> u16 {
        if addr & 0x40_FE00 == 0x4000 {
            return 12;
        }
        self.speeds[(addr >> 13) as usize] as u16
    }

    // Time.

    fn short_line(&self) -> bool {
        self.v == 240 && self.short_field()
    }

    /// Whether this frame's line 240 is a dot short.
    fn short_field(&self) -> bool {
        !self.pal && !self.ppu.interlace() && self.ppu.field
    }

    fn line_len(&self) -> u16 {
        if self.short_line() { LINE - 4 } else { LINE }
    }

    fn lines(&self) -> u16 {
        let base = if self.pal { 312 } else { 262 };
        base + (self.ppu.interlace() && !self.ppu.field) as u16
    }

    /// How many lines the frame before had: it was the other field.
    fn last_lines(&self) -> u16 {
        let base = if self.pal { 312 } else { 262 };
        base + (self.ppu.interlace() && self.ppu.field) as u16
    }

    fn vblank_line(&self) -> u16 {
        self.ppu.visible_lines() + 1
    }

    /// Where in this line the H/V IRQ comes, in master clocks, if it comes in this line.
    /// Measured with paulb-nl's frame timing test: the IRQ comes 14 clocks after the dot HTIME
    /// starts (3.5 dots), but 10 for dot 0 and 6 for a V IRQ in line 0. Dot 339's comes 10
    /// clocks into the next line, and the last line's dot 339 counts as line 0's.
    #[inline(always)]
    fn irq_h(&self) -> Option<u16> {
        let mode = self.nmitimen >> 4 & 3;
        // None in most lines: off, or in another line. Close to the edge dots it takes a look.
        if mode == 0 || mode != 1 && self.v != self.vtime && (mode == 2 || self.htime < 337) {
            return None;
        }
        self.irq_h_on()
    }

    #[inline(never)]
    fn irq_h_on(&self) -> Option<u16> {
        let mode = self.nmitimen >> 4 & 3;
        let v_at = |v: u16| mode == 1 || v == self.vtime;
        match mode {
            0 => None,
            2 if v_at(self.v) => Some(if self.v == 0 { 6 } else { 10 }),
            2 => None,
            _ => match self.htime {
                0 => v_at(self.v).then_some(10),
                // The short line has no dot 339.
                339 if self.v == 241 && self.short_field() => None,
                // From dot 337 on it comes in the next line. The V counter is back at 0 by the
                // last line's dot 339 (measured with paulb-nl's frame timing test).
                339 => v_at(self.v.saturating_sub(1)).then_some(10),
                h @ 337..=338 => {
                    let v = if self.v == 0 { self.last_lines() } else { self.v } - 1;
                    v_at(v).then_some((h - 337) * 4 + 2)
                }
                h @ 1..=336 => {
                    // Two dots are longer, but not in the short line.
                    let long = if self.short_line() { 0 } else { (h > 323) as u16 * 2 + (h > 327) as u16 * 2 };
                    v_at(self.v).then_some(h * 4 + long + 14)
                }
                _ => None,
            },
        }
    }

    fn find_next_event(&self) -> u16 {
        let mut next = self.line_len();
        let mut consider = |at: u16| {
            if at as i32 > self.last_event && at < next {
                next = at;
            }
        };
        if self.v == 0 {
            consider(HDMA_INIT);
        }
        consider(self.refresh_h());
        if self.v <= self.ppu.visible_lines() {
            consider(HDMA_RUN);
            consider(DRAW_END);
        }
        if let Some(h) = self.irq_h() {
            consider(h);
        }
        if self.v == self.vblank_line() {
            consider(2);
        }
        next
    }

    /// Where in this line the refresh is due: the first clock from REFRESH that is 4 on the
    /// 8-clock grid.
    fn refresh_h(&self) -> u16 {
        let at = self.line_start.wrapping_add(REFRESH as u64);
        REFRESH + ((12 - at % 8) % 8) as u16
    }

    /// Runs the refresh if it is due, between two of the CPU's or DMA's cycles.
    fn refresh(&mut self) {
        if self.refresh_due {
            self.refresh_due = false;
            if self.on == On::IRam as u32 || self.on == On::IRamDma as u32 {
                self.on_since = self.clock + if self.on == On::IRam as u32 { IRAM_REFRESH } else { IRAM_DMA_REFRESH };
                self.on = 0;
                if let Some(sa1) = &mut self.cart.chips.sa1 {
                    sa1.hold(self.on_since, On::Elsewhere);
                    self.moves.note(self.on_since, Move::To(On::Elsewhere));
                }
            }
            self.tick(REFRESH_LEN);
        }
    }

    /// Moves time on by `clocks` master clocks, running what falls due on the way.
    #[inline(always)]
    fn tick(&mut self, clocks: u16) {
        self.clock += clocks as u64;
        if self.clock >= self.horizon {
            self.tick_slow(clocks);
        }
    }

    #[cold]
    fn tick_slow(&mut self, clocks: u16) {
        // Measured: a request at the very end of a 6-clock cycle is still seen by the next
        // (byuu's test_hdmasync), of an 8-clock one isn't (paulb-nl's frame timing test).
        if self.h() >= self.next_event {
            self.hdma_late = clocks != 6 && self.h() == HDMA_RUN;
        }
        while self.h() >= self.next_event {
            self.event();
        }
        if self.chip && self.clock >= self.chip_due {
            self.sync_chip(sa1::LAG);
            self.go_ahead();
        }
        self.set_horizon();
    }

    /// Lets the Super FX, just caught up with, run on for a while in one go.
    fn go_ahead(&mut self) {
        if self.cart.chips.gsu.as_ref().is_some_and(|gsu| gsu.running()) {
            self.chip_due = self.cart.go_ahead(self.clock);
        }
    }

    /// Runs on `periods` of `period` clocks each, as many as end before the horizon: what a
    /// loop does that only reads the fast pages and comes back to the same registers, so that
    /// nothing but the time moves until an event. The loop's last bus cycle lands where its
    /// own would.
    /// `since` is where the round watched began: a counter latch in it is one the loop makes
    /// each round, and the last of the rounds skipped would have latched H later by as much.
    /// `end` is how far the I/O the rounds read lets them go (`take_loop_end`).
    pub fn skip_loop(&mut self, period: u64, since: u64, end: u64, irq_masked: bool) -> bool {
        // The SA-1 is told where the bus goes, so the rounds must stay on one memory.
        if self.cpu_work || period == 0 || self.on_since > since {
            return false;
        }
        let from = self.clock;
        let mut past_chip = false;
        loop {
            // A running coprocessor needn't be caught up in the rounds: the loop doesn't touch
            // it, so it runs on to where they end in one go, and its IRQ line can't reach the CPU.
            let event = self.line_start + self.next_event as u64;
            past_chip |= self.chip && irq_masked && self.chip_due < event;
            let horizon = if past_chip { event } else { self.horizon };
            let n = (end.min(horizon) - 1).saturating_sub(self.clock) / period;
            self.clock += n * period;
            // An event the CPU can't see changes nothing in the rounds: it runs now, and they
            // go on past it.
            if horizon == event && event <= end && self.event_unseen() {
                self.event();
                self.set_horizon();
                continue;
            }
            break;
        }
        let skipped = self.clock - from;
        if skipped > 0 && self.latch_clock >= since {
            self.latch_clock += skipped;
            let h = self.h_dot_at((self.latch_clock - self.line_start) as u16);
            self.ppu.set_h_latch(h);
        }
        if past_chip && self.clock >= self.chip_due {
            self.sync_chip(sa1::LAG);
        }
        skipped > 0
    }

    /// What memory has at `addr`, if the page is all one.
    pub(crate) fn peek(&self, addr: u32) -> Option<u8> {
        let fast = self.fast[(addr >> 13) as usize & 2047];
        let at = (fast & !0x1FFF | addr & 0x1FFF) as usize;
        match fast & 3 {
            FAST_ROM => self.cart.rom.get(at).copied(),
            FAST_WRAM => Some(self.wram[at & 0x1FFFF]),
            FAST_RAM => self.cart.ram.get(at).copied(),
            _ => None,
        }
    }

    /// Which memory `addr` is in, and where there.
    pub(crate) fn place(&self, addr: u32) -> (u32, u32) {
        let fast = self.fast[(addr >> 13) as usize & 2047];
        (fast & 3, fast & !0x1FFF | addr & 0x1FFF)
    }

    /// Whether the page `addr` is in is all RAM.
    pub(crate) fn is_ram(&self, addr: u32) -> bool {
        matches!(self.fast[(addr >> 13) as usize & 2047] & 3, FAST_WRAM | FAST_RAM)
    }

    /// Writes to RAM (`is_ram`), taking no time.
    pub(crate) fn store(&mut self, addr: u32, v: u8) {
        self.effects = self.effects.wrapping_add(1);
        self.write_a(addr, v);
    }

    /// Which page of which memory `addr` is in.
    pub(crate) fn page(&self, addr: u32) -> u32 {
        self.fast[(addr >> 13) as usize & 2047] & (!0x1FFF | 3)
    }

    /// Copies `n` bytes one after the other, up or down, to work RAM or a DSP's port, or from one;
    /// neither place leaves its page on the way. Each takes `time` clocks, `fetch` of them before
    /// the read. Whether it could.
    pub(crate) fn copy(&mut self, from: u32, to: u32, n: u32, up: bool, fetch: u64, time: u64) -> bool {
        let is_port = |addr: u32| self.pages[(addr >> 13) as usize & 2047] == Page::Chip;
        let step = if up { 1 } else { u32::MAX };
        if is_port(to) != is_port(from) {
            let last = from.wrapping_add(step.wrapping_mul(n - 1));
            if is_port(from) && !self.is_ram(to) || is_port(to) && (self.peek(from).is_none() || self.peek(last).is_none()) {
                return false;
            }
            let read = fetch + self.speed(from) as u64;
            for i in 0..n {
                let by = step.wrapping_mul(i);
                let (from, to) = (from.wrapping_add(by), to.wrapping_add(by));
                let v = match self.peek(from) {
                    Some(v) => v,
                    None => match self.cart.dsp_port(from, None, self.clock + read) {
                        Some((v, _)) => v,
                        None => return false,
                    },
                };
                if self.is_ram(to) {
                    self.write_a(to, v);
                } else if self.cart.dsp_port(to, Some(v), self.clock + time - 2 * 6).is_none() {
                    return false;
                }
                self.mdr = v;
                self.clock += time;
            }
            self.effects = self.effects.wrapping_add(1);
            return true;
        }
        let ((source, from), (FAST_WRAM, to)) = (self.place(from), self.place(to)) else {
            return false;
        };
        let n = n as usize;
        let first = |at: u32| if up { at as usize } else { at as usize + 1 - n };
        let (from, to) = (first(from), first(to & 0x1FFFF));
        let memory: &[u8] = match source {
            FAST_ROM => &self.cart.rom,
            FAST_RAM => &self.cart.ram,
            FAST_WRAM => {
                let from = from & 0x1FFFF;
                if from.abs_diff(to) >= n || (from >= to) == up {
                    self.wram.copy_within(from..from + n, to);
                } else {
                    // What it copied, it copies again.
                    for i in 0..n {
                        let i = if up { i } else { n - 1 - i };
                        self.wram[to + i] = self.wram[from + i];
                    }
                }
                &[]
            }
            _ => return false,
        };
        if source != FAST_WRAM {
            let Some(bytes) = memory.get(from..from + n) else {
                return false;
            };
            self.wram[to..to + n].copy_from_slice(bytes);
        }
        self.mdr = self.wram[if up { to + n - 1 } else { to }];
        self.clock += time * n as u64;
        self.effects = self.effects.wrapping_add(1);
        true
    }

    /// Whether the page `addr` is in is all one memory.
    pub(crate) fn memory(&self, addr: u32) -> bool {
        self.fast[(addr >> 13) as usize & 2047] & 3 != 0
    }

    /// Whether `addr` is one of the PPU's registers around the H and V counters.
    pub(crate) fn latches(&self, addr: u32) -> bool {
        addr & 0x40_0000 == 0 && (0x2137..=0x213F).contains(&(addr & 0xFFFF))
    }

    /// Whether the cheats may write their bytes to work RAM within the CPU's next instruction, or did
    /// in the last: they do as V-blank begins.
    pub(crate) fn cheats_soon(&self) -> bool {
        const SOON: u16 = 200;
        if self.cheats.is_empty() {
            return false;
        }
        let line = self.vblank_line();
        self.v == line && self.last_event < 2 || self.v + 1 == line && self.h() + SOON >= self.line_len()
    }

    /// Whether something waits for the CPU, or may come within its next instruction, that a loop
    /// that waits could see: an interrupt (an IRQ if not `masked`), a DMA, HDMA to more than
    /// registers no loop reads.
    pub(crate) fn stirs(&self, masked: bool) -> bool {
        // Longer than an instruction.
        const SOON: u16 = 200;
        if self.nmi_seen || self.irq_seen && !masked {
            return true;
        }
        if self.cpu_work && (self.dma_pending != 0 || self.hdma_init_due || self.nmi_arm != 0 || self.alu_steps != 0) {
            return true;
        }
        if self.cheats_soon() {
            return true;
        }
        if self.hdmaen == 0 {
            return false;
        }
        let h = self.h();
        if h + SOON >= LINE && self.v + 1 >= self.lines() || self.v == 0 && self.last_event < HDMA_INIT as i32 {
            return true;
        }
        let near = h + SOON >= HDMA_RUN && self.last_event < HDMA_RUN as i32 && self.v <= self.ppu.visible_lines();
        (self.hdma_due || near) && !self.hdma_unseen()
    }

    /// Lets as many whole rounds of `period` clocks of a waiting loop go by as end before an event
    /// it could see, or before a register it reads (`io`) may say something else. `since` is where
    /// a round began.
    pub(crate) fn skip_rounds(&mut self, period: u64, since: u64, io: bool) {
        // The SA-1 is told where the bus goes, so the rounds must stay on one memory.
        if self.cpu_work || self.on_since > since {
            return;
        }
        let end = if io { self.loop_end } else { u64::MAX };
        loop {
            let mut limit = self.horizon.min(end);
            if io && self.loop_ports.is_some() && self.clock + period < limit {
                limit = self.ports_change(limit);
            }
            self.clock += (limit - 1).saturating_sub(self.clock) / period * period;
            if limit < self.horizon {
                return;
            }
            let event = self.line_start + self.next_event as u64;
            if self.horizon != event || event > end || !self.event_unseen() {
                return;
            }
            self.event();
            self.events = self.events.wrapping_sub(1);
            self.set_horizon();
        }
    }

    /// `skip_rounds` for a loop that comes to the SA-1's side, with the SA-1 waiting too: `dance`
    /// is of a round of it. For how long the SA-1 waits it changes nothing.
    pub(crate) fn dance_rounds(&mut self, dance: &mut Dance) {
        if self.cpu_work || self.chip_due != u64::MAX || self.on != dance.on {
            return;
        }
        let period = dance.clocks;
        let from = self.clock;
        loop {
            let rounds = (self.horizon - 1).saturating_sub(self.clock) / period;
            if rounds > 0 && !self.cart.dance(dance, self.clock, rounds) {
                break;
            }
            self.clock += rounds * period;
            if !self.event_unseen() {
                break;
            }
            self.event();
            self.events = self.events.wrapping_sub(1);
            self.set_horizon();
        }
        self.moved(dance, from);
    }

    /// Rounds of `dance` have gone by since `from`.
    fn moved(&mut self, dance: &Dance, from: u64) {
        let period = dance.clocks;
        let to = |&(after, step): &(u32, Move)| matches!(step, Move::To(_)).then_some(after as u64);
        if self.clock != from
            && let Some(after) = dance.moves.iter().rev().find_map(to)
        {
            self.on_since = self.clock - period + after;
        }
    }

    /// `skip_rounds` for a loop that waits for the SA-1's flags, `flags` now: `dance` is of a round
    /// of it. The SA-1 runs on meanwhile.
    pub(crate) fn chase_rounds(&mut self, dance: &Dance, flags: u8) {
        if self.cpu_work || self.on != dance.on || self.flags(0x2300) != Some(flags) {
            return;
        }
        let period = dance.clocks;
        let from = self.clock;
        loop {
            let event = self.line_start + self.next_event as u64;
            let rounds = (event - 1).saturating_sub(self.clock) / period;
            let done = self.cart.chase(dance, self.clock, rounds, flags);
            self.clock += done * period;
            if done != rounds || !self.event_unseen() {
                break;
            }
            self.event();
            self.events = self.events.wrapping_sub(1);
        }
        self.set_horizon();
        self.moved(dance, from);
    }

    /// Whether the time up to which the registers read by a loop say the same is over.
    pub(crate) fn loop_ended(&mut self) -> bool {
        if self.loop_ports.is_some() {
            self.sync_apu();
        }
        self.loop_end <= self.clock || self.loop_ports.is_some_and(|changes| changes != self.apu.io.changes)
    }

    /// Takes a loop no further than `end`.
    pub(crate) fn end_loop(&mut self, end: u64) {
        self.loop_end = self.loop_end.min(end);
    }

    /// When the APU next changes a port, or `until` if it doesn't before: it runs up to there,
    /// as the CPU doesn't write to it before then.
    fn ports_change(&mut self, until: u64) -> u64 {
        if until <= self.apu_clock {
            return until;
        }
        let back = self.apu.ahead(until - self.apu_clock, self.hz);
        self.apu_clock = until - back.unwrap_or(0);
        if back.is_some() { self.apu_clock + 1 } else { until }
    }

    /// Lets rounds of `period` clocks, of a loop that waits for V-blank to begin or end, go by with
    /// all the events on the way that only take time, H-blank among them. What stopped it.
    pub(crate) fn pass_lines(&mut self, period: u64) -> Passed {
        loop {
            // Whether V-blank or an interrupt may come as this line ends, or does now: no round may
            // go by across that, however long HDMA takes in it.
            let edge = self.v + 1 == self.vblank_line() || self.v + 1 >= self.lines() || self.nmitimen & 0x30 != 0;
            let begins = self.v == 0 && self.hdmaen != 0 && self.last_event < HDMA_INIT as i32
                || self.v == self.vblank_line() && self.last_event < 2;
            if begins || edge && self.cpu_work {
                return Passed::Over;
            }
            if self.cpu_work {
                return Passed::Busy;
            }
            if self.horizon != self.line_start + self.next_event as u64 {
                return Passed::Over;
            }
            self.clock += (self.horizon - 1).saturating_sub(self.clock) / period * period;
            let at = self.next_event;
            if at >= self.line_len() {
                if edge {
                    return Passed::Over;
                }
                // The round it falls into.
                self.clock += period;
            } else if self.irq_h() == Some(at) {
                return Passed::Over;
            } else if at == HDMA_RUN && self.v <= self.ppu.visible_lines() && self.hdma_active() {
                return if self.hdma_unseen() && !edge { Passed::Busy } else { Passed::Over };
            } else if at == self.refresh_h()
                && self.irq_h().is_some_and(|irq| irq > at && ((irq - at) as u64) < 2 * period + REFRESH_LEN as u64 + 8)
            {
                // The refresh may hold up the round after this one, which is put right only once
                // that is over: too late for the IRQ.
                return Passed::Over;
            }
            self.event();
            if std::mem::take(&mut self.refresh_due) {
                // It holds up a cycle of the round it falls into.
                self.cpu_work = false;
                self.clock += REFRESH_LEN as u64;
                self.held += REFRESH_LEN as u64;
            }
            self.set_horizon();
        }
    }

    /// Whether the next event only moves the PPU on: it gives the CPU no work and nothing it
    /// can read changes (`event`).
    fn event_unseen(&self) -> bool {
        let at = self.next_event;
        at < self.line_len()
            && !(self.v == 0 && at == HDMA_INIT && self.hdmaen != 0)
            && !(at == self.refresh_h() && !self.refreshed)
            && !(at == HDMA_RUN && self.v <= self.ppu.visible_lines() && self.hdma_active())
            && !(self.v == self.vblank_line() && at == 2)
            && self.irq_h() != Some(at)
    }

    /// Until when the CPU may run on with `plain` cycles that only touch memory, and `pass_events`
    /// see to what fell due after them: past the refresh, and what only moves the PPU on, before
    /// anything that uses the memory, interrupts, or ends the frame. Room is left for the
    /// refreshes on the way.
    pub(crate) fn plain_until(&self) -> u64 {
        if self.chip && self.chip_due != u64::MAX {
            return self.horizon;
        }
        let line_end = self.line_start + self.line_len() as u64;
        let refresh = |on: bool| if on { REFRESH_LEN as u64 } else { 0 };
        let mut held = refresh(!self.refreshed);
        let ahead = |at: u16| at as i32 > self.last_event;
        let hdma = self.hdmaen != 0 && self.hdma_active();
        let mut hard = u64::MAX;
        if self.v == 0 && self.hdmaen != 0 && ahead(HDMA_INIT) {
            hard = self.clock_at(HDMA_INIT);
        }
        if hdma && self.v <= self.ppu.visible_lines() && ahead(HDMA_RUN) {
            hard = hard.min(self.clock_at(HDMA_RUN));
        }
        if self.v == self.vblank_line() && ahead(2) {
            hard = hard.min(self.clock_at(2));
        }
        let irqs = self.nmitimen & 0x30 != 0;
        if irqs && let Some(at) = self.irq_h() && ahead(at) {
            hard = hard.min(self.clock_at(at));
        }
        if hard == u64::MAX {
            let next = self.v + 1;
            hard = line_end;
            if !irqs && next < self.lines() && next != self.vblank_line() {
                // On into the next line, as far as its HDMA at the most.
                hard += HDMA_RUN as u64;
                held += refresh(true);
            }
        }
        // The next event at the least, as it may be something else yet.
        (hard - held).max(self.horizon)
    }

    /// Sees to what fell due in `plain` cycles that ran on past it (`plain_until`), each as if in
    /// its cycle.
    #[inline(always)]
    pub(crate) fn pass_events(&mut self) {
        if self.clock >= self.horizon {
            self.pass_events_slow();
        }
    }

    #[inline(never)]
    fn pass_events_slow(&mut self) {
        while self.h() >= self.next_event {
            self.event();
            if std::mem::take(&mut self.refresh_due) {
                // It holds up the cycle after, wherever that was.
                self.cpu_work = false;
                self.clock += REFRESH_LEN as u64;
                self.held += REFRESH_LEN as u64;
            }
        }
        self.set_horizon();
    }

    /// Whether the CPU's cycles take their time and nothing else until the horizon, with no
    /// interrupt to be taken: an IRQ may only wait while `masked`.
    #[inline(always)]
    pub(crate) fn plain(&self, masked: bool) -> bool {
        !self.cpu_work && !self.nmi_seen && (!self.irq_seen || masked) && self.cart.chips.sa1.is_none()
    }

    /// Reads a byte or two, the bus's last value being `last`, or writes them, for `quick`: nothing
    /// waits for the CPU when it starts.
    pub(crate) fn access(&mut self, addr: u32, wide: bool, write: Option<u32>, last: u8) -> Option<u32> {
        if let Some(v) = write {
            self.write(addr, v as u8);
            if wide {
                self.write(addr + 1, (v >> 8) as u8);
            }
            return None;
        }
        self.mdr = last;
        let low = self.read(addr) as u32;
        Some(if wide { low | (self.read(addr + 1) as u32) << 8 } else { low })
    }

    /// The bus's last value, after `quick`.
    pub(crate) fn read_last(&mut self, v: u8) {
        self.mdr = v;
    }

    /// What besides the CPU's registers a loop's rounds must come back to: the bus's last
    /// value and the PPU's counter latch.
    pub fn spin_state(&self) -> u64 {
        self.ppu.latch_state() | (self.mdr as u64) << 32
    }

    /// How far the I/O read since the last call lets a loop go, starting afresh. With the APU's
    /// ports read that is no further than now, but for `skip_rounds`.
    pub fn take_loop_end(&mut self) -> u64 {
        let end = std::mem::replace(&mut self.loop_end, u64::MAX);
        if self.loop_ports.take().is_some() { end.min(self.clock) } else { end }
    }

    /// An I/O read that changed nothing and reads the same until `until` (or an event): a
    /// loop may run on with it as with a read of memory, but not past `until`.
    fn pure_read(&mut self, until: u64) {
        self.effects = self.effects.wrapping_sub(1);
        self.loop_end = self.loop_end.min(until);
    }

    fn set_horizon(&mut self) {
        let event = self.line_start + self.next_event as u64;
        self.horizon = if self.chip { event.min(self.chip_due) } else { event };
    }

    /// Runs the coprocessor up to now. Its IRQ line may have changed: the CPU's next cycle
    /// samples it.
    /// `lag` is how many clocks short of now it may stop for the SA-1.
    fn sync_chip(&mut self, lag: u64) {
        if !self.interrupts() {
            // Nothing the console sees but through its ports.
            self.cart.run_chips(self.clock, lag);
            self.chip_due = u64::MAX;
            return;
        }
        let passive = self.cart.chip_passive(0x8000);
        let irq = self.cart.chip_irq();
        self.cart.run_chips(self.clock, lag);
        if self.cart.chip_passive(0x8000) != passive {
            self.turn_fast();
        }
        self.chip_due = self.next_slice();
        self.set_horizon();
        self.cpu_work |= self.cart.chip_irq() != irq;
    }

    /// Whether the coprocessor is one with an IRQ line and buses of its own.
    fn interrupts(&self) -> bool {
        self.cart.chips.sa1.is_some() || self.cart.chips.gsu.is_some()
    }

    /// When the coprocessor next has to catch up on its own: one that can't run until the console
    /// writes to it never, nor one the console sees nothing of but through its ports.
    fn next_slice(&self) -> u64 {
        if let Some(sa1) = &self.cart.chips.sa1 {
            if sa1.waits() { u64::MAX } else { self.clock + SA1_SLICE }
        } else if self.cart.chips.gsu.is_none() || self.cart.chip_passive(0x8000) {
            u64::MAX
        } else {
            // At once: then it goes ahead.
            self.clock + 1
        }
    }

    /// The frame is over: a coprocessor that runs only when asked runs up to now, for a state to
    /// have it so.
    pub fn frame_over(&mut self) {
        if self.cart.chips.gsu.as_ref().is_some_and(|gsu| gsu.running()) {
            self.sync_chip(0);
        } else if self.chip && self.chip_due == u64::MAX && self.cart.chips.gsu.is_none() {
            let lag = if self.cart.chips.sa1.is_some() { sa1::LAG } else { 0 };
            self.cart.run_chips(self.clock, lag);
        }
    }

    /// The memory the SA-1 is told the bus is on, and whether there is an SA-1.
    pub(crate) fn on(&self) -> (u32, bool) {
        (self.on, self.cart.chips.sa1.is_some())
    }

    /// What is at `addr` on the SA-1's side, if it stays the same until the console writes there.
    pub(crate) fn still(&self, addr: u32) -> Option<u8> {
        let sa1 = self.cart.chips.sa1.as_ref()?;
        if !matches!(self.pages[(addr >> 13) as usize & 2047], Page::Chip | Page::Io) || addr & 0x40_E000 == 0x4000 {
            return None;
        }
        sa1.still(&self.cart.ram, addr)
    }

    /// The SA-1's flags, if `addr` shows them, and only that tells the console of them.
    pub(crate) fn flags(&self, addr: u32) -> Option<u8> {
        let sa1 = self.cart.chips.sa1.as_ref()?;
        (addr & 0x40_FFFF == 0x2300 && sa1.asked()).then(|| sa1.flags())
    }

    /// Whether `addr` tells if the Super FX runs yet, and it does: the byte says other things too,
    /// but no loop that waits for the end goes by them.
    pub(crate) fn polls(&self, addr: u32) -> bool {
        // With $3031 read too, which takes an IRQ down.
        let quiet = |gsu: &Gsu| gsu.running() && gsu.sfr & 0x8000 == 0;
        matches!(addr & 0x40_FFFF, 0x3030 | 0x3031) && self.cart.chips.gsu.as_deref().is_some_and(quiet)
    }

    /// Whether the instruction the CPU comes to asks no more of the Super FX's $3030 than whether it
    /// runs, if it reads that: a BIT with that bit. Not at the end of a frame, whose state has the
    /// bus's last value.
    pub(crate) fn only_asks(&self, cpu: &Cpu) -> bool {
        let mask = if cpu.p & M != 0 { cpu.a & 0xFF } else { cpu.a };
        self.cart.chips.gsu_ahead.on()
            && mask == 0x20
            && self.v + 1 != self.vblank_line()
            && self.v != self.vblank_line()
            && self.peek((cpu.pbr as u32) << 16 | cpu.pc as u32) == Some(0x2C)
            && self.hdma_takes_none()
    }

    /// Whether no DMA or HDMA is on that could copy the bus's last value, reading where there is
    /// nothing: all read plain memory.
    fn hdma_takes_none(&self) -> bool {
        let memory = |bank: u8, addr: u16| {
            // A table's entry and the bytes of a transfer may go on into the next page.
            let at = |by: u16| (bank as u32) << 16 | addr.wrapping_add(by) as u32;
            self.memory(at(0)) && self.memory(at(16))
        };
        self.dma_pending == 0
            && (0..8).all(|n| {
                let ch = &self.channels[n];
                self.hdmaen >> n & 1 == 0
                    || memory(ch.a_bank, ch.table) && (ch.control & 0x40 == 0 || memory(ch.indirect_bank, ch.count))
            })
    }

    /// `skip_rounds` for a loop that waits for the Super FX, and last asks it `after` clocks into
    /// its rounds. Its IRQ, if it may come, does in the middle of one.
    pub(crate) fn skip_polls(&mut self, period: u64, after: u64, masked: bool) {
        let irq = !masked && self.cart.chips.gsu.as_ref().is_some_and(|gsu| gsu.may_irq());
        let after = if irq { period } else { after };
        loop {
            if self.clock >= self.chip_due {
                self.sync_chip(0);
                self.go_ahead();
            }
            if self.cpu_work || !self.polls(0x3030) || !self.cart.chips.gsu_ahead.on() {
                break;
            }
            let event = self.line_start + self.next_event as u64;
            let rounds = (event - 1).saturating_sub(self.clock) / period;
            // It is seen to have stopped only when asked after the STOP began, `chip_due` at the
            // earliest.
            let sure = rounds.min((self.chip_due + period - 1).saturating_sub(self.clock + after) / period);
            self.clock += sure * period;
            if sure == rounds {
                if !self.event_unseen() {
                    break;
                }
                self.event();
                self.events = self.events.wrapping_sub(1);
            } else {
                // It may go on past there.
                self.chip_due = self.cart.go_further(self.clock + period);
                if self.chip_due <= self.clock + after {
                    break;
                }
            }
        }
        self.set_horizon();
    }

    fn chip_read(&mut self, addr: u32) -> Option<u8> {
        if let Some((v, until)) = self.cart.dsp_port(addr, None, self.clock) {
            if let Some(until) = until {
                self.pure_read(until);
            }
            return Some(v);
        }
        if self.cart.chips.sa1.is_some() && Sa1::rom_only(addr) {
            self.effects = self.effects.wrapping_sub(1);
            return self.cart.chip_read(addr, self.mdr);
        }
        if self.only_asked && self.polls(addr) && self.cart.chips.gsu_ahead.on() {
            // It runs, whatever else it would say by now.
            self.effects = self.effects.wrapping_sub(1);
            return Some(if addr & 1 == 0 { 0x20 } else { 0 });
        }
        if !self.cart.chip_passive(addr) && !self.cart.gsu_owns(addr) {
            self.sync_chip(0);
            let asks = self.flags(addr).is_some();
            self.moves.note(self.clock, if asks { Move::Asks } else { Move::Sync });
        }
        if self.still(addr).is_some() || self.polls(addr) || self.flags(addr & !1).is_some() {
            self.effects = self.effects.wrapping_sub(1);
        } else {
            if let Some(until) = self.cart.cx4_stays(addr) {
                self.pure_read(until);
            }
            // A read may take the chip's IRQ down.
            let irq = self.cart.chip_irq();
            let value = self.cart.chip_read(addr, self.mdr);
            self.cpu_work |= self.cart.chip_irq() != irq;
            return value;
        }
        self.cart.chip_read(addr, self.mdr)
    }

    fn chip_write(&mut self, addr: u32, v: u8) {
        if self.cart.dsp_port(addr, Some(v), self.clock).is_some() {
            return;
        }
        self.sync_chip(0);
        let irq = self.cart.chip_irq();
        let passive = self.cart.chip_passive(0x8000);
        let remapped = self.cart.chip_write(addr, v);
        self.cpu_work |= self.cart.chip_irq() != irq;
        let woke = self.cart.chip_passive(0x8000) != passive;
        if remapped && self.cart.chips.sdd1.is_some() {
            // $4804-$4807 each move 16 banks from $C0 on.
            let first = (0xC0 + (addr as usize & 3) * 0x10) * 8;
            self.map_pages(first..first + 0x80);
        } else if remapped {
            self.map();
        } else if woke {
            self.turn_fast();
        }
        if woke || self.cart.chips.sa1.is_some() {
            self.chip_due = self.next_slice();
            self.set_horizon();
        }
    }

    fn event(&mut self) {
        self.events = self.events.wrapping_add(1);
        let at = self.next_event;
        // An event the CPU can see counts as an effect; one that only gives the CPU work to do
        // counts when the work is done (`run_cpu_work`), and the PPU's own ones don't.
        if at >= self.line_len() {
            self.effects = self.effects.wrapping_add(1);
            self.line_start += self.line_len() as u64;
            self.last_event = -1;
            self.new_line();
        } else {
            self.last_event = at as i32;
            if self.v == 0 && at == HDMA_INIT {
                for ch in &mut self.channels {
                    ch.hdma_done = false;
                    ch.hdma_transfer = false;
                }
                self.hdma_init_due = self.hdmaen != 0;
                self.cpu_work |= self.hdma_init_due;
            }
            if at == self.refresh_h() && !self.refreshed {
                self.refreshed = true;
                self.refresh_due = true;
                self.cpu_work = true;
            }
            if at == HDMA_RUN && self.v <= self.ppu.visible_lines() {
                self.hdma_due = self.hdma_active();
                self.cpu_work |= self.hdma_due;
            }
            if at == DRAW_END {
                self.ppu.end_line();
                self.ppu.obj_fetch();
            }
            if self.v == self.vblank_line() && at == 2 {
                self.effects = self.effects.wrapping_add(1);
                self.vblank();
            }
            if self.irq_h() == Some(at) {
                self.check_hv_irq(at);
            }
        }
        self.next_event = self.find_next_event();
    }

    /// The master clock at which position `at` of this line was passed.
    fn clock_at(&self, at: u16) -> u64 {
        self.line_start + at as u64
    }

    /// Whether the V IRQ alone is on and its line is the one under way.
    fn v_irq_level(&self) -> bool {
        self.nmitimen & 0x30 == 0x20
            && self.v == self.vtime
            && self.irq_h().is_some_and(|at| self.h() >= at)
    }

    /// Turning the V IRQ on, or moving it here, in the middle of its line raises it at once
    /// (test_irq4200, a hardware log).
    fn check_v_irq(&mut self, was: bool) {
        if !was && self.v_irq_level() {
            self.check_hv_irq(self.h());
        }
    }

    fn check_hv_irq(&mut self, at: u16) {
        self.irq_flag = true;
        self.cpu_work = true;
        self.irq_hold = self.clock_at(at) + 4;
    }

    fn new_line(&mut self) {
        self.ppu.end_line();
        self.v += 1;
        self.refreshed = false;
        self.refresh_due = false;
        if self.v >= self.lines() {
            self.v = 0;
            self.nmi_flag = false;
            self.ppu.next_field();
            self.ppu.start_line(0);
        } else {
            self.ppu.start_line(self.v);
        }
        if self.v == 0 {
            // A new frame: the APU catches up, so its samples come out in step.
            self.sync_apu();
        }
    }

    fn vblank(&mut self) {
        for code in &self.cheats {
            if code.in_wram() {
                self.wram[(code.address & 0x1FFFF) as usize] = code.value;
            }
        }
        self.ppu.vblank();
        self.ppu.end_frame();
        self.frame_done = true;
        self.nmi_flag = true;
        self.nmi_hold = self.clock_at(2) + 4;
        if self.nmitimen & 0x80 != 0 {
            self.nmi_pending = true;
            self.cpu_work = true;
        }
        if self.nmitimen & 1 != 0 {
            self.auto_joypad();
        }
        self.sync_apu();
    }

    fn auto_joypad(&mut self) {
        self.auto_joy_until = self.clock + 4224 + 130;
        self.joy[0] = self.pads[0].bits();
        self.joy[1] = self.pads[1].bits();
        self.joy[2] = 0;
        self.joy[3] = 0;
        // The read leaves the serial ports shifted out and the latch low.
        self.shift = [0xFFFF, 0xFFFF];
    }

    pub fn sync_apu(&mut self) {
        // It may be ahead already (`ports_change`).
        if self.clock > self.apu_clock {
            self.apu.run(self.clock - self.apu_clock, self.hz);
            self.apu_clock = self.clock;
        }
    }

    /// The H counter in dots, as $2137 latches it: dots 323 and 327 are 6 clocks long.
    fn h_dot(&self) -> u16 {
        self.h_dot_at(self.h())
    }

    fn h_dot_at(&self, h: u16) -> u16 {
        let mut dot = h / 4;
        if !self.short_line() {
            if h >= 1294 {
                dot = (h - 2) / 4;
            }
            if h >= 1312 {
                dot = (h - 4) / 4;
            }
        }
        dot
    }

    // DMA.

    /// Stops the CPU before a cycle `resume` clocks long for what waits of HDMA and general
    /// DMA. Measured (paulb-nl's frame timing test): they start on the 8-clock grid at least 2
    /// clocks after the CPU stopped, and the CPU goes on at least 2 clocks after they end, a
    /// whole number of its cycles after it stopped.
    fn dma_stop(&mut self, resume: u16) {
        self.hdma_due &= self.hdma_active();
        if !self.hdma_due && !self.hdma_init_due && self.dma_pending == 0 {
            // HDMAEN was cleared before the CPU stopped: it goes on.
            return;
        }
        let stopped = self.clock;
        let skew = 2 + (8 - (self.clock + 6) % 8) % 8;
        self.tick(skew as u16);
        self.hdma_work();
        if self.dma_pending != 0 {
            self.dma_run();
        }
        let resume = resume as u64;
        let at = self.clock + 2;
        let wait = 2 + (resume - (at - stopped) % resume) % resume;
        self.tick(wait as u16);
    }

    fn dma_run(&mut self) {
        let channels = self.dma_pending;
        self.dma_pending = 0;
        // HDMA that started with no general DMA under way had none to stop.
        self.dma_cancelled = 0;
        self.tick(8);
        for n in 0..8 {
            if channels & (1 << n) == 0 {
                continue;
            }
            if self.dma_cancelled & (1 << n) != 0 {
                continue;
            }
            self.tick(8);
            let ch = self.channels[n];
            let pattern = dma::pattern(ch.control);
            let step: i16 = match ch.control >> 3 & 3 {
                0 => 1,
                2 => -1,
                _ => 0,
            };
            // The S-DD1 swaps the ROM's bytes for what it decompresses from them.
            let start = (ch.a_bank as u32) << 16 | ch.a_addr as u32;
            let packed = self.chip && ch.to_b() && self.cart.dma_begin(n, start);
            let to_b = ch.to_b();
            // The patterns are 1, 2 or 4 long.
            let wrap = pattern.len() - 1;
            let mut i = 0usize;
            loop {
                if i > 0 && !packed && to_b {
                    // The bytes before anything else can happen (an event, the refresh, HDMA
                    // taking over), from memory that reads with no side effects: in a row.
                    let run = self.dma_run_bytes(n, pattern, step, i);
                    i += run;
                    let ch = &self.channels[n];
                    if run > 0 && (ch.count == 0 || self.dma_cancelled & (1 << n) != 0) {
                        break;
                    }
                }
                let ch = &self.channels[n];
                let a = (ch.a_bank as u32) << 16 | ch.a_addr as u32;
                let b = ch.b_addr.wrapping_add(pattern[i & wrap]);
                self.refresh();
                // Measured (paulb-nl's frame timing test): HDMA takes over from a general DMA
                // before a byte that would start 16 clocks or more after HDMA_RUN (10 for a
                // channel's first byte), 8 clocks on.
                let from = HDMA_RUN + if i == 0 { 10 } else { 16 };
                let late = self.h() >= from || self.h() < HDMA_RUN;
                if self.hdma_init_due || (self.hdma_due && late) {
                    if self.hdma_due {
                        self.tick(8);
                    }
                    self.hdma_work();
                }
                if packed {
                    let v = self.cart.dma_next();
                    self.write_b(b, v);
                } else {
                    self.transfer(a, b, to_b, self.clock);
                }
                self.tick(8);
                let ch = &mut self.channels[n];
                ch.a_addr = ch.a_addr.wrapping_add(step as u16);
                ch.count = ch.count.wrapping_sub(1);
                i += 1;
                if ch.count == 0 || self.dma_cancelled & (1 << n) != 0 {
                    break;
                }
            }
            if packed {
                self.cart.dma_end(n);
            }
        }
        self.dma_cancelled = 0;
    }

    /// Runs general DMA channel `n`'s bytes from byte `i` on, as the byte loop in `dma_run`
    /// would, while no event falls due, no refresh or HDMA can cut in, and the bytes come from
    /// the fast pages; returns how many.
    fn dma_run_bytes(&mut self, n: usize, pattern: &[u8], step: i16, i: usize) -> usize {
        if self.refresh_due || self.hdma_due || self.hdma_init_due {
            return 0;
        }
        let room = ((self.horizon - 1).saturating_sub(self.clock) / 8) as usize;
        let ch = self.channels[n];
        let left = if ch.count == 0 { 0x10000 } else { ch.count as usize };
        let room = room.min(left);
        let wrap = pattern.len() - 1;
        let mut addr = ch.a_addr;
        let bank = (ch.a_bank as u32) << 16;
        let mut done = 0;
        let from = bank | addr as u32;
        // The next page may be another memory to the SA-1.
        let room = match step {
            _ if self.cart.chips.sa1.is_none() => room,
            0 => room,
            1 => room.min(0x2000 - (addr & 0x1FFF) as usize),
            _ => room.min((addr & 0x1FFF) as usize + 1),
        };
        if room > 0 {
            self.go_on(from, self.fast[(from >> 13) as usize], self.clock, false);
        }
        if ch.b_addr == 0x18 && pattern == [0, 1] && step == 1 && self.ppu.vram_pairs_ok() {
            // Words to VRAM: a page's run of source bytes at a time.
            let mut last = None;
            while done < room {
                let a = bank | addr as u32;
                let fast = self.fast[(a >> 13) as usize];
                let at = (fast & !0x1FFF) as usize | (a & 0x1FFF) as usize;
                let n = (room - done).min(0x2000 - (a & 0x1FFF) as usize).min(0x10000 - addr as usize);
                let src = match fast & 3 {
                    FAST_ROM => self.cart.rom.get(at..at + n),
                    FAST_WRAM => self.wram.get(at & 0x1FFFF..(at & 0x1FFFF) + n),
                    FAST_RAM => self.cart.ram.get(at..at + n),
                    _ => None,
                };
                let Some(src) = src else { break };
                self.ppu.vram_pairs(src, (i + done) & 1 != 0);
                last = Some(src[n - 1]);
                addr = addr.wrapping_add(n as u16);
                done += n;
            }
            if let Some(v) = last {
                self.mdr = v;
            }
            self.clock += 8 * done as u64;
        } else if pattern.iter().all(|&p| ch.b_addr.wrapping_add(p) & 0xFE == 0x18) {
            // All to VRAM's data port: whether VRAM takes the bytes can't change in the run.
            let writable = !self.ppu.rendering();
            let mut last = None;
            while done < room {
                let a = bank | addr as u32;
                let fast = self.fast[(a >> 13) as usize];
                let at = (fast & !0x1FFF) as usize | (a & 0x1FFF) as usize;
                let v = match fast & 3 {
                    FAST_ROM => self.cart.rom[at],
                    FAST_WRAM => self.wram[at & 0x1FFFF],
                    FAST_RAM => self.cart.ram[at],
                    _ => break,
                };
                let high = ch.b_addr.wrapping_add(pattern[(i + done) & wrap]) == 0x19;
                self.ppu.vram_data(high, v, writable);
                last = Some(v);
                addr = addr.wrapping_add(step as u16);
                done += 1;
            }
            if let Some(v) = last {
                self.mdr = v;
            }
            self.clock += 8 * done as u64;
        }
        while done < room {
            let a = bank | addr as u32;
            let fast = self.fast[(a >> 13) as usize];
            let at = (fast & !0x1FFF) as usize | (a & 0x1FFF) as usize;
            let reg = ch.b_addr.wrapping_add(pattern[(i + done) & wrap]);
            let v = match fast & 3 {
                FAST_ROM => self.cart.rom[at],
                // Work RAM can't go to its own port (`transfer`).
                FAST_WRAM if reg != 0x80 => self.wram[at & 0x1FFFF],
                FAST_RAM => self.cart.ram[at],
                _ => break,
            };
            self.mdr = v;
            if reg & 0xFE == 0x18 {
                self.ppu.write_vram_data(reg == 0x19, v);
            } else {
                self.write_b(reg, v);
            }
            self.clock += 8;
            addr = addr.wrapping_add(step as u16);
            done += 1;
        }
        let ch = &mut self.channels[n];
        ch.a_addr = addr;
        ch.count = ch.count.wrapping_sub(done as u16);
        done
    }

    /// Moves a byte between the A bus and the B bus ($2100-$21FF).
    fn transfer(&mut self, a: u32, b: u8, to_b: bool, from: u64) {
        self.go_on(a, self.fast[(a >> 13) as usize], from, false);
        // The A bus can't reach the B bus, the DMA registers or $420B/$420C.
        let a_blocked = {
            let bank = a >> 16;
            let addr = a & 0xFFFF;
            bank & 0x40 == 0
                && (addr & 0xFF00 == 0x2100 || addr & 0xFF80 == 0x4300 || addr == 0x420B || addr == 0x420C)
        };
        // Work RAM can't be both ends of a transfer: byuu's test_dmavalid.
        let wram = b == 0x80 && ((a >> 16) & 0xFE == 0x7E || ((a >> 16) & 0x40 == 0 && a & 0xFFFF < 0x2000));
        if to_b {
            let v = if a_blocked { self.mdr } else { self.read_a_quick(a) };
            if !wram {
                self.write_b(b, v);
            }
        } else if wram {
            // The port isn't read, and the byte written is no one's: 0 in the hardware log.
            self.write_a(a, 0);
        } else {
            let v = self.read_b(b);
            if !a_blocked {
                self.write_a(a, v);
            }
        }
    }

    fn hdma_work(&mut self) {
        if std::mem::take(&mut self.hdma_init_due) {
            self.hdma_init();
        }
        if std::mem::take(&mut self.hdma_due) {
            // The line is out before HDMA changes the registers for the next.
            self.ppu.end_line();
            self.hdma_run();
        }
    }

    fn hdma_active(&self) -> bool {
        (0..8).any(|n| self.hdmaen & (1 << n) != 0 && !self.channels[n].hdma_done)
    }

    fn hdma_init(&mut self) {
        self.tick(8);
        for n in 0..8 {
            if self.hdmaen & (1 << n) == 0 {
                continue;
            }
            self.tick(8);
            // Stops a general DMA on the same channel, pending or under way.
            self.dma_pending &= !(1 << n);
            self.dma_cancelled |= 1 << n;
            let ch = &mut self.channels[n];
            ch.table = ch.a_addr;
            self.hdma_load(n);
        }
    }

    /// Reads the next entry of a channel's table: the line count, and the address of indirect
    /// data.
    fn hdma_load(&mut self, n: usize) {
        let ch = self.channels[n];
        let bank = (ch.a_bank as u32) << 16;
        let table = bank | ch.table as u32;
        self.go_on(table, self.fast[(table >> 13) as usize], self.clock - 8, false);
        let count = self.read_a(table);
        let ch = &mut self.channels[n];
        ch.table = ch.table.wrapping_add(1);
        ch.line_counter = count;
        ch.hdma_transfer = true;
        if ch.indirect() {
            let at = ch.table;
            let last = (n + 1..8).all(|m| self.hdmaen & (1 << m) == 0 || self.channels[m].hdma_done);
            if count == 0 && last {
                // Measured (paulb-nl's frame timing test): the last channel, ending, reads
                // only the address's high byte, and the low byte is cleared.
                let hi = self.read_a(bank | at as u32);
                let ch = &mut self.channels[n];
                ch.count = (hi as u16) << 8;
                ch.table = ch.table.wrapping_add(1);
                self.tick(8);
            } else {
                let lo = self.read_a(bank | at as u32);
                let hi = self.read_a(bank | at.wrapping_add(1) as u32);
                let ch = &mut self.channels[n];
                ch.count = u16::from_le_bytes([lo, hi]);
                ch.table = ch.table.wrapping_add(2);
                self.tick(16);
            }
        }
        if count == 0 {
            self.channels[n].hdma_done = true;
        }
    }

    fn hdma_run(&mut self) {
        if !self.hdma_active() {
            return;
        }
        if let Some(ch) = self.channels.iter().enumerate().find(|(n, ch)| self.hdmaen & (1 << n) != 0 && !ch.hdma_done) {
            let ch = ch.1;
            let table = (ch.a_bank as u32) << 16 | ch.table as u32;
            self.go_on(table, self.fast[(table >> 13) as usize], self.clock, false);
        }
        self.tick(8);
        // Measured (byuu's test_hdmatiming): every channel moves its bytes first, and only then
        // do the channels go on in their tables, 8 clocks each.
        let mut active = 0u8;
        for n in 0..8 {
            let ch = self.channels[n];
            if self.hdmaen & (1 << n) == 0 || ch.hdma_done {
                continue;
            }
            active |= 1 << n;
            // As its start does (`hdma_init`), a line's HDMA stops a general DMA on the same
            // channel, pending or under way: byuu's test_dma.
            self.dma_pending &= !(1 << n);
            self.dma_cancelled |= 1 << n;
            if !ch.hdma_transfer {
                continue;
            }
            for &offset in dma::pattern(ch.control) {
                self.tick(8);
                let ch = self.channels[n];
                let b = ch.b_addr.wrapping_add(offset);
                let a = if ch.indirect() {
                    (ch.indirect_bank as u32) << 16 | ch.count as u32
                } else {
                    (ch.a_bank as u32) << 16 | ch.table as u32
                };
                self.transfer(a, b, ch.to_b(), self.clock - 8);
                let ch = &mut self.channels[n];
                if ch.indirect() {
                    ch.count = ch.count.wrapping_add(1);
                } else {
                    ch.table = ch.table.wrapping_add(1);
                }
            }
        }
        for n in 0..8 {
            if active & (1 << n) == 0 {
                continue;
            }
            self.tick(8);
            let ch = &mut self.channels[n];
            ch.line_counter = ch.line_counter.wrapping_sub(1);
            ch.hdma_transfer = ch.line_counter & 0x80 != 0;
            if ch.line_counter & 0x7F == 0 {
                self.hdma_load(n);
            }
        }
    }

    // The buses.

    fn read_a(&mut self, addr: u32) -> u8 {
        let page = match self.pages[(addr >> 13) as usize] {
            Page::Patched(n) => {
                let patch = self.cheats.iter().find(|c| c.address == addr && !c.in_wram());
                if let Some(code) = patch {
                    self.mdr = code.value;
                    return code.value;
                }
                self.patched[n as usize]
            }
            page => page,
        };
        let v = match page {
            Page::Wram(base) => self.wram[(base | (addr & 0x1FFF)) as usize],
            Page::Rom(base) => {
                let o = (base + (addr & 0x1FFF)) as usize;
                self.cart.rom.get(o).copied().unwrap_or(self.mdr)
            }
            Page::Sram(base) => {
                let len = self.cart.ram.len();
                if len == 0 {
                    self.mdr
                } else {
                    self.cart.ram[(base + (addr & 0x1FFF)) as usize & (len - 1)]
                }
            }
            Page::Io => {
                self.effects = self.effects.wrapping_add(1);
                self.read_io(addr)
            }
            Page::Chip => {
                self.effects = self.effects.wrapping_add(1);
                self.chip_read(addr).unwrap_or(self.mdr)
            }
            Page::Open | Page::Patched(_) => self.mdr,
        };
        self.mdr = v;
        v
    }

    /// `read_a` through the fast pages' table where it can.
    #[inline(always)]
    fn read_a_quick(&mut self, addr: u32) -> u8 {
        let fast = self.fast[(addr >> 13) as usize];
        let at = (fast & !0x1FFF) as usize | (addr & 0x1FFF) as usize;
        let v = match fast & 3 {
            FAST_ROM => self.cart.rom[at],
            FAST_WRAM => self.wram[at & 0x1FFFF],
            FAST_RAM => self.cart.ram[at],
            _ => return self.read_a(addr),
        };
        self.mdr = v;
        v
    }

    fn write_a(&mut self, addr: u32, v: u8) {
        self.effects = self.effects.wrapping_add(1);
        self.mdr = v;
        let page = match self.pages[(addr >> 13) as usize] {
            Page::Patched(n) => self.patched[n as usize],
            page => page,
        };
        match page {
            Page::Wram(base) => self.wram[(base | (addr & 0x1FFF)) as usize] = v,
            Page::Sram(base) => {
                let len = self.cart.ram.len();
                if len != 0 {
                    let at = (base + (addr & 0x1FFF)) as usize & (len - 1);
                    if self.cart.ram[at] != v {
                        self.cart.ram[at] = v;
                        self.cart.generation += 1;
                    }
                }
            }
            Page::Io => self.write_io(addr, v),
            Page::Chip => self.chip_write(addr, v),
            _ => {}
        }
    }

    fn read_b(&mut self, reg: u8) -> u8 {
        match reg {
            0x34..=0x3F => {
                if reg == 0x37 {
                    if self.wrio & 0x80 != 0 {
                        let h = self.h_dot();
                        self.ppu.latch_counters(h, self.v);
                        self.latch_clock = self.clock;
                    }
                    // What it changes a loop's key holds, but for the latched H, which
                    // `skip_loop` puts right.
                    self.pure_read(u64::MAX);
                    return self.mdr;
                }
                if reg == 0x3D {
                    // The latched V and its flip-flop are in a loop's key.
                    self.pure_read(u64::MAX);
                }
                self.ppu.read(reg).unwrap_or(self.mdr)
            }
            0x00..=0x33 => self.ppu.read(reg).unwrap_or(self.mdr),
            0x40..=0x7F => {
                self.sync_apu();
                self.loop_ports.get_or_insert(self.apu.io.changes);
                self.pure_read(u64::MAX);
                self.apu.read_port(reg as usize & 3)
            }
            0x80 => {
                let v = self.wram[self.wram_addr as usize];
                self.wram_addr = (self.wram_addr + 1) & 0x1FFFF;
                v
            }
            _ => self.mdr,
        }
    }

    fn write_b(&mut self, reg: u8, v: u8) {
        match reg {
            0x00..=0x33 => {
                // OAM and VRAM writes can't change pixels drawn from here on in this line: the
                // line's sprites were found when it began, and VRAM takes writes only in
                // forced blank, when the line is black. So DMA to them draws nothing.
                if !matches!(reg, 0x02..=0x04 | 0x15..=0x19) {
                    self.ppu.catch_up(self.h() as u32 / 4);
                }
                self.ppu.write(reg, v);
            }
            0x40..=0x7F => {
                self.sync_apu();
                self.apu.write_port(reg as usize & 3, v);
            }
            0x80 => {
                self.wram[self.wram_addr as usize] = v;
                self.wram_addr = (self.wram_addr + 1) & 0x1FFFF;
            }
            0x81 => self.wram_addr = (self.wram_addr & 0x1FF00) | v as u32,
            0x82 => self.wram_addr = (self.wram_addr & 0x100FF) | (v as u32) << 8,
            0x83 => self.wram_addr = (self.wram_addr & 0x0FFFF) | ((v as u32 & 1) << 16),
            _ => {}
        }
    }

    fn read_io(&mut self, addr: u32) -> u8 {
        let a = addr as u16;
        match a {
            0x2100..=0x21FF => self.read_b(a as u8),
            0x4016 => {
                let bit = (self.shift[0] >> 15) as u8;
                self.shift[0] = self.shift[0] << 1 | 1;
                (self.mdr & 0xFC) | bit
            }
            0x4017 => {
                let bit = (self.shift[1] >> 15) as u8;
                self.shift[1] = self.shift[1] << 1 | 1;
                (self.mdr & 0xE0) | 0x1C | bit
            }
            0x4210 => {
                let v = (self.mdr & 0x70) | (self.nmi_flag as u8) << 7 | 0x02;
                if !self.nmi_flag {
                    // Nothing changes, and only an event sets the flag.
                    self.pure_read(u64::MAX);
                }
                if self.clock >= self.nmi_hold {
                    self.nmi_flag = false;
                }
                v
            }
            0x4211 => {
                let v = (self.mdr & 0x7F) | (self.irq_flag as u8) << 7;
                if self.clock >= self.irq_hold {
                    self.irq_flag = false;
                    self.cpu_work = true;
                }
                v
            }
            0x4212 => {
                let vblank = self.v >= self.vblank_line();
                let h = self.h();
                let hblank = h < 4 || h >= 1096;
                let joy = self.clock < self.auto_joy_until;
                // The same until H-blank starts or ends, or the joypad read ends; V-blank
                // starts and ends with events.
                let edge = self.line_start + if h < 4 { 4 } else if h < 1096 { 1096 } else { u64::MAX / 2 };
                self.pure_read(if joy { edge.min(self.auto_joy_until) } else { edge });
                (self.mdr & 0x3E) | (vblank as u8) << 7 | (hblank as u8) << 6 | joy as u8
            }
            0x4213 => self.wrio,
            0x4214 => self.rddiv as u8,
            0x4215 => (self.rddiv >> 8) as u8,
            0x4216 => self.rdmpy as u8,
            0x4217 => (self.rdmpy >> 8) as u8,
            0x4218..=0x421F => {
                let pad = self.joy[(a as usize - 0x4218) / 2];
                if a & 1 == 0 { pad as u8 } else { (pad >> 8) as u8 }
            }
            0x4300..=0x437F => {
                let ch = &self.channels[(a as usize >> 4) & 7];
                if Channel::has(a as u8) { ch.read(a as u8) } else { self.mdr }
            }
            _ if self.chip => self.chip_read(addr).unwrap_or(self.mdr),
            _ => self.mdr,
        }
    }

    fn write_io(&mut self, addr: u32, v: u8) {
        let a = addr as u16;
        match a {
            0x2100..=0x21FF => self.write_b(a as u8, v),
            0x4016 => {
                let latch = v & 1 != 0;
                if latch {
                    self.shift = [self.pads[0].bits(), self.pads[1].bits()];
                }
                self.latch = latch;
            }
            0x4200 => {
                let was = self.nmitimen;
                let v_irq = self.v_irq_level();
                self.nmitimen = v;
                // Turning NMI on during V-blank with the flag still up raises it at once.
                // Measured (test_nmi from byuu's test set): the instruction that writes it doesn't
                // see it, even when another of its cycles follows.
                if was & 0x80 == 0 && v & 0x80 != 0 && self.nmi_flag {
                    self.nmi_arm = 2;
                    self.cpu_work = true;
                }
                if v & 0x30 == 0 {
                    self.irq_flag = false;
                    self.cpu_work = true;
                }
                self.check_v_irq(v_irq);
                // Time up to now has run: a position already passed waits for the next line.
                self.last_event = self.last_event.max(self.h() as i32);
                self.next_event = self.find_next_event();
                self.set_horizon();
            }
            0x4201 => {
                if self.wrio & 0x80 != 0 && v & 0x80 == 0 {
                    // Measured (test_irqb): a write lands 4 clocks after a read would.
                    let (mut h, mut line) = (self.h() + 4, self.v);
                    if h >= self.line_len() {
                        h -= self.line_len();
                        line = if line + 1 == self.lines() { 0 } else { line + 1 };
                    }
                    self.ppu.latch_counters(self.h_dot_at(h), line);
                }
                self.wrio = v;
            }
            0x4202 => self.wrmpya = v,
            // Measured by blargg's muldiv tests (notes in the test ROM set): a write while
            // one runs leaves it running, the multiply clearing its sum, the divide taking
            // the dividend afresh.
            0x4203 => {
                if self.alu_steps == 0 {
                    self.rddiv = (v as u16) << 8 | self.wrmpya as u16;
                    self.alu_shift = v as u32;
                    self.alu_div = false;
                    self.alu_steps = 8;
                    self.cpu_work = true;
                    self.rdmpy = 0;
                } else if !self.alu_div {
                    self.rdmpy = 0;
                } else {
                    self.rdmpy = self.wrdiv;
                }
            }
            0x4204 => self.wrdiv = (self.wrdiv & 0xFF00) | v as u16,
            0x4205 => self.wrdiv = (self.wrdiv & 0x00FF) | (v as u16) << 8,
            0x4206 => {
                if self.alu_steps == 0 {
                    self.alu_shift = (v as u32) << 15;
                    self.alu_div = true;
                    self.alu_steps = 16;
                    self.cpu_work = true;
                    self.rdmpy = self.wrdiv;
                } else if self.alu_div {
                    self.rdmpy = self.wrdiv;
                } else {
                    self.rdmpy = 0;
                }
            }
            0x4207 => {
                self.htime = (self.htime & 0x100) | v as u16;
                // Time up to now has run: a position already passed waits for the next line.
                self.last_event = self.last_event.max(self.h() as i32);
                self.next_event = self.find_next_event();
                self.set_horizon();
            }
            0x4208 => {
                self.htime = (self.htime & 0xFF) | (v as u16 & 1) << 8;
                // Time up to now has run: a position already passed waits for the next line.
                self.last_event = self.last_event.max(self.h() as i32);
                self.next_event = self.find_next_event();
                self.set_horizon();
            }
            0x4209 | 0x420A => {
                let v_irq = self.v_irq_level();
                self.vtime = if a == 0x4209 {
                    (self.vtime & 0x100) | v as u16
                } else {
                    (self.vtime & 0xFF) | (v as u16 & 1) << 8
                };
                self.last_event = self.last_event.max(self.h() as i32);
                self.next_event = self.find_next_event();
                self.set_horizon();
                self.check_v_irq(v_irq);
            }
            0x420B => {
                self.dma_pending |= v;
                self.cpu_work |= v != 0;
            }
            0x420C => self.hdmaen = v,
            0x420D => {
                let was = std::mem::replace(&mut self.memsel, v);
                if (was ^ v) & 1 != 0 {
                    self.set_speeds(0..2048);
                }
            }
            0x4300..=0x437F => self.channels[(a as usize >> 4) & 7].write(a as u8, v),
            _ if self.chip => self.chip_write(addr, v),
            _ => {}
        }
    }

    /// One bit of the multiply (add when RDDIV's low bit is set, shift) or divide
    /// (restoring division into RDDIV, remainder in RDMPY), at the end of a CPU cycle.
    #[cold]
    fn alu_step(&mut self) {
        if self.alu_div {
            self.rddiv <<= 1;
            if self.rdmpy as u32 >= self.alu_shift {
                self.rdmpy = (self.rdmpy as u32 - self.alu_shift) as u16;
                self.rddiv |= 1;
            }
        } else if self.rddiv & 1 != 0 {
            self.rdmpy = self.rdmpy.wrapping_add(self.alu_shift as u16);
        }
        if self.alu_div {
            self.alu_shift >>= 1;
        } else {
            self.rddiv >>= 1;
            self.alu_shift <<= 1;
        }
        self.alu_steps -= 1;
    }

    /// Runs what waits for the CPU's next cycle, `speed` clocks long: a general DMA, HDMA, the
    /// refresh, or an NMI raised in $4200; then samples the interrupts. The multiply/divide
    /// steps also keep the CPU on this path.
    #[inline(never)]
    fn run_cpu_work(&mut self, speed: u16) {
        self.run_cpu_work_until(|_| speed);
    }

    /// The same, for a cycle whose length the interrupts sampled decide; returns it.
    fn run_cpu_work_until(&mut self, speed: impl Fn(&Self) -> u16) -> u16 {
        // A refresh, or HDMA to registers no loop reads, only holds the CPU up (`held`).
        let quiet = self.dma_pending == 0
            && !self.hdma_init_due
            && (!self.hdma_due || self.hdma_unseen())
            && self.nmi_arm == 0
            && self.alu_steps == 0;
        let seen = (self.nmi_seen, self.irq_seen);
        let (from, mdr) = (self.clock, self.mdr);
        self.cpu_work = false;
        self.refresh();
        if self.nmi_arm != 0 {
            self.nmi_arm -= 1;
            self.nmi_pending |= self.nmi_arm == 0;
        }
        self.sample_interrupts();
        let speed = speed(self);
        if std::mem::take(&mut self.dma_armed) {
            self.dma_stop(speed);
            self.refresh();
        } else {
            let hdma = self.hdma_due && !std::mem::take(&mut self.hdma_late);
            self.dma_armed = self.dma_pending != 0 || self.hdma_init_due || hdma;
        }
        if quiet && seen == (self.nmi_seen, self.irq_seen) {
            self.held += self.clock - from;
            self.mdr_taint |= self.mdr != mdr;
        } else {
            self.effects = self.effects.wrapping_add(1);
        }
        self.cpu_work = self.dma_pending != 0
            || self.hdma_init_due
            || self.hdma_due
            || self.refresh_due
            || self.nmi_arm != 0
            || self.cpu_work
            || self.alu_steps != 0
            || self.mdr_taint;
        speed
    }

    /// Whether the HDMA due writes only registers whose values no loop reads: it goes to the
    /// B bus, and not to WRAM's port or SETINI (which moves V-blank, seen in $4212).
    fn hdma_unseen(&self) -> bool {
        (0..8).all(|n| {
            let ch = &self.channels[n];
            // Nearly always: the PPU's registers but the last.
            if self.hdmaen & (1 << n) == 0 || ch.b_addr < 0x30 && ch.to_b() {
                return true;
            }
            let unseen = |o: &u8| {
                let b = ch.b_addr.wrapping_add(*o);
                b & 0xFC != 0x80 && b != 0x33
            };
            self.hdmaen & (1 << n) == 0 || ch.hdma_done || !ch.hdma_transfer || (ch.to_b() && dma::pattern(ch.control).iter().all(unseen))
        })
    }

    // The CPU's cycles when `cpu_work` has something waiting.

    #[inline(never)]
    fn read_slow(&mut self, addr: u32) -> u8 {
        let speed = self.speed(addr);
        self.run_cpu_work(speed);
        self.go_on(addr, self.fast[(addr >> 13) as usize], self.clock, true);
        self.tick(speed);
        // A read off memory may show the bus's last value, which a hold just changed.
        if std::mem::take(&mut self.mdr_taint) && self.fast[(addr >> 13) as usize] & 3 == 0 {
            self.effects = self.effects.wrapping_add(1);
        }
        let v = self.read_a(addr);
        if self.alu_steps != 0 {
            self.alu_step();
        }
        v
    }

    #[inline(never)]
    fn write_slow(&mut self, addr: u32, value: u8) {
        let speed = self.speed(addr);
        self.run_cpu_work(speed);
        self.go_on(addr, self.fast[(addr >> 13) as usize], self.clock, true);
        self.tick(speed);
        self.mdr_taint = false;
        // Measured (blargg's muldiv tests): a read sees the maths before this cycle's step, a
        // write lands after it.
        if self.alu_steps != 0 {
            self.alu_step();
        }
        self.write_a(addr, value);
    }

    #[inline(never)]
    fn idle_slow(&mut self) {
        self.run_cpu_work(6);
        self.tick(6);
        if self.alu_steps != 0 {
            self.alu_step();
        }
    }

    #[inline(never)]
    fn last_idle_slow(&mut self, next: u32, irq_on: bool) {
        if !self.cpu_work {
            self.read(next);
            return;
        }
        let taken = |s: &Self| s.nmi_seen || (s.irq_seen && irq_on);
        let speed = self.run_cpu_work_until(|s| if taken(s) { s.speed(next) } else { 6 });
        if taken(self) {
            self.go_on(next, self.fast[(next >> 13) as usize], self.clock, true);
        }
        self.tick(speed);
        if taken(self) {
            self.read_a(next);
        }
        if self.alu_steps != 0 {
            self.alu_step();
        }
    }

    fn sample_interrupts(&mut self) {
        self.nmi_seen = self.nmi_pending;
        self.irq_seen = self.irq_flag || (self.chip && self.cart.chip_irq());
    }
}

impl Bus for System {
    #[inline(always)]
    fn read(&mut self, addr: u32) -> u8 {
        if self.cpu_work {
            return self.read_slow(addr);
        }
        let page = (addr >> 13) as usize;
        let speed = self.fast[page] >> 4 & 0xF;
        let speed = if speed == 0 { self.uneven(addr) } else { speed as u16 };
        self.tick(speed);
        let fast = self.fast[page];
        let at = (fast & !0x1FFF) as usize | (addr & 0x1FFF) as usize;
        let v = match fast & 3 {
            FAST_ROM => self.cart.rom[at],
            FAST_WRAM => self.wram[at & 0x1FFFF],
            FAST_RAM => self.cart.ram[at],
            _ => return self.read_a(addr),
        };
        self.mdr = v;
        v
    }

    #[inline(always)]
    fn write(&mut self, addr: u32, value: u8) {
        if self.cpu_work {
            return self.write_slow(addr, value);
        }
        let page = (addr >> 13) as usize;
        let speed = self.fast[page] >> 4 & 0xF;
        let speed = if speed == 0 { self.uneven(addr) } else { speed as u16 };
        self.tick(speed);
        let fast = self.fast[page];
        if fast & 3 == FAST_WRAM {
            self.effects = self.effects.wrapping_add(1);
            self.mdr = value;
            self.wram[((fast & !0x1FFF) | (addr & 0x1FFF)) as usize & 0x1FFFF] = value;
            return;
        }
        self.write_a(addr, value);
    }

    #[inline(always)]
    fn idle(&mut self) {
        if self.cpu_work {
            return self.idle_slow();
        }
        self.tick(6);
    }

    /// WAI's cycles until an interrupt: all the ones before the next event at once, as nothing
    /// can wake it before that.
    fn wait_idle(&mut self) {
        if self.cpu_work {
            return self.idle_slow();
        }
        let n = (self.horizon - 1).saturating_sub(self.clock) / 6;
        if n == 0 {
            self.tick(6);
        } else {
            self.clock += 6 * n;
        }
    }

    #[inline(always)]
    fn last_idle(&mut self, next: u32, irq_on: bool) {
        if self.cpu_work || self.nmi_seen || (self.irq_seen && irq_on) {
            return self.last_idle_slow(next, irq_on);
        }
        self.tick(6);
    }

    fn take_nmi(&mut self) -> bool {
        if self.nmi_seen {
            self.nmi_pending = false;
            self.nmi_seen = false;
            return true;
        }
        false
    }

    fn irq(&self) -> bool {
        self.irq_seen
    }
}
