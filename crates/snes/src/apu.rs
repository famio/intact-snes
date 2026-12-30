//! The sound module: the SPC700 with its 64 KiB of RAM, the boot ROM, three timers, the four
//! ports to the main CPU and the S-DSP. It runs behind the main CPU and is caught up whenever
//! the CPU touches a port, to the cycle and so also amid an instruction: each side sees the
//! other's writes at the right time. (Star Ocean's sound program answers before it takes the
//! bytes it was sent, some ten cycles before the next ones come.) After fullsnes's "SNES Audio Processing
//! Unit (APU)" chapters.

mod boot;
pub mod dsp;

use crate::quick::Watch;
use crate::spc::{self, Spc, quick};
use dsp::Dsp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Timer {
    enabled: bool,
    target: u8,
    /// The divider's count of the timer's own clock toward `target`.
    stage: u8,
    counter: u8,
}

crate::state::snapshot!(Timer {
    enabled: bool,
    target: u8,
    stage: u8,
    counter: u8,
});

/// What the SPC700 sees: RAM, the I/O page at $F0-$FF and the boot ROM.
#[derive(Clone)]
pub struct Io {
    pub ram: Box<[u8; 0x10000]>,
    ipl: [u8; 64],
    ipl_on: bool,
    /// What the main CPU last wrote to each port, and what the SPC700 wrote back.
    pub from_cpu: [u8; 4],
    pub to_cpu: [u8; 4],
    /// Counts the changes of `to_cpu`.
    pub changes: u32,
    dsp_addr: u8,
    pub dsp: Dsp,
    /// Cycles the DSP is behind: it catches up when the SPC700 could see or change what it
    /// does (`catch_up`), else a few samples at a time.
    dsp_owed: Owed,
    /// Whether it may read the first two pages, which the SPC700 writes to all the time.
    dsp_low: bool,
    /// The pages that are the DSP's now (`Dsp::mark`), not 0, once looked for (`marked`).
    pages: [u8; 0x100],
    marked: bool,
    /// The RAM its echo may write to until then: where from and how far.
    echo: (u16, u16),
    timers: [Timer; 3],
    /// SPC700 cycles toward each timer's next tick: 128 for timers 0 and 1, 16 for timer 2.
    divider: u8,
    /// $F0 (TEST): [`NORMAL`] in every game; anything else runs through [`Tested`].
    test: u8,
    aux: [u8; 2],
    /// Counts what can make the SPC700's next cycles differ from its last ones: a write, a
    /// read that changes something (DSP, timer counters), a port write from the CPU. While it
    /// stays put and the registers come back, the SPC700 is in a loop (`Apu::spin`).
    effects: u32,
    /// A branch was taken in the instruction just run.
    jumped: bool,
    /// SPC700 cycles run, for measuring loops.
    clock: u64,
    /// Since the last taken branch: how far the timer reads let a loop go (a counter read as
    /// 0 reads the same until it next counts), and the span of RAM read.
    loop_end: u64,
    read_lo: u16,
    read_hi: u16,
}

/// The cycles the DSP is behind by. A state has a byte for them: they are none between two frames,
/// when states are saved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Owed(u16);

impl crate::state::Snapshot for Owed {
    fn layout(out: &mut String) {
        u8::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.0 as u8).save_to(out);
    }
    fn load_from(&mut self, r: &mut crate::state::Reader, from: &crate::state::Layout) -> Result<(), crate::state::StateError> {
        let mut owed = 0u8;
        owed.load_from(r, from)?;
        self.0 = owed as u16;
        Ok(())
    }
}

crate::state::snapshot!(Io {
    ram: Box<[u8; 0x10000]>,
    ipl_on: bool,
    from_cpu: [u8; 4],
    to_cpu: [u8; 4],
    dsp_addr: u8,
    dsp: Dsp,
    dsp_owed: Owed,
    dsp_low: bool,
    echo: (u16, u16),
    timers: [Timer; 3],
    divider: u8,
    test: u8,
    aux: [u8; 2],
} skip { ipl, changes, pages, marked, effects, jumped, clock, loop_end, read_lo, read_hi });

impl Io {
    #[inline(always)]
    fn cycle(&mut self) {
        self.clock += 1;
        self.divider = self.divider.wrapping_add(1);
        if self.divider % 16 == 0 {
            self.tick_timers();
        }
        self.dsp_owed.0 += 1;
        if self.dsp_owed.0 == dsp::LAG {
            self.run_samples();
        }
    }

    /// Runs the DSP up to the SPC700's cycle.
    #[inline(never)]
    pub fn catch_up(&mut self) {
        let writable = self.ram_writable();
        self.dsp.run(std::mem::take(&mut self.dsp_owed.0) as u32, &mut self.ram, writable);
        self.watch_dsp();
    }

    /// Runs the DSP up to the last whole sample, so that the next ones run whole too.
    #[inline(never)]
    fn run_samples(&mut self) {
        let rest = (self.dsp.cycle as u16 + self.dsp_owed.0) & 31;
        self.dsp_owed.0 -= rest;
        self.catch_up();
        self.dsp_owed.0 = rest;
    }

    fn watch_dsp(&mut self) {
        self.marked = true;
        let was = std::mem::replace(&mut self.echo, self.dsp.echo_span());
        if was != self.echo {
            // It may have written over a waiting loop, or what that reads, before it left.
            self.effects = self.effects.wrapping_add(1);
        }
        self.dsp_low = self.dsp.mark(&self.ram, &mut self.pages);
    }

