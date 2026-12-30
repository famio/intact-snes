//! Self-checking test ROMs from the higan/ares snes-test-roms collection (pinned in
//! tools/fetch-test-data.sh): each reports its own result, read here from WRAM, SRAM, CGRAM or
//! the text it prints.
//!
//! tools/fetch-test-data.sh, then
//! `cargo test --release -p intact-snes rom_tests -- --ignored --nocapture`.

use crate::{Buttons, Snes};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn data(path: &str) -> Vec<u8> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/snes-test-roms");
    std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn run(path: &str, frames: u32) -> Snes {
    let mut snes = Snes::new(data(path), None, 48_000).unwrap();
    for _ in 0..frames {
        snes.run_frame();
    }
    snes
}

/// paulb-nl's frame timing test: 147 cases of IRQ, NMI, DMA, HDMA and refresh timing, each
/// measured on hardware; the count that passed is in BCD at WRAM $0003.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn frame_timing() {
    let snes = run("paulb-nl-frame-timing-tests/frame_timing_test.smc", 900);
    let bcd = snes.system.wram[3];
    let passed = (bcd >> 4) as u32 * 10 + (bcd & 0x0F) as u32;
    let hundreds = if snes.system.wram[4] != 0 { snes.system.wram[4] as u32 * 100 } else { 0 };
    let passed = hundreds + passed;
    println!("frame timing: {passed}/147");
    assert_eq!(passed, 147);
}

/// Text that blargg's shell prints in the BG map at VRAM word $0800.
fn blargg_result(snes: &Snes) -> String {
    let vram = &snes.system.ppu.vram;
    let text: String = (0..32 * 32)
        .map(|i| {
            let tile = (vram[0x0800 + i] & 0x3FF) as u8;
            if (0x20..0x7F).contains(&tile) { tile as char } else { ' ' }
        })
        .collect();
    if text.contains("Passed") {
        "Passed".into()
    } else if let Some(at) = text.find("Failed") {
        text[at..].split("  ").next().unwrap_or("Failed").trim().into()
    } else {
        "no result".into()
    }
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn blargg_shell() {
    let pass = [
        "jonasquinn-test-roms/muldiv_tests/div_behavior.smc",
        "jonasquinn-test-roms/muldiv_tests/div_timing.smc",
        "jonasquinn-test-roms/muldiv_tests/mul_behavior.smc",
        "jonasquinn-test-roms/muldiv_tests/mul_timing.smc",
        "jonasquinn-test-roms/snes_mul_div_timing/div_timing.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/speed_2_freezes2.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_ram_disable_ipl.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_timer_speed.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_timer_speed2.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_timer_speed_2.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_timer_stop.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/test_timer_stop2.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/exec_io_tests/1-test_exec_from_io.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/exec_io_tests/2-test_single_instr.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/exec_io_tests/3-test_write_disable.smc",
        "jonasquinn-test-roms/blargg_2010-03-14/exec_io_tests/4-test_ram_disable.smc",
    ];
    // All 20 of its products are the ones its checksum was made from; the checksum also takes
    // in a byte its own printing leaves in B, which isn't.
    let fail = ["jonasquinn-test-roms/snes_mul_div_timing/mul_timing.smc"];
    let mut wrong = Vec::new();
    for path in pass.iter().chain(&fail) {
        let result = blargg_result(&run(path, 3000));
        println!("{result:12} {path}");
        if (result == "Passed") != pass.contains(path) {
            wrong.push(*path);
        }
    }
    assert!(wrong.is_empty(), "changed: {wrong:?}");
}

/// Sour's dma_irq_test: how many instructions run after a $420B write before an IRQ or NMI
/// that comes during the DMA. Its 19 results (README) are printed as hex at the right of the
/// BG map at VRAM word $6000.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sour_dma_irq() {
    let snes = run("Sour/SnesTests/dma_irq_test/dma_irq_test.sfc", 300);
    let text = screen_text(&snes, 0x6000);
    let got: Vec<&str> = text.iter().filter_map(|l| l.split('$').nth(1)).map(|v| v.trim()).collect();
    let want = [
        "0002", "0002", "0001", "0002", "0001", "00FF", "0001", "0002", "0001", "0001", "0001",
        "0001", "0001", "0001", "0001", "00FF", "0001", "0001", "0000",
    ];
    assert_eq!(got.get(1..), Some(&want[..]), "{text:#?}");
}

