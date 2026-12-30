//! Loops that wait: a few instructions that read memory (or a register that says the same for a
//! while) and come back to where they were. Until something changes what they read, or an
//! interrupt comes, only the time moves: whole rounds go by at once, and where an event falls into
//! one only its bus cycles are run, for the refresh and HDMA to come in where they would.

use crate::chip::sa1::Dance;
use crate::cpu::{Bus, Cpu, I, M};
use crate::system::{Moves, Passed, System};

/// A bus cycle of the loop.
#[derive(Clone, Copy)]
enum Cycle {
    /// Where, and what was read.
    Read(u32, u8),
    /// The same on the side of an SA-1 that waits too (`System::still`).
    Still(u32, u8),
    /// Whether the Super FX runs yet (`System::polls`), whatever else the byte says.
    Asks(u32),
    /// The SA-1's flags (`System::flags`).
    Flags(u32, u8),
    /// The register after them, which has nothing: the bus's last value.
    After(u32),
    Idle,
    /// The cycle that ends an instruction of one byte, before the one at this address.
    Last(u32),
}

/// An instruction of the loop.
struct Step {
    /// The CPU before it.
    cpu: Cpu,
    /// Where its cycles end in `Round::cycles`.
    end: usize,
    /// Whether it reads a register: then only the CPU can do it, once an event has come.
    io: bool,
}

/// A round of the loop under way.
#[derive(Default)]
pub(crate) struct Round {
    steps: Vec<Step>,
    cycles: Vec<Cycle>,
    /// The clocks it takes, with nothing holding the CPU up.
    clocks: u64,
    io: bool,
    /// What the system is like at its start, besides the CPU (`System::spin_state`).
    state: u64,
    /// The memory map it ran with (`System::maps`).
    maps: u32,
    /// How far into it it last asks whether the Super FX runs.
    asks: Option<u64>,
    /// The SA-1's flags it waits for others of.
    flags: Option<u8>,
    /// Whether it reads what stays while the SA-1 waits.
    still: bool,
    /// With an SA-1, what the round does to it.
    dance: Option<Dance>,
    /// It reads $4212 for the V-blank flag alone.
    vblank: bool,
}

/// The last few waiting loops, or the same one with other values read: next to be written over.
#[derive(Default)]
pub(crate) struct Rounds {
    rounds: [Round; ROUNDS],
    next: usize,
}

/// How many are kept.
const ROUNDS: usize = 4;

/// The most instructions a loop has here.
const STEPS: usize = 12;

/// The system, with what the CPU does on the bus written down.
struct Recorder<'a> {
    system: &'a mut System,
    round: &'a mut Round,
    /// Whether the instruction read a register, and whether it did what a waiting loop doesn't.
    io: bool,
    other: bool,
    /// Whether it asked if the Super FX runs.
    asks: bool,
}

impl Bus for Recorder<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        self.round.clocks += self.system.speed(addr) as u64;
        let effects = self.system.effects;
        let asks = self.system.polls(addr);
        let value = self.system.read(addr);
        if asks {
            self.asks = true;
            self.other |= self.system.effects != effects || !self.system.polls(addr);
            self.round.cycles.push(Cycle::Asks(addr));
            self.round.asks = Some(self.round.clocks);
            return value;
        }
        if let Some(flags) = self.system.flags(addr) {
            // Once in a round, and with nothing else that may change while the SA-1 runs.
            self.asks = true;
            self.other |= self.system.effects != effects || flags != value || self.round.flags.is_some();
            self.round.cycles.push(Cycle::Flags(addr, value));
            self.round.flags = Some(value);
            return value;
        }
        if addr & 0x40_FFFF == 0x2301 && self.system.flags(addr & !1).is_some() {
            self.asks = true;
            self.other |= self.system.effects != effects || self.round.flags != Some(value);
            self.round.cycles.push(Cycle::After(addr));
            return value;
        }
        let still = self.system.still(addr).is_some();
        self.round.still |= still;
        self.round.cycles.push(if still { Cycle::Still(addr, value) } else { Cycle::Read(addr, value) });
        if still {
            self.other |= self.system.effects != effects;
        } else if !self.system.memory(addr) {
            self.io = true;
            // Not one that reads the same till an event, or an event came. A counter latch is no
            // register for here.
            self.other |= self.system.effects != effects || self.system.latches(addr);
        }
        value
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.other = true;
        self.system.write(addr, value);
    }

    fn idle(&mut self) {
        self.round.cycles.push(Cycle::Idle);
        self.round.clocks += 6;
        self.system.idle();
    }

    fn take_nmi(&mut self) -> bool {
        let taken = self.system.take_nmi();
        self.other |= taken;
        taken
    }

    fn irq(&self) -> bool {
        self.system.irq()
    }

    fn last_idle(&mut self, next: u32, irq_on: bool) {
        self.round.cycles.push(Cycle::Last(next));
        self.round.clocks += 6;
        self.system.last_idle(next, irq_on);
    }

    fn wait_idle(&mut self) {
        self.other = true;
        self.system.wait_idle();
    }
}