    /// Whether a loaded state's DSP is one it can be in, and no further behind than it falls.
    fn sane(&self) -> bool {
        self.dsp_owed.0 < dsp::LAG && self.dsp.sane() && self.timers.iter().all(|timer| timer.counter < 16)
    }

    /// Whether TEST lets writes reach RAM, the SPC700's and the DSP's echo alike.
    fn ram_writable(&self) -> bool {
        self.test & 0x06 == 0x02
    }

    #[inline(never)]
    fn tick_timers(&mut self) {
        self.tick_timer(2);
        if self.divider % 128 == 0 {
            self.tick_timer(0);
            self.tick_timer(1);
        }
    }

    fn tick_timer(&mut self, n: usize) {
        let t = &mut self.timers[n];
        if !t.enabled {
            return;
        }
        t.stage = t.stage.wrapping_add(1);
        if t.stage == t.target {
            t.stage = 0;
            t.counter = (t.counter + 1) & 0xF;
        }
    }

    /// Runs the timers on by `n` cycles, no more than leave the DSP its lag.
    fn pass(&mut self, n: u32) {
        self.clock += n as u64;
        self.dsp_owed.0 += n as u16;
        let from = self.divider as u32;
        self.divider = self.divider.wrapping_add(n as u8);
        for _ in 0..(from % 16 + n) / 16 {
            self.tick_timer(2);
        }
        for _ in 0..(from % 128 + n) / 128 {
            self.tick_timer(0);
            self.tick_timer(1);
        }
    }

    /// Runs `n` cycles as `cycle` does, a timer step or a sample at a time.
    fn skip_cycles(&mut self, mut n: u64) {
        while n > 0 {
            let to_timer = 16 - (self.divider % 16) as u64;
            let s = n.min(to_timer);
            self.clock += s - 1;
            self.divider = self.divider.wrapping_add(s as u8 - 1);
            self.dsp_owed.0 += s as u16 - 1;
            if self.dsp_owed.0 >= dsp::LAG {
                self.run_samples();
            }
            self.cycle();
            n -= s;
        }
    }

    /// Whether the echo may write to RAM in `lo..=hi`.
    fn echo_reaches(&self, (lo, hi): (u16, u16)) -> bool {
        let (from, len) = self.echo;
        lo <= hi && len != 0 && (from.wrapping_sub(lo) <= hi - lo || lo.wrapping_sub(from) < len)
    }

    /// The cycle at which timer `n`'s counter next counts.
    fn timer_counts(&self, n: usize) -> u64 {
        let t = &self.timers[n];
        if !t.enabled {
            return u64::MAX;
        }
        let period = if n == 2 { 16 } else { 128 };
        let first = period - self.divider as u64 % period;
        let steps = match t.target.wrapping_sub(t.stage) {
            0 => 256,
            k => k as u64,
        };
        self.clock + first + (steps - 1) * period
    }

    fn read_io(&mut self, addr: u16) -> u8 {
        match addr {
            0xFD..=0xFF if self.timers[addr as usize - 0xFD].counter == 0 => {
                self.loop_end = self.loop_end.min(self.timer_counts(addr as usize - 0xFD));
            }
            0xF3 | 0xFD..=0xFF => self.effects = self.effects.wrapping_add(1),
            _ => {}
        }
        match addr {
            0xF2 => self.dsp_addr,
            0xF3 => {
                if Dsp::writes(self.dsp_addr) {
                    self.catch_up();
                }
                self.dsp.read(self.dsp_addr)
            }
            0xF4..=0xF7 => self.from_cpu[addr as usize - 0xF4],
            0xF8 | 0xF9 => self.aux[addr as usize - 0xF8],
            0xFD..=0xFF => {
                let t = &mut self.timers[addr as usize - 0xFD];
                let v = t.counter;
                t.counter = 0;
                v
            }
            // $F0, $F1 and the timer targets read as 0.
            _ => 0,
        }
    }

    fn write_io(&mut self, addr: u16, value: u8) {
        match addr {
            0xF0 => {
                self.catch_up();
                let lines = self.lines();
                self.test = value;
                self.drop_lines(lines);
            }
            0xF1 => {
                for (n, t) in self.timers.iter_mut().enumerate() {
                    let on = value & (1 << n) != 0;
                    if on && !t.enabled {
                        t.stage = 0;
                        t.counter = 0;
                    }
                    t.enabled = on;
                }
                if value & 0x10 != 0 {
                    self.from_cpu[0] = 0;
                    self.from_cpu[1] = 0;
                }
                if value & 0x20 != 0 {
                    self.from_cpu[2] = 0;
                    self.from_cpu[3] = 0;
                }
                self.ipl_on = value & 0x80 != 0;
            }
            0xF2 => self.dsp_addr = value,
            0xF3 => {
                if self.dsp.ignores(self.dsp_addr, value) {
                    return;
                }
                self.catch_up();
                self.dsp.write(self.dsp_addr, value);
                self.watch_dsp();
            }
            0xF4..=0xF7 if self.to_cpu[addr as usize - 0xF4] != value => {
                self.to_cpu[addr as usize - 0xF4] = value;
                self.changes = self.changes.wrapping_add(1);
            }
            0xF8 | 0xF9 => self.aux[addr as usize - 0xF8] = value,
            0xFA..=0xFC => self.timers[addr as usize - 0xFA].target = value,
            _ => {}
        }
    }
}