/// The rows of a 32x32 BG map holding ASCII tile numbers.
fn screen_text(snes: &Snes, map: usize) -> Vec<String> {
    let vram = &snes.system.ppu.vram;
    (0..32)
        .map(|row| {
            (0..32)
                .map(|col| {
                    let tile = (vram[map + row * 32 + col] & 0x3FF) as u8;
                    if (0x20..0x7F).contains(&tile) { tile as char } else { ' ' }
                })
                .collect::<String>()
        })
        .filter(|l| !l.trim().is_empty())
        .collect()
}

/// byuu's timing tests: the backdrop turns blue when every case passes, red on a failure.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn byuu() {
    let tests = [
        "KungFuFurby-test-ROMs/test_irq.smc",
        "KungFuFurby-test-ROMs/test_irqb.smc",
        "KungFuFurby-test-ROMs/test_irq4200.smc",
        "KungFuFurby-test-ROMs/test_irq4209.smc",
        "KungFuFurby-test-ROMs/test_nmi.smc",
        "KungFuFurby-test-ROMs/demo_irqtest.smc",
        "KungFuFurby-test-ROMs/demo_nmitest.smc",
        "KungFuFurby-test-ROMs/test_hdma.smc",
        "KungFuFurby-test-ROMs/test_hdmatiming.smc",
        "jonasquinn-test-roms/snestest_082506/test_hdma.smc",
        "jonasquinn-test-roms/test_dmavalid_v01/test_dmavalid.smc",
        "jonasquinn-test-roms/test_hdmadisable/test_hdmadisable.smc",
        "jonasquinn-test-roms/test_mdrhdma/test_dma.smc",
        "jonasquinn-test-roms/test_mdrhdma/test_dmasync.smc",
        "jonasquinn-test-roms/test_mdrhdma/test_mdrhdma.sfc",
        "jonasquinn-test-roms/test_mdrhdma2/test_mdrhdma.sfc",
    ];
    let failed: Vec<_> = tests.iter().filter(|path| run(path, 600).system.ppu.cgram[0] != 0x7C00).collect();
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// Words in which the battery RAM a ROM leaves differs from what a console left.
fn log_differs(rom: &str, frames: u32, log: &str) -> Vec<usize> {
    let snes = run(rom, frames);
    let log = data(log);
    let len = log.len().min(4096);
    (0..len / 2).filter(|i| snes.system.cart.ram[i * 2..][..2] != log[i * 2..][..2]).collect()
}

/// byuu's logs of where NMI and HDMA fall in the CPU's cycles.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn byuu_logs() {
    let nmi = "jonasquinn-test-roms/nmi_irq";
    assert_eq!(log_differs(&format!("{nmi}/nmi.smc"), 1200, &format!("{nmi}/ufo.srm")), []);
    // The first word depends on the console's version.
    let hdma = "jonasquinn-test-roms/test_hdmasync";
    let log = log_differs(&format!("{hdma}/test_hdmasync.smc"), 2000, &format!("{hdma}/test_hdmasync_data.bin"));
    assert_eq!(log, [0]);
}

/// The places of the tests in blargg's spc_smp and spc_dsp6, and how far apart they are.
const FIRST: usize = 0x8000;
const SLOT: usize = 0x1000;

/// The name a test's place starts with.
fn spc_test_name(slot: &[u8]) -> Option<String> {
    let end = slot[1..].iter().position(|&b| b == 0)? + 1;
    let name = std::str::from_utf8(&slot[1..end]).ok()?;
    name.contains('/').then(|| name.to_string())
}

/// Runs the test at `slot` alone, put in the first one's place.
fn spc_test_passes(rom: &[u8], slot: usize) -> bool {
    let next = spc_test_name(&rom[FIRST + SLOT..]).expect("a second test").replace(' ', "");
    let mut rom = rom.to_vec();
    rom.copy_within(slot..slot + SLOT, FIRST);
    let mut snes = Snes::new(rom, None, 48_000).unwrap();
    for frame in 0..3600 {
        snes.run_frame();
        if frame % 8 == 0 {
            let text: String = (0..0x400)
                .map(|i| (snes.system.ppu.vram[0x800 + i] & 0xFF) as u8 as char)
                .filter(|c| c.is_ascii_graphic())
                .collect();
            if text.contains("Failed") || text.contains("Error") {
                return false;
            }
            // It passed once the next one's name is out.
            if text.contains(&next) || text.contains("Passed") || text.contains("PASSED") {
                return true;
            }
        }
    }
    false
}

