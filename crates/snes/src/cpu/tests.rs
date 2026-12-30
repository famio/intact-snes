//! SingleStepTests' 65816 cases: every opcode in both modes, each bus cycle compared.

use std::path::PathBuf;

use super::{Bus, Cpu};
use crate::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cycle {
    Read(u32, u8),
    Write(u32, u8),
    Idle,
}

struct Flat {
    memory: Vec<(u32, u8)>,
    cycles: Vec<Cycle>,
}

impl Flat {
    fn get(&self, addr: u32) -> u8 {
        self.memory
            .iter()
            .rev()
            .find(|(a, _)| *a == addr)
            .map_or(0, |(_, v)| *v)
    }
}

impl Bus for Flat {
    fn read(&mut self, addr: u32) -> u8 {
        let v = self.get(addr);
        self.cycles.push(Cycle::Read(addr, v));
        v
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.memory.push((addr, value));
        self.cycles.push(Cycle::Write(addr, value));
    }

    fn idle(&mut self) {
        self.cycles.push(Cycle::Idle);
    }

    fn take_nmi(&mut self) -> bool {
        false
    }

    fn irq(&self) -> bool {
        false
    }
}

fn field(state: &Json, key: &str) -> u64 {
    state.get(key).and_then(Json::as_u64).unwrap()
}

fn cpu_of(state: &Json) -> Cpu {
    let e = field(state, "e") != 0;
    let s = field(state, "s") as u16;
    Cpu {
        a: field(state, "a") as u16,
        x: field(state, "x") as u16,
        y: field(state, "y") as u16,
        // In emulation mode S's high byte is 1, whatever the case's setup says.
        s: if e { 0x0100 | (s & 0xFF) } else { s },
        d: field(state, "d") as u16,
        dbr: field(state, "dbr") as u8,
        pbr: field(state, "pbr") as u8,
        pc: field(state, "pc") as u16,
        p: field(state, "p") as u8,
        e,
        waiting: false,
        stalled: false,
        cli_delay: false,
        sei_delay: false,
        stopped: false,
        jumped: false,
    }
}

fn ram(state: &Json) -> Vec<(u32, u8)> {
    state
        .get("ram")
        .unwrap()
        .as_array()
        .iter()
        .map(|pair| {
            let pair = pair.as_array();
            (pair[0].as_u64().unwrap() as u32, pair[1].as_u64().unwrap() as u8)
        })
        .collect()
}

fn expected(cycles: &Json) -> Vec<Cycle> {
    cycles
        .as_array()
        .iter()
        .filter_map(|c| {
            let c = c.as_array();
            let flags = c[2].as_str().unwrap();
            if flags == "--------" {
                return None;
            }
            let b = flags.as_bytes();
            let active = b[0] == b'd' || b[1] == b'p' || b[2] == b'v';
            // A read with neither VDA nor VPA is a cycle inside the CPU; a write is still a
            // write, as emulation mode's write of a modified value's old self is on the SNES.
            if !active && b[3] == b'r' {
                return Some(Cycle::Idle);
            }
            let addr = c[0].as_u64().unwrap() as u32;
            let value = c[1].as_u64().unwrap_or(0) as u8;
            Some(if b[3] == b'r' {
                Cycle::Read(addr, value)
            } else {
                Cycle::Write(addr, value)
            })
        })
        .collect()
}

/// Whether the case reads a (dp,X) pointer across a page in emulation mode with the direct page
/// off a page boundary: gilyon's cputest (checked on hardware) has its high byte wrap in the
/// page, where these cases run on past it.
fn page_wrapped_pointer(cpu: &Cpu, bus: &Flat) -> bool {
    let at = (cpu.pbr as u32) << 16 | cpu.pc as u32;
    let op = bus.get(at);
    let operand = bus.get((cpu.pbr as u32) << 16 | cpu.pc.wrapping_add(1) as u32) as u16;
    cpu.e
        && cpu.d & 0xFF != 0
        && op & 0x1F == 0x01
        && cpu.d.wrapping_add(operand).wrapping_add(cpu.x) & 0xFF == 0xFF
}

fn run_case(case: &Json) -> Result<(), String> {
    let initial = case.get("initial").unwrap();
    let last = case.get("final").unwrap();
    let mut cpu = cpu_of(initial);
    let mut bus = Flat {
        memory: ram(initial),
        cycles: Vec::new(),
    };
    if page_wrapped_pointer(&cpu, &bus) {
        return Ok(());
    }
    let mut want = expected(case.get("cycles").unwrap());
    // WDM's operand is read for real, where these cases have an idle cycle: byuu's
    // test_hdmatiming, whose times were taken on hardware, fits only a read.
    let next = (cpu.pbr as u32) << 16 | cpu.pc as u32;
    if bus.get(next) == 0x42 {
        let operand = next & 0xFF_0000 | cpu.pc.wrapping_add(1) as u32;
        want[1] = Cycle::Read(operand, bus.get(operand));
    }
    while bus.cycles.len() < want.len() && !cpu.waiting && !cpu.stopped {
        let op = cpu.fetch(&mut bus);
        cpu.execute(&mut bus, op);
    }
    let mut want_cpu = cpu_of(last);
    want_cpu.waiting = cpu.waiting;
    want_cpu.stopped = cpu.stopped;
    want_cpu.cli_delay = cpu.cli_delay;
    want_cpu.sei_delay = cpu.sei_delay;
    want_cpu.jumped = cpu.jumped;
    if cpu != want_cpu {
        return Err(format!("registers\n got  {cpu:04X?}\n want {want_cpu:04X?}"));
    }
    for (addr, value) in ram(last) {
        if bus.get(addr) != value {
            return Err(format!("memory {addr:06X}: got {:02X} want {value:02X}", bus.get(addr)));
        }
    }
    if bus.cycles != want {
        return Err(format!("cycles\n got  {:02X?}\n want {want:02X?}", bus.cycles));
    }
    Ok(())
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn single_step_tests() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/65816");
    let only = std::env::var("OPCODE").ok();
    let mut failed = Vec::new();
    for op in 0..=0xFFu8 {
        if only.as_ref().is_some_and(|o| !o.eq_ignore_ascii_case(&format!("{op:02x}"))) {
            continue;
        }
        for mode in ["n", "e"] {
            let path = dir.join(format!("{op:02x}.{mode}.json"));
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            let cases = Json::parse(&text).unwrap();
            let cases = cases.as_array();
            let mut fails = 0;
            let mut first = None;
            for case in cases {
                if let Err(e) = run_case(case) {
                    fails += 1;
                    if first.is_none() {
                        let name = case.get("name").and_then(Json::as_str).unwrap_or("");
                        first = Some(format!("{name}: {e}"));
                    }
                }
            }
            if fails > 0 {
                failed.push(format!("{op:02X}.{mode}: {fails}/{} failed; {}", cases.len(), first.unwrap()));
            }
        }
    }
    assert!(failed.is_empty(), "{} files failed:\n{}", failed.len(), failed.join("\n"));
}