impl Io {
    /// Whether TEST lets the timers count, whether they are switched on or not.
    fn timers_run(&self) -> bool {
        self.test & 0x09 == 0x08
    }

    /// The timers' clocks as they reach them, high in the second half of their period: bit 0
    /// for timers 0 and 1, bit 1 for timer 2.
    fn lines(&self) -> u8 {
        if self.timers_run() { (self.divider >> 6 & 1) | (self.divider >> 2 & 2) } else { 0 }
    }

    /// The timers step when their clock falls, from `was`.
    fn drop_lines(&mut self, was: u8) {
        let fell = was & !self.lines();
        if fell & 2 != 0 {
            self.tick_timer(2);
        }
        if fell & 1 != 0 {
            self.tick_timer(0);
            self.tick_timer(1);
        }
    }

    /// A cycle while TEST isn't as it was at power on. An access to RAM waits by bits 4-5, one
    /// to the I/O page or the boot ROM and an internal cycle by bits 6-7; in the longer waits
    /// the timers' divider misses two of the clocks (blargg's timer speed tests).
    fn waited_cycle(&mut self, ram: bool) {
        let speed = if ram { self.test >> 4 & 3 } else { self.test >> 6 };
        let clocks = [1, 2, 5, 10][speed as usize];
        self.clock += clocks as u64;
        let lines = self.lines();
        self.divider = self.divider.wrapping_add(1 << speed);
        self.drop_lines(lines);
        self.dsp_owed.0 += clocks as u16;
        self.catch_up();
    }
}

/// The SPC700's bus while TEST ($F0) isn't as it was at power on: waits, RAM that can't be
/// written or doesn't answer, stopped timers.
struct Tested<'a> {
    io: &'a mut Io,
    /// The bus's last value: what is read where nothing answers.
    last: u8,
}

/// The bus for an instruction that may not end by now. Once the time is up the rest of it does
/// nothing, and later the instruction runs again from its start: what was done of it already is
/// not done twice, but answered from `done`.
struct Until<'a, B> {
    bus: &'a mut B,
    /// SPC700 cycles left, and those run. One that waits (`Tested`) starts if any is left.
    left: u64,
    ran: u64,
    /// The bus's value in each cycle done, and how many of these this run is past.
    done: &'a mut Vec<u8>,
    at: usize,
    /// Whether the time was up before the instruction was over.
    cut: bool,
    /// Whether it is up before a write that changes what the main CPU reads, and if it was.
    hold: bool,
    held: bool,
}

impl<B: Clocked> Until<'_, B> {
    #[inline(always)]
    fn cycle(&mut self, run: impl FnOnce(&mut B) -> u8) -> u8 {
        if let Some(&value) = self.done.get(self.at) {
            self.at += 1;
            return value;
        }
        if self.cut || self.ran >= self.left {
            self.cut = true;
            return 0;
        }
        let start = self.bus.clock();
        let value = run(self.bus);
        self.ran += self.bus.clock() - start;
        self.done.push(value);
        self.at += 1;
        value
    }
}

impl<B: Clocked> spc::Bus for Until<'_, B> {
    fn read(&mut self, addr: u16) -> u8 {
        self.cycle(|bus| bus.read(addr))
    }

    fn write(&mut self, addr: u16, value: u8) {
        if self.hold && self.at == self.done.len() && !self.cut && self.bus.tells(addr, value) {
            self.cut = true;
            self.held = true;
        }
        self.cycle(|bus| {
            bus.write(addr, value);
            value
        });
    }

    fn idle(&mut self) {
        let last = self.done.last().map_or(0, |&value| value);
        self.cycle(|bus| {
            bus.idle();
            last
        });
    }

    fn jumped(&mut self) {
        // A branch is the last thing an instruction does: what comes after it is cut off, or not.
        if !self.cut {
            self.bus.jumped();
        }
    }
}

trait Clocked: spc::Bus {
    fn clock(&self) -> u64;

    /// Whether the write changes what the main CPU reads.
    fn tells(&self, addr: u16, value: u8) -> bool;
}

impl Clocked for Io {
    fn clock(&self) -> u64 {
        self.clock
    }

    fn tells(&self, addr: u16, value: u8) -> bool {
        (0xF4..=0xF7).contains(&addr) && self.to_cpu[addr as usize - 0xF4] != value
    }
}

impl Clocked for Tested<'_> {
    fn clock(&self) -> u64 {
        self.io.clock
    }

    fn tells(&self, addr: u16, value: u8) -> bool {
        self.io.tells(addr, value)
    }
}

impl Tested<'_> {
    fn is_ram(&self, addr: u16) -> bool {
        !(0xF0..0x100).contains(&addr) && !(addr >= 0xFFC0 && self.io.ipl_on)
    }
}

impl spc::Bus for Tested<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        let ram = self.is_ram(addr);
        self.io.waited_cycle(ram);
        self.last = if !ram {
            if addr < 0x100 { self.io.read_io(addr) } else { self.io.ipl[addr as usize - 0xFFC0] }
        } else if self.io.test & 0x04 == 0 {
            self.io.ram[addr as usize]
        } else {
            self.last
        };
        self.last
    }

    fn write(&mut self, addr: u16, value: u8) {
        self.io.waited_cycle(self.is_ram(addr));
        self.last = value;
        if self.io.ram_writable() {
            self.io.ram[addr as usize] = value;
        }
        if (0xF0..0x100).contains(&addr) {
            self.io.write_io(addr, value);
        }
    }

    fn idle(&mut self) {
        self.io.waited_cycle(false);
    }
}