/// blargg's spc_smp and spc_dsp6: the SPC700's and S-DSP's behaviour and timing, down to the
/// cycle each register is read and written in. The ROMs stop at the first test that fails, so
/// each test is run alone.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn blargg_spc() {
    for (rom, count, known) in [
        // The boot program is this crate's own.
        ("blargg-spc-6/spc_smp.sfc", 19, &["verify IPL ROM"][..]),
        ("blargg-spc-6/spc_dsp6.sfc", 111, &[][..]),
    ] {
        let mut data = data(rom);
        data.resize(data.len().next_multiple_of(SLOT), 0);
        let tests: Vec<(usize, String)> = (FIRST..data.len())
            .step_by(SLOT)
            .filter_map(|at| Some((at, spc_test_name(&data[at..at + SLOT])?)))
            .collect();
        assert_eq!(tests.len(), count, "{rom}");
        let next = AtomicUsize::new(0);
        let failed = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while let Some((at, name)) = tests.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if !spc_test_passes(&data, *at) {
                            failed.lock().unwrap().push(name.clone());
                        }
                    }
                });
            }
        });
        let failed = failed.into_inner().unwrap();
        println!("{rom}: {}/{count}, failed: {failed:?}", count - failed.len());
        assert!(failed.len() == known.len() && failed.iter().all(|f| known.iter().any(|k| f.contains(k))));
    }
}

/// Motive's HblankEmuTest: sprites go missing when forced blank covers H-blank's sprite fetch.
/// Its screen says which way it went; the picture's hash stands for "THIS IS CORRECT".
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn hblank_force_blank() {
    let mut snes = run("Motive-test-ROMs/HblankEmuTest.sfc", 600);
    snes.run_frame();
    let hash = snes.frame().iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    println!("HblankEmuTest frame hash {hash:016X}");
    assert_eq!(hash, HBLANK_OK);
}

const HBLANK_OK: u64 = 0x1FBE_94C5_4BC9_AE1C;

/// absindx's SA-1 RAM protection test, passed on hardware: 222 cases of who may write where in
/// I-RAM and BW-RAM. WRAM $0000 ends at 1, with a 1 for each case from $0201.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sa1_ram_protection() {
    let snes = run("absindx/SA1RamProtectionTest.sfc", 900);
    let failed: Vec<usize> = (1..=222).filter(|n| snes.system.wram[0x200 + n] != 1).collect();
    assert_eq!((snes.system.wram[0], failed), (1, vec![]));
}

/// The numbers on a page of Vitor Vilela's SNES-SA1 speed test, in its order: how fast each memory
/// is to the SA-1 with the console on another or on the same. `presses` turns the pages.
fn sa1_speeds(presses: usize) -> Vec<f64> {
    let mut snes = Snes::new(data("VitorVilela7/SnesSpeedTest/speed_test_v51.sfc"), None, 48_000).unwrap();
    for frame in 0..1200 + presses * 60 {
        let right = frame >= 20 && frame < 20 + presses * 60 && (frame - 20) % 60 < 8;
        snes.set_buttons(0, Buttons { right, ..Buttons::default() });
        snes.run_frame();
    }
    let tiles: Vec<u16> = snes.system.ppu.vram.iter().map(|t| t & 0x3FF).collect();
    let mut found = vec![];
    for at in 0..tiles.len() - 8 {
        // Two digits, a dot and five more.
        let row = &tiles[at..at + 8];
        if row[2] == 0x24 && row.iter().enumerate().all(|(i, t)| i == 2 || *t < 10) {
            let digits = row.iter().filter(|t| **t < 10).fold(0, |n, t| n * 10 + *t as u32);
            found.push(digits as f64 / 1e5);
        }
    }
    found
}

/// The author's own results on a Super Famicom (img/hardware/v51-1L8B-10), to within `off`.
fn like_hardware(presses: usize, hardware: &[(&str, f64, f64)]) {
    let ours = sa1_speeds(presses);
    assert_eq!(ours.len(), hardware.len(), "{ours:?}");
    let mut wrong = 0;
    for ((what, theirs, off), ours) in hardware.iter().zip(ours) {
        let by = ours / theirs - 1.0;
        println!("{what:20} {theirs:8.5} {ours:8.5} {:+.2}%", by * 100.0);
        wrong += (by.abs() > *off) as u32;
    }
    assert_eq!(wrong, 0);
}

