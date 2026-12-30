//! SingleStepTests' SPC700 cases: every opcode, each bus cycle compared.

use std::path::PathBuf;

use super::{Bus, Spc};
use crate::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cycle {
    /// A read, and its value unless the case leaves it out (a read thrown away).
    Read(u16, Option<u8>),
    Write(u16, u8),
    Idle,
}

struct Flat {
    memory: Vec<(u16, u8)>,
    cycles: Vec<Cycle>,
}

impl Flat {
    fn get(&self, addr: u16) -> u8 {
        self.memory.iter().rev().find(|(a, _)| *a == addr).map_or(0, |(_, v)| *v)
    }
}

impl Bus for Flat {
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.get(addr);
        self.cycles.push(Cycle::Read(addr, Some(v)));
        v
    }

    fn write(&mut self, addr: u16, value: u8) {
        self.memory.push((addr, value));
        self.cycles.push(Cycle::Write(addr, value));
    }

    fn idle(&mut self) {
        self.cycles.push(Cycle::Idle);
    }
}

fn field(state: &Json, key: &str) -> u64 {
    state.get(key).and_then(Json::as_u64).unwrap()
}

fn spc_of(state: &Json) -> Spc {
    Spc {
        a: field(state, "a") as u8,
        x: field(state, "x") as u8,
        y: field(state, "y") as u8,
        sp: field(state, "sp") as u8,
        pc: field(state, "pc") as u16,
        psw: field(state, "psw") as u8,
        halted: false,
    }
}

fn ram(state: &Json) -> Vec<(u16, u8)> {
    state
        .get("ram")
        .unwrap()
        .as_array()
        .iter()
        .map(|pair| {
            let pair = pair.as_array();
            (pair[0].as_u64().unwrap() as u16, pair[1].as_u64().unwrap() as u8)
        })
        .collect()
}

fn expected(cycles: &Json) -> Vec<Cycle> {
    cycles
        .as_array()
        .iter()
        .map(|c| {
            let c = c.as_array();
            match c[2].as_str().unwrap() {
                "wait" => Cycle::Idle,
                "read" => Cycle::Read(c[0].as_u64().unwrap() as u16, c[1].as_u64().map(|v| v as u8)),
                _ => Cycle::Write(c[0].as_u64().unwrap() as u16, c[1].as_u64().unwrap() as u8),
            }
        })
        .collect()
}

fn run_case(case: &Json) -> Result<(), String> {
    let initial = case.get("initial").unwrap();
    let last = case.get("final").unwrap();
    let mut spc = spc_of(initial);
    let mut bus = Flat { memory: ram(initial), cycles: Vec::new() };
    let want = expected(case.get("cycles").unwrap());
    let op = spc.fetch(&mut bus);
    spc.execute(&mut bus, op);
    // SLEEP and STOP go on waiting: the case stops partway through.
    while spc.halted && bus.cycles.len() < want.len() {
        bus.read(spc.pc);
        bus.idle();
    }
    let mut want_spc = spc_of(last);
    want_spc.halted = spc.halted;
    if spc != want_spc {
        return Err(format!("registers\n got  {spc:02X?}\n want {want_spc:02X?}"));
    }
    for (addr, value) in ram(last) {
        if bus.get(addr) != value {
            return Err(format!("memory {addr:04X}: got {:02X} want {value:02X}", bus.get(addr)));
        }
    }
    let got: Vec<Cycle> = bus
        .cycles
        .iter()
        .zip(want.iter().chain(std::iter::repeat(&Cycle::Idle)))
        .map(|(&g, &w)| match (g, w) {
            (Cycle::Read(a, _), Cycle::Read(_, None)) => Cycle::Read(a, None),
            _ => g,
        })
        .collect();
    if got != want {
        return Err(format!("cycles\n got  {got:02X?}\n want {want:02X?}"));
    }
    Ok(())
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn single_step_tests() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/spc700");
    let only = std::env::var("OPCODE").ok();
    let mut failed = Vec::new();
    for op in 0..=0xFFu8 {
        if only.as_ref().is_some_and(|o| !o.eq_ignore_ascii_case(&format!("{op:02x}"))) {
            continue;
        }
        let path = dir.join(format!("{op:02x}.json"));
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
            failed.push(format!("{op:02X}: {fails}/{} failed; {}", cases.len(), first.unwrap()));
        }
    }
    assert!(failed.is_empty(), "{} opcodes failed:\n{}", failed.len(), failed.join("\n"));
}