/// TEST ($F0) at power on: no waits, RAM on and writable, timers on.
const NORMAL: u8 = 0x0A;

impl spc::Bus for Io {
    #[inline(always)]
    fn read(&mut self, addr: u16) -> u8 {
        self.cycle();
        if (0xF0..0x100).contains(&addr) {
            return self.read_io(addr);
        }
        if addr.wrapping_sub(self.echo.0) < self.echo.1 {
            self.catch_up();
        }
        self.read_lo = self.read_lo.min(addr);
        self.read_hi = self.read_hi.max(addr);
        if addr >= 0xFFC0 && self.ipl_on {
            return self.ipl[addr as usize - 0xFFC0];
        }
        self.ram[addr as usize]
    }

    #[inline(always)]
    fn write(&mut self, addr: u16, value: u8) {
        self.cycle();
        self.effects = self.effects.wrapping_add(1);
        if (0xF0..0x100).contains(&addr) {
            self.write_io(addr, value);
        }
        // What is there already changes nothing for the DSP, unless its echo is yet to be put there.
        if addr.wrapping_sub(self.echo.0) < self.echo.1
            || (addr >= 0x200 || self.dsp_low) && self.ram[addr as usize] != value && self.dsp.reads(addr, &self.ram)
        {
            self.catch_up();
            // It may have been the directory's: a sample can now be anywhere.
            self.dsp_low = true;
            self.marked = false;
        }
        // Writes reach RAM under the I/O page and the boot ROM alike.
        self.ram[addr as usize] = value;
    }

    #[inline(always)]
    fn idle(&mut self) {
        self.cycle();
    }

    fn jumped(&mut self) {
        self.jumped = true;
    }
}

/// Where the SPC700 was at a taken branch.
#[derive(Clone, Copy, Default)]
struct Spin {
    seen: bool,
    regs: [u8; 7],
    pc: u16,
    effects: u32,
    clock: u64,
    /// How far the timer reads since the branch before let a loop go, and the RAM they read.
    end: u64,
    reads: (u16, u16),
}

#[derive(Clone)]
pub struct Apu {
    pub spc: Spc,
    pub io: Io,
    /// SPC700 cycles owed: main-clock ticks times the APU's rate, less a main clock's rate for
    /// each cycle run.
    debt: i64,
    /// The bus's value in each cycle run of an instruction that isn't over (`Until`). `spc` is
    /// as it was before it.
    done: Vec<u8>,
    /// Whether that instruction runs through `Tested`: it may have changed TEST itself.
    tested: bool,
    /// Where the SPC700 was at its last two taken branches (`spin`).
    spins: [Spin; 2],
    watch: Watch,
}

crate::state::snapshot!(Apu { spc: Spc, io: Io, debt: i64, done: Vec<u8>, tested: bool } skip { spins, watch });

/// The SPC700's clock: 24.576 MHz over 24.
pub const SPC_HZ: i64 = 1_024_000;

/// The most cycles an instruction takes (DIV).
const LONGEST: u64 = 12;

impl Apu {
    pub fn new(ipl: Option<&[u8; 64]>) -> Self {
        let mut io = Io {
            ram: Box::new([0; 0x10000]),
            ipl: *ipl.unwrap_or(&boot::BOOT),
            ipl_on: true,
            from_cpu: [0; 4],
            to_cpu: [0; 4],
            changes: 0,
            dsp_addr: 0,
            dsp: Dsp::new(),
            dsp_owed: Owed(0),
            dsp_low: false,
            pages: [0; 0x100],
            marked: false,
            echo: (0, 0),
            timers: [Timer::default(); 3],
            divider: 0,
            test: NORMAL,
            aux: [0; 2],
            effects: 0,
            jumped: false,
            clock: 0,
            loop_end: u64::MAX,
            read_lo: u16::MAX,
            read_hi: 0,
        };
        let mut spc = Spc::new();
        let lo = io.ipl[0x3E];
        let hi = io.ipl[0x3F];
        spc.pc = u16::from_le_bytes([lo, hi]);
        io.timers.iter_mut().for_each(|t| *t = Timer::default());
        Self { spc, io, debt: 0, done: Vec::new(), tested: false, spins: [Spin::default(); 2], watch: Watch::NONE }
    }

    /// Runs the SPC700 for `ticks` of the main clock running at `cpu_hz`.
    pub fn run(&mut self, ticks: u64, cpu_hz: i64) {
        self.debt += ticks as i64 * SPC_HZ;
        if self.debt < cpu_hz {
            return;
        }
        // Whole cycles to run, and what is owed past them.
        let rest = self.debt % cpu_hz;
        // It stops at the time up or past it: TEST's waits are long.
        self.debt = rest - self.run_cycles::<false>((self.debt / cpu_hz) as u64) * cpu_hz;
    }

    /// Runs for `ticks` like `run`, but no cycle that changes what the main CPU reads: it stops
    /// just before the tick in which such a one is due. Returns the ticks left then, if it did.
    /// What the main CPU writes meanwhile comes too late.
    pub fn ahead(&mut self, ticks: u64, cpu_hz: i64) -> Option<u64> {
        self.debt += ticks as i64 * SPC_HZ;
        if self.debt < cpu_hz {
            return None;
        }
        let rest = self.debt % cpu_hz;
        let past = self.run_cycles::<true>((self.debt / cpu_hz) as u64);
        self.debt = rest - past * cpu_hz;
        if past >= 0 {
            return None;
        }
        let back = (self.debt - cpu_hz) / SPC_HZ + 1;
        self.debt -= back * SPC_HZ;
        Some(back as u64)
    }