impl Rounds {
    /// Knows none: the memory map may be another's.
    pub(crate) fn forget(&mut self) {
        for round in &mut self.rounds {
            round.steps.clear();
        }
    }
}

impl Rounds {
    /// The round the CPU is at the start of.
    fn known(&self, cpu: &Cpu, system: &System) -> Option<usize> {
        self.rounds.iter().position(|round| round.begins(cpu, system))
    }
}

impl Round {
    /// Takes the CPU, come to step `n` with other values, through the rest of the round, as long as
    /// it goes the same way. Whether it came to its start.
    fn goes_round(&self, n: usize, cpu: &mut Cpu, system: &mut System) -> bool {
        let at = |cpu: &Cpu, step: &Step| (cpu.pc, cpu.pbr) == (step.cpu.pc, step.cpu.pbr);
        let rest = if n == 0 { &[] } else { &self.steps[n..] };
        for step in rest {
            if !at(cpu, step) || system.stirs(cpu.p & I != 0) || system.frame_done {
                return false;
            }
            cpu.step(system);
            cpu.jumped = false;
        }
        at(cpu, &self.steps[0]) && !system.frame_done
    }

    /// Runs a round of what may be a waiting loop, the CPU at its start, and writes it down.
    /// Whether it is one.
    fn record(&mut self, cpu: &mut Cpu, system: &mut System) -> bool {
        self.steps.clear();
        self.cycles.clear();
        self.clocks = 0;
        self.io = false;
        self.asks = None;
        self.flags = None;
        self.still = false;
        self.dance = None;
        self.vblank = false;
        cpu.jumped = false;
        let start = cpu.clone();
        self.state = system.spin_state();
        self.maps = system.maps;
        system.take_loop_end();
        loop {
            if system.stirs(cpu.p & I != 0) {
                return false;
            }
            let before = cpu.clone();
            let mut bus = Recorder { system, round: self, io: false, other: false, asks: false };
            bus.system.only_asked = bus.system.only_asks(cpu);
            cpu.step(&mut bus);
            bus.system.only_asked = false;
            let (io, other, asks) = (bus.io, bus.other, bus.asks);
            cpu.jumped = false;
            self.steps.push(Step { cpu: before, end: self.cycles.len(), io: io || asks });
            self.io |= io;
            // An IRQ may come in a loop that lets it for a while.
            if other || system.frame_done || (cpu.p ^ start.p) & I != 0 {
                return false;
            }
            if *cpu == start {
                self.vblank = self.waits_for_vblank(system);
                return system.spin_state() == self.state;
            }
            if self.steps.len() == STEPS {
                return false;
            }
        }
    }

    /// Whether the round is no more than LDA or BIT $4212 with 8 bits, then BPL or BMI: it leaves
    /// nothing behind but what it read last.
    fn waits_for_vblank(&self, system: &System) -> bool {
        let [read, branch] = &self.steps[..] else { return false };
        let op = |step: &Step| system.peek((step.cpu.pbr as u32) << 16 | step.cpu.pc as u32);
        matches!(op(read), Some(0x2C | 0xAD | 0xAF))
            && matches!(op(branch), Some(0x10 | 0x30))
            && read.cpu.p & M != 0
            && self.clocks < 200
            && !system.on().1
            && self.cycles.iter().any(|cycle| matches!(*cycle, Cycle::Read(addr, _) if addr & 0x40_FFFF == 0x4212))
    }

    /// Goes on with such a round until something else than time and HDMA comes, and has the CPU, at
    /// its start, read the register once more.
    fn pass_lines(&self, cpu: &mut Cpu, system: &mut System) {
        while let Passed::Busy = system.pass_lines(self.clocks) {
            for cycle in &self.cycles {
                match *cycle {
                    Cycle::Idle => system.idle(),
                    Cycle::Last(next) => system.last_idle(next, cpu.p & I == 0),
                    Cycle::Read(addr, _) | Cycle::Still(addr, _) | Cycle::Asks(addr) | Cycle::Flags(addr, _) | Cycle::After(addr) => {
                        system.read(addr);
                    }
                }
            }
        }
        cpu.step(system);
        cpu.jumped = false;
    }

    /// Whether the CPU is at the start of this same round, and the memory it reads is as it was.
    fn begins(&self, cpu: &Cpu, system: &System) -> bool {
        self.steps.first().is_some_and(|step| step.cpu == *cpu)
            && system.spin_state() == self.state
            && system.maps == self.maps
            && self.cycles.iter().all(|cycle| match *cycle {
                Cycle::Read(addr, value) => system.peek(addr).is_none_or(|now| now == value),
                Cycle::Still(addr, value) => system.still(addr) == Some(value),
                Cycle::Asks(addr) => system.polls(addr),
                Cycle::Flags(addr, value) => system.flags(addr) == Some(value),
                _ => true,
            })
    }
}