const FINE: f64 = 0.0005;
const NEAR: f64 = 0.004;
/// Where HDMA, or DMA with its setting up, is on the memory too.
const DMA: f64 = 0.008;

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sa1_speed_memories() {
    like_hardware(0, &[
        ("WRAM ROM", 10.06766, FINE),
        ("ROM ROM", 5.04284, FINE),
        ("WRAM I-RAM", 10.73835, FINE),
        ("ROM I-RAM", 10.73745, FINE),
        ("WRAM BW-RAM", 5.36917, FINE),
        ("ROM BW-RAM", 5.36917, FINE),
        ("I-RAM I-RAM", 3.72218, FINE),
        ("BW-RAM BW-RAM", 2.68999, FINE),
        ("HDMA ROM ROM", 8.55048, DMA),
        ("HDMA WRAM ROM", 10.05413, NEAR),
        ("DMA ROM ROM", 5.07529, NEAR),
        ("DMA ROM I-RAM", 10.63108, FINE),
        ("S-CPU ROM", 2.60616, FINE),
        ("S-CPU WRAM", 2.60616, FINE),
        ("S-CPU I-RAM", 3.47428, FINE),
        ("HDMA S-CPU ROM", 1.81015, DMA),
        ("HDMA S-CPU WRAM", 1.82368, FINE),
        ("HDMA S-CPU I-RAM", 2.42857, FINE),
    ]);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sa1_speed_alignment() {
    like_hardware(1, &[
        ("WRAM ROM-ODD", 9.47449, FINE),
        ("ROM ROM-ODD", 5.04104, FINE),
        ("WRAM ROM-16C", 10.10618, FINE),
        ("ROM ROM-16C", 5.37714, FINE),
        ("WRAM ROM-16O", 9.54462, FINE),
        ("ROM ROM-16O", 4.78096, FINE),
        ("I-RAM I-RAM-O", 3.72308, FINE),
        ("BW-RAM BW-RAM-O", 2.68909, FINE),
        ("I-RAM I-RAM16C", 3.72226, FINE),
        ("BW-RAM BW-RAM16C", 2.68953, FINE),
        ("I-RAM I-RAM16O", 3.72226, FINE),
        ("BW-RAM BW-RAM16O", 2.68953, FINE),
        ("WRAM ROM MMIO", 10.10715, FINE),
        ("RDMA MMIO ROM MMIO", 9.99849, NEAR),
        ("WDMA MMIO ROM MMIO", 9.99849, NEAR),
        ("WDMA SMMC ROM MMIO", 9.99849, NEAR),
        ("RDMA I-RAM I-RAM", 5.50620, NEAR),
        ("WDMA I-RAM I-RAM", 5.50620, NEAR),
        ("RDMA BWRAM BW-RAM", 2.70802, NEAR),
        ("WDMA BWRAM BW-RAM", 2.70802, NEAR),
    ]);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sa1_speed_jumps() {
    like_hardware(2, &[
        ("WRAM ROM (BRA)", 10.73835, FINE),
        ("ROM ROM (BRA)", 6.71778, FINE),
        ("WRAM IRAM(BRA)", 10.73835, FINE),
        ("WRAM ROM (BRL)", 10.06676, FINE),
        ("ROM ROM (BRL)", 5.76041, FINE),
        ("WRAM IRAM(BRL)", 10.73835, FINE),
        ("WRAM ROM (JMP)", 7.66974, FINE),
        ("ROM ROM (JMP)", 4.03409, FINE),
        ("WRAM IRAM(JMP)", 10.73835, FINE),
        ("WRAM ROM (JML)", 8.94803, FINE),
        ("ROM ROM (JML)", 5.04014, FINE),
        ("WRAM IRAM(JML)", 10.73745, FINE),
        ("WRAM ROM (RTS)", 10.06766, FINE),
        ("ROM ROM (RTS)", 8.05737, FINE),
        ("WRAM IRAM(RTS)", 10.73745, FINE),
        ("WRAM ROM (RTL)", 10.10618, FINE),
        ("ROM ROM (RTL)", 8.61093, NEAR),
        ("WRAM IRAM(RTL)", 10.73794, FINE),
        ("WRAM ROM (RTI)", 15.58648, FINE),
        ("ROM ROM (RTI)", 7.32808, FINE),
    ]);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh"]
fn sa1_speed_dma() {
    let mut rows = vec![("WRAM IRAM(RTI)", 16.10573, FINE)];
    // Each with the DMA's priority over the SA-1's CPU and without: it makes no difference.
    for (what, dma, core) in [
        ("ROM I-RAM", 10.13346, 0.25331),
        ("ROM BW-RAM", 5.59004, 0.13972),
        ("I-RAM BW-RAM", 5.59004, 10.34080),
        ("BW-RAM I-RAM", 5.62609, 10.40661),
    ] {
        for _ in 0..2 {
            rows.extend([(what, dma, DMA), ("  core meanwhile", core, DMA)]);
        }
    }
    like_hardware(3, &rows);
}