    /// Runs `left` cycles, and returns how many more it ran, or with `HOLD` fewer: then it stops
    /// before a write that changes what the main CPU reads.
    fn run_cycles<const HOLD: bool>(&mut self, mut left: u64) -> i64 {
        let mut past = 0;
        while left > 0 {
            if self.io.test == NORMAL && self.done.is_empty() {
                left -= self.run_quick(left, HOLD);
                if left == 0 {
                    break;
                }
            }
            let start = self.io.clock;
            if HOLD {
                if self.io.test != NORMAL || self.step_until(left, true) {
                    return self.io.clock as i64 - start as i64 - left as i64;
                }
            } else if self.io.test == NORMAL && left >= LONGEST && self.done.is_empty() {
                self.spc.step(&mut self.io);
            } else {
                self.step_until(left, false);
            }
            let ran = self.io.clock - start;
            past = ran.saturating_sub(left);
            left = left.saturating_sub(ran);
            if std::mem::take(&mut self.io.jumped) {
                left -= self.spin(left);
            }
        }
        past as i64
    }

    /// Runs what instructions the quick way can of `left` cycles; returns the cycles.
    fn run_quick(&mut self, left: u64, hold: bool) -> u64 {
        let mut ran = 0;
        let mut again = None;
        loop {
            let io = &mut self.io;
            // The DSP catches up in the last cycle of its lag.
            let time = (left - ran).min((dsp::LAG - 1 - io.dsp_owed.0) as u64) as u32;
            // Nothing takes less than 2.
            if again.is_none() && (time < 2 || self.spc.halted) {
                return ran;
            }
            if !io.marked {
                io.marked = true;
                io.dsp.mark(&io.ram, &mut io.pages);
            }
            let around = quick::Around {
                ram: &mut io.ram,
                from_cpu: &io.from_cpu,
                to_cpu: &mut io.to_cpu,
                changes: &mut io.changes,
                hold,
                dsp_addr: &mut io.dsp_addr,
                effects: &mut io.effects,
                echo: io.echo,
                pages: &io.pages,
                watch: &mut self.watch,
                dsp: &io.dsp,
            };
            let (cycles, looped, access) = quick::run(&mut self.spc, around, time, again.take());
            io.pass(cycles);
            ran += cycles as u64;
            if looped {
                return ran + self.spin(left - ran);
            }
            let Some(access) = access else {
                return ran;
            };
            let from = io.clock;
            match access.write {
                None => again = Some((access, spc::Bus::read(io, access.addr))),
                Some((v, reads)) => {
                    if reads {
                        spc::Bus::read(io, access.addr);
                    }
                    spc::Bus::write(io, access.addr, v);
                    if let Some(v) = access.second {
                        spc::Bus::write(io, access.addr + 1, v);
                    }
                }
            }
            ran += io.clock - from;
        }
    }

    /// Runs an instruction, or as much of it as `left` cycles allow, and with `hold` not a write
    /// that changes what the main CPU reads: whether it came to one.
    #[inline(never)]
    fn step_until(&mut self, left: u64, hold: bool) -> bool {
        if self.done.is_empty() {
            self.tested = self.io.test != NORMAL;
            // The SPC700 stops for good at this speed (blargg's speed_2_freezes2).
            self.spc.halted |= self.io.test >> 6 == 2;
        }
        let before = self.spc.clone();
        let last = self.done.last().map_or(0, |&value| value);
        let done = &mut self.done;
        let (cut, held) = if !self.tested {
            let mut bus = Until { bus: &mut self.io, left, ran: 0, done, at: 0, cut: false, hold, held: false };
            self.spc.step(&mut bus);
            (bus.cut, bus.held)
        } else {
            let tested = &mut Tested { io: &mut self.io, last };
            let mut bus = Until { bus: tested, left, ran: 0, done, at: 0, cut: false, hold, held: false };
            self.spc.step(&mut bus);
            let ended = (bus.cut, bus.held);
            self.io.effects = self.io.effects.wrapping_add(1);
            ended
        };
        if cut {
            self.spc = before;
        } else {
            self.done.clear();
        }
        held
    }

    /// Whether the SPC700 is back at a taken branch with the registers it had at one of the
    /// last two, with nothing done in between but reads of memory, the ports and timer
    /// counters at 0: then it repeats the same rounds, and the timers and the DSP run on in
    /// whole rounds for as long as the debt and the timers' counts allow. The DSP's echo
    /// writes mustn't reach the RAM the rounds read. `left` cycles are to run; returns those done.
    fn spin(&mut self, left: u64) -> u64 {
        let s = &self.spc;
        let io = &mut self.io;
        let now = Spin {
            seen: true,
            regs: [s.a, s.x, s.y, s.sp, s.psw, s.halted as u8, io.ipl_on as u8],
            pc: s.pc,
            effects: io.effects,
            clock: io.clock,
            end: std::mem::replace(&mut io.loop_end, u64::MAX),
            reads: (std::mem::replace(&mut io.read_lo, u16::MAX), std::mem::replace(&mut io.read_hi, 0)),
        };
        let last = self.spins;
        let ends = [now.end, now.end.min(last[0].end)];
        let reads = [now.reads, (now.reads.0.min(last[0].reads.0), now.reads.1.max(last[0].reads.1))];
        for ((was, end), reads) in last.iter().zip(ends).zip(reads) {
            if !(was.seen && was.regs == now.regs && was.pc == now.pc && was.effects == now.effects) {
                continue;
            }
            let period = now.clock - was.clock;
            if period == 0 || self.io.echo_reaches(reads) {
                break;
            }
            let by_debt = left / period;
            let by_end = (end - 1).saturating_sub(now.clock) / period;
            let skipped = by_debt.min(by_end) * period;
            if skipped == 0 {
                break;
            }
            self.io.skip_cycles(skipped);
            // The loop came back to the round before too, as much later.
            self.spins = [Spin { clock: now.clock + skipped, ..now }, Spin { clock: last[0].clock + skipped, ..last[0] }];
            return skipped;
        }
        self.spins = [now, last[0]];
        0
    }