/// The CPU is at a jump back that may be a waiting loop's (`Watch::seen`): waits with it, if it is
/// one, until it may go on, or the frame is over. The CPU is between two instructions then.
/// Whether it was one.
pub(crate) fn wait(rounds: &mut Rounds, cpu: &mut Cpu, system: &mut System) -> bool {
    system.moves.on = system.on().1;
    let waited = go_on(rounds, cpu, system);
    system.moves.on = false;
    waited
}

fn go_on(rounds: &mut Rounds, cpu: &mut Cpu, system: &mut System) -> bool {
    system.moves.list.clear();
    let (mut on, sa1) = system.on();
    let mut since = system.clock;
    let events = system.events;
    cpu.jumped = false;
    // What was read before counts again if this isn't such a loop (`Snes::spin`).
    let end = system.take_loop_end();
    // The instructions to go until every register read has been read since the last event.
    let mut stale = 0;
    let known = rounds.known(cpu, system);
    let mut at = known.unwrap_or(rounds.next);
    let mut round = &mut rounds.rounds[at];
    if known.is_some() {
        stale = round.steps.len();
    } else if round.record(cpu, system) {
        rounds.next = (at + 1) % ROUNDS;
        if system.events != events {
            system.take_loop_end();
            stale = round.steps.len();
        }
    } else {
        round.steps.clear();
        system.end_loop(end);
        return false;
    }
    let mut masked = cpu.p & I != 0;
    if round.vblank && !system.stirs(masked) {
        round.pass_lines(cpu, system);
        system.take_loop_end();
        return true;
    }
    let mut n = 0;
    loop {
        if system.stirs(masked) {
            break;
        }
        if n == 0 {
            if round.io && stale == 0 && system.loop_ended() {
                system.take_loop_end();
                stale = round.steps.len();
            }
            if sa1 && !round.io {
                if round.dance.is_none()
                    && system.moves.list.len() <= Moves::MOST
                    && system.clock - since == round.clocks && system.on().0 == on {
                    let moves = system.moves.list.iter().map(|&(clock, step)| ((clock - since) as u32, step));
                    round.dance = Some(Dance::new(moves.collect(), round.clocks, on));
                }
                match (&mut round.dance, round.flags) {
                    (Some(dance), Some(flags)) => {
                        if !round.still {
                            system.chase_rounds(dance, flags);
                        }
                    }
                    // What it does to the SA-1 isn't known yet.
                    (None, _) => {}
                    (Some(dance), None) if !dance.moves.is_empty() => system.dance_rounds(dance),
                    _ => system.skip_rounds(round.clocks, since, false),
                }
            } else if let Some(after) = round.asks {
                if !round.io {
                    system.skip_polls(round.clocks, after, masked);
                }
            } else if !round.io || stale == 0 {
                system.skip_rounds(round.clocks, since, round.io);
            }
            since = system.clock;
            system.moves.list.clear();
            on = system.on().0;
            // The next event may be close now.
            if system.stirs(masked) {
                break;
            }
        }
        let step = &round.steps[n];
        let next = if n + 1 == round.steps.len() { 0 } else { n + 1 };
        let events = system.events;
        let mut changed = false;
        if step.io {
            *cpu = step.cpu.clone();
            let effects = system.effects;
            system.only_asked = system.only_asks(cpu);
            cpu.step(system);
            system.only_asked = false;
            cpu.jumped = false;
            if *cpu != round.steps[next].cpu {
                // What it waited for, or it goes on for another round seen before.
                if !round.goes_round(next, cpu, system) {
                    return true;
                }
                let Some(other) = rounds.known(cpu, system) else {
                    return true;
                };
                at = other;
                round = &mut rounds.rounds[at];
                system.take_loop_end();
                (n, stale, since) = (0, round.steps.len(), system.clock);
                masked = cpu.p & I != 0;
                continue;
            }
            changed = system.effects != effects;
        } else {
            let from = if n == 0 { 0 } else { round.steps[n - 1].end };
            let irq_on = !masked;
            for cycle in &round.cycles[from..step.end] {
                match *cycle {
                    Cycle::Read(addr, _) | Cycle::Still(addr, _) | Cycle::Asks(addr) | Cycle::Flags(addr, _) | Cycle::After(addr) => {
                        system.read(addr);
                    }
                    Cycle::Idle => system.idle(),
                    Cycle::Last(next) => system.last_idle(next, irq_on),
                }
            }
        }
        n = next;
        stale = stale.saturating_sub(1);
        if changed || system.events != events {
            stale = round.steps.len();
            system.take_loop_end();
        }
        if system.frame_done {
            break;
        }
    }
    *cpu = round.steps[n].cpu.clone();
    true
}