    /// After a state is loaded: loops seen before are gone.
    pub fn loaded(&mut self) {
        self.spins = [Spin::default(); 2];
        self.watch = Watch::NONE;
        // What it looks out for isn't in the state (`Dsp::mark`).
        self.io.watch_dsp();
    }

    pub fn read_port(&self, n: usize) -> u8 {
        self.io.to_cpu[n]
    }

    /// Whether a loaded state's sound module is one it can be in.
    pub fn sane(&self, cpu_hz: i64) -> bool {
        // Less than a cycle is owed, or some were run past the time: no more than the longest
        // instruction's 12 with TEST's longest waits, 10 each.
        (-120 * cpu_hz..cpu_hz).contains(&self.debt) && self.done.len() < LONGEST as usize && self.io.sane()
    }

    pub fn write_port(&mut self, n: usize, value: u8) {
        self.io.from_cpu[n] = value;
        self.io.effects = self.io.effects.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spc::Bus;

    /// The main CPU sees a port's new value from the cycle that writes it on, and the SPC700 what
    /// is there in the cycle that reads it.
    #[test]
    fn ports_change_in_the_cycle_that_writes_them() {
        let mut apu = Apu::new(None);
        // mov $f4, #$12; movw $f5, ya; bra on itself. The writes are in cycle 5, and 9 and 10.
        apu.io.ram[0x200..0x207].copy_from_slice(&[0x8F, 0x12, 0xF4, 0xDA, 0xF5, 0x2F, 0xFE]);
        (apu.spc.pc, apu.spc.a, apu.spc.y) = (0x200, 0x34, 0x56);
        // 21 clocks to a cycle.
        let hz = SPC_HZ * 21;
        for clock in 1..=400 {
            apu.run(1, hz);
            let ports = std::array::from_fn(|n| apu.read_port(n));
            let from = |cycle, value| if clock >= cycle * 21 { value } else { 0 };
            assert_eq!(ports, [from(5, 0x12), from(9, 0x34), from(10, 0x56), 0], "{clock}");
        }

        // movw ya, $f4 reads in cycles 3 and 5, and the main CPU writes to both ports at once.
        for clock in 1..=126 {
            let mut apu = Apu::new(None);
            apu.io.ram[0x200..0x204].copy_from_slice(&[0xBA, 0xF4, 0x2F, 0xFE]);
            apu.spc.pc = 0x200;
            apu.run(clock, hz);
            apu.write_port(0, 1);
            apu.write_port(1, 1);
            apu.run(400, hz);
            assert_eq!((apu.spc.a, apu.spc.y), ((clock < 3 * 21) as u8, (clock < 5 * 21) as u8), "{clock}");
        }
    }

    /// Whatever the SPC700 runs, it doesn't matter how often it is caught up.
    #[test]
    fn stops_amid_instructions_change_nothing() {
        use intact_state::Snapshot;
        for seed in 1..=400u32 {
            let mut rng = seed.wrapping_mul(0x9E37_79B9);
            let mut random = move || {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng >> 3
            };
            let mut whole = Apu::new(None);
            for b in whole.io.ram.iter_mut() {
                // SLEEP and STOP would end it.
                *b = Some(random() as u8).filter(|b| !matches!(b, 0xEF | 0xFF)).unwrap_or(0);
            }
            whole.spc.pc = 0x200;
            let mut parts = whole.clone();
            for _ in 0..50 {
                let ports = random().to_le_bytes();
                for apu in [&mut whole, &mut parts] {
                    ports.iter().enumerate().for_each(|(n, &value)| apu.write_port(n, value));
                }
                let mut left = 5000;
                whole.run(left, SPC_HZ * 21);
                while left > 0 {
                    // Half of them so short that no instruction goes the quick way.
                    let ticks = (random() as u64 % if seed % 2 == 0 { 200 } else { 21 }).min(left);
                    parts.run(ticks, SPC_HZ * 21);
                    left -= ticks;
                }
                let state = [&mut whole, &mut parts].map(|apu| {
                    apu.io.catch_up();
                    let mut state = Vec::new();
                    apu.save_to(&mut state);
                    state
                });
                assert!(state[0] == state[1], "seed {seed}");
            }
        }
    }

    /// The quick way does what the SPC700 does with a DSP that is never behind.
    #[test]
    fn the_quick_way_is_as_a_dsp_never_behind() {
        for seed in 1..=8u32 {
            let mut rng = seed.wrapping_mul(0x9E37_79B9);
            let mut random = move || {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng >> 3
            };
            let mut quick = Apu::new(None);
            for b in quick.io.ram.iter_mut() {
                *b = Some(random() as u8).filter(|b| !matches!(b, 0xEF | 0xFF)).unwrap_or(0);
            }
            quick.spc.pc = 0x200;
            let mut exact = quick.clone();
            while quick.io.clock < 250_000 {
                let value = random() as u8;
                quick.write_port(value as usize & 3, value);
                exact.write_port(value as usize & 3, value);
                if quick.run_quick(2 + value as u64 / 2, false) == 0 {
                    quick.spc.step(&mut quick.io);
                }
                if quick.io.test != NORMAL {
                    break;
                }
                while exact.io.clock < quick.io.clock {
                    exact.spc.step(&mut Exact(&mut exact.io));
                }
                let mut now = quick.clone();
                now.io.catch_up();
                assert!((now.io.clock, &now.spc) == (exact.io.clock, &exact.spc), "seed {seed}");
                assert!(now.io.ram == exact.io.ram && now.io.dsp.regs == exact.io.dsp.regs, "seed {seed}");
            }
        }
    }

    struct Exact<'a>(&'a mut Io);

    impl Bus for Exact<'_> {
        fn read(&mut self, addr: u16) -> u8 {
            let value = self.0.read(addr);
            self.0.catch_up();
            value
        }

        fn write(&mut self, addr: u16, value: u8) {
            self.0.write(addr, value);
            self.0.catch_up();
        }

        fn idle(&mut self) {
            self.0.idle();
            self.0.catch_up();
        }

        fn jumped(&mut self) {}
    }

    /// `ahead` stops one tick before the first change of a port, as far as `run` runs by then.
    #[test]
    fn ahead_stops_before_a_port_changes() {
        use intact_state::Snapshot;
        const HZ: i64 = SPC_HZ * 21 - 12_345;
        let mut stops = 0;
        for seed in 1..=3000u32 {
            let mut rng = seed.wrapping_mul(0x9E37_79B9);
            let mut random = move || {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng >> 3
            };
            let mut ahead = Apu::new(None);
            for b in ahead.io.ram.iter_mut() {
                // The ports come up often.
                *b = if random() % 8 == 0 { 0xF4 + (random() % 4) as u8 } else { random() as u8 };
            }
            ahead.spc.pc = 0x200;
            ahead.run(random() as u64 % 5000, HZ);
            for _ in 0..20 {
                let mut run = ahead.clone();
                let ticks = random() as u64 % 3000;
                let left = ahead.ahead(ticks, HZ);
                run.run(ticks - left.unwrap_or(0), HZ);
                assert_eq!(run.io.changes, ahead.io.changes, "seed {seed}");
                let state = [&mut run, &mut ahead].map(|apu| {
                    apu.io.catch_up();
                    let mut state = Vec::new();
                    apu.save_to(&mut state);
                    state
                });
                assert!(state[0] == state[1], "seed {seed}");
                // With TEST on it doesn't go ahead.
                if left.is_some() && run.io.test == NORMAL {
                    stops += 1;
                    run.run(1, HZ);
                    assert_ne!(run.io.changes, ahead.io.changes, "seed {seed}");
                    ahead = run;
                }
            }
        }
        assert!(stops > 1000, "{stops}");
    }

    /// Every instruction the quick way has does what `Spc::step` does, in as many cycles.
    #[test]
    fn the_quick_way_is_the_same() {
        let mut rng = 0x9E37_79B9u32;
        let mut random = move || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng >> 3
        };
        let mut quick = Apu::new(None);
        quick.io.ram.iter_mut().for_each(|b| *b = random() as u8);
        let mut done = [0u32; 256];
        for case in 0..256 * 400u32 {
            let op = case as u8;
            // The echo is on, and somewhere else each time; the directory and the samples too.
            if case % 512 == 0 {
                let io = &mut quick.io;
                for (reg, value) in [(0x6C, random() as u8 & 0x20), (0x6D, random() as u8), (0x7D, 1), (0x5D, random() as u8)] {
                    io.dsp.write(reg, value);
                }
                for _ in 0..0x1000 {
                    io.idle();
                }
                io.catch_up();
            }
            quick.spc = Spc {
                a: random() as u8,
                x: random() as u8,
                y: random() as u8,
                sp: random() as u8,
                pc: 0x100 + (random() % 0xFE00) as u16,
                psw: random() as u8,
                halted: false,
            };
            quick.io.ram[quick.spc.pc as usize] = op;
            quick.write_port(random() as usize & 3, random() as u8);
            quick.io.catch_up();
            let mut plain = quick.clone();
            let left = 2 + random() as u64 % 30;
            let from = quick.io.clock;
            let ran = quick.run_quick(left, false);
            assert!(ran <= left && quick.io.clock - from == ran);
            if ran == 0 {
                continue;
            }
            done[op as usize] += 1;
            let first = plain.spc.clone();
            while plain.io.clock - from < ran {
                plain.spc.step(&mut plain.io);
            }
            assert_eq!((plain.io.clock - from, &plain.spc), (ran, &quick.spc), "{op:02X} {first:?}");
            assert!(plain.io.ram == quick.io.ram, "{op:02X} {first:?}");
            let rest = |io: &Io| (io.to_cpu, io.dsp_addr, io.divider, io.dsp_owed.0, io.timers);
            assert_eq!(rest(&plain.io), rest(&quick.io), "{op:02X} {first:?}");
        }
        assert!(done.iter().filter(|&&n| n > 100).count() == 256 - 39, "{done:?}");
    }

    /// The same for an instruction that changes TEST and has cycles left: MOVW $F0,YA goes on to $F1.
    #[test]
    fn stops_after_a_write_to_test_change_nothing() {
        for test in [0x8A, 0x5A, 0xCA, 0x08] {
            let mut whole = Apu::new(None);
            whole.io.ram[0x200..0x204].copy_from_slice(&[0xDA, 0xF0, 0x2F, 0xFE]);
            (whole.spc.pc, whole.spc.a, whole.spc.y) = (0x200, test, 0x31);
            whole.write_port(0, 1);
            let mut parts = whole.clone();
            whole.run(2100, SPC_HZ * 21);
            (0..2100).for_each(|_| parts.run(1, SPC_HZ * 21));
            for apu in [&whole, &parts] {
                assert!(!apu.io.ipl_on && apu.io.from_cpu[0] == 0 && apu.io.timers[0].enabled, "{test:02X}");
            }
            assert_eq!((&whole.spc, whole.io.clock, whole.debt), (&parts.spc, parts.io.clock, parts.debt), "{test:02X}");
        }
    }

    /// The echo the DSP still owes doesn't go over what the SPC700 writes there after it.
    #[test]
    fn writes_into_the_echo_stay() {
        let mut lagging = Apu::new(None).io;
        let mut exact = lagging.clone();
        for io in [&mut lagging, &mut exact] {
            // A constant echo that feeds back, over $0200-$09FF.
            io.ram[0x200..0xA00].fill(0x20);
            for (reg, value) in [(0x6C, 0x00), (0x6D, 0x02), (0x7D, 0x01), (0x0D, 0x40), (0x7F, 0x7F)] {
                io.write(0xF2, reg);
                io.write(0xF3, value);
            }
        }
        let mut read = 0;
        for i in 0..200_000u32 {
            // Mostly what is there already, near where the echo is.
            let addr = 0x200 + (i / 8 % 0x800) as u16;
            let value = if i % 3 == 0 { exact.ram[addr as usize] } else { 0x20 };
            for (io, late) in [(&mut lagging, true), (&mut exact, false)] {
                if !late {
                    io.catch_up();
                }
                if i % 5 == 0 { io.write(addr, value) } else { io.idle() }
                if !late {
                    io.catch_up();
                }
            }
            if i % 1000 == 0 {
                lagging.catch_up();
                assert!(lagging.ram == exact.ram, "cycle {i}");
                read += 1;
            }
        }
        assert_eq!(read, 200);
    }

    /// Whatever the SPC700 writes to the DSP and to the RAM it reads, falling behind gives what
    /// running every cycle in its turn does.
    #[test]
    fn lagging_matches_every_cycle() {
        let mut heard = 0;
        for seed in 1..=60u32 {
            let mut rng = seed.wrapping_mul(0x9E37_79B9);
            let mut random = move || {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng >> 3
            };
            let mut lagging = Apu::new(None).io;
            // Samples, their directory at $0300 and the echo at $0800, close together.
            for b in lagging.ram[..0x1000].iter_mut() {
                *b = random() as u8;
            }
            for i in 0..0x100 {
                lagging.ram[0x300 + i * 2 + 1] = random() as u8 & 7;
            }
            for (reg, value) in [(0x6C, 0x20), (0x0C, 0x7F), (0x1C, 0x7F), (0x5D, 3), (0x6D, 8)] {
                lagging.dsp.write(reg, value);
            }
            lagging.watch_dsp();
            let mut exact = lagging.clone();
            for step in 0..20_000u32 {
                let (addr, value) = match random() % 64 {
                    0 => (0xF2, [0x00, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07][random() as usize % 7] | (random() as u8 & 0x70)),
                    1 => (0xF2, [0x4C, 0x5C, 0x7C, 0x2D, 0x3D, 0x4D, 0x0D][random() as usize % 7]),
                    2 | 3 if lagging.dsp_addr & 0xF == 4 => (0xF3, random() as u8 & 0x3F),
                    2 | 3 => (0xF3, random() as u8),
                    4 => (0x300 + (random() as u16 & 0x7E) * 2 + 1, random() as u8 & 7),
                    5..=12 => (random() as u16 & 0x7FF, random() as u8),
                    13 => {
                        for (reg, value) in [(0x5D, 3), (0x6D, 8), (0x7D, 1), (0x6C, random() as u8 & 0x20)] {
                            for io in [&mut lagging, &mut exact] {
                                io.catch_up();
                                io.dsp.write(reg, value);
                                io.watch_dsp();
                            }
                        }
                        continue;
                    }
                    _ => {
                        lagging.idle();
                        exact.idle();
                        exact.catch_up();
                        continue;
                    }
                };
                // The directory's low bytes and the I/O page stay as they are.
                if (0xF4..0x100).contains(&addr) || (0x300..0x500).contains(&addr) && addr & 1 == 0 {
                    continue;
                }
                lagging.write(addr, value);
                exact.write(addr, value);
                exact.catch_up();
                if random() % 512 == 0 {
                    assert_eq!(lagging.read(0xF3), exact.read(0xF3), "seed {seed} step {step}");
                }
            }
            lagging.catch_up();
            assert!(lagging.ram == exact.ram && lagging.dsp.samples == exact.dsp.samples, "seed {seed}");
            assert!((0..128).all(|r| lagging.dsp.read(r) == exact.dsp.read(r)), "seed {seed}");
            heard += exact.dsp.samples.iter().any(|&s| s != 0) as u32;
        }
        assert!(heard > 50, "only {heard} made a sound");
    }
}
