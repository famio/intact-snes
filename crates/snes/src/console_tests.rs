//! The console as a host uses it, with small games made here: cheats, saves, states, the chips' dumps and clocks, and
//! what is refused.

use crate::{RomError, SaveError, Snes, cheat, chip_dump, save_fits};

fn run(snes: &mut Snes, frames: usize) -> (Vec<u8>, Vec<i16>) {
    let mut audio = Vec::new();
    for _ in 0..frames {
        snes.run_frame();
        audio.extend_from_slice(snes.frame_samples());
    }
    (snes.frame().to_vec(), audio)
}

/// Saves a state mid-run, runs on, loads it back and runs again: the picture and sound must match. It needs a ROM:
/// `SNES_ROM=path cargo test --release -p intact-snes state_round_trip`.
#[test]
fn state_round_trip() {
    let Ok(path) = std::env::var("SNES_ROM") else {
        eprintln!("SNES_ROM not set, skipped");
        return;
    };
    let rom = std::fs::read(path).unwrap();
    let mut snes = Snes::new(rom.clone(), None, 48_000).unwrap();
    run(&mut snes, 90);
    let mut state = Vec::new();
    snes.save_state(&mut state);
    let first = run(&mut snes, 120);

    // Into the same machine, and into a fresh one.
    snes.load_state(&state).unwrap();
    assert!(run(&mut snes, 120) == first, "same machine differs");
    let mut fresh = Snes::new(rom, None, 48_000).unwrap();
    fresh.load_state(&state).unwrap();
    assert!(run(&mut fresh, 120) == first, "fresh machine differs");

    let mut snap = Vec::new();
    fresh.save_snapshot(&mut snap);
    let next = run(&mut fresh, 30);
    fresh.load_snapshot(&snap).unwrap();
    assert!(run(&mut fresh, 30) == next, "snapshot differs");
    eprintln!("state {} bytes, snapshot {} bytes", state.len(), snap.len());
}

/// A LoROM game that copies the ROM byte at $00:9000 to work RAM $0010 forever.
fn copier() -> Vec<u8> {
    let mut rom = vec![0; 0x8000];
    // sei; clc; xce; loop: lda $9000; sta $0010; bra loop
    let program = [0x78, 0x18, 0xFB, 0xAD, 0x00, 0x90, 0x8D, 0x10, 0x00, 0x80, 0xF8];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x1000] = 0x11;
    let header = 0x7FC0;
    rom[header..header + 21].copy_from_slice(b"INTACT CHEAT TEST    ");
    rom[header + 0x15] = 0x20;
    rom[header + 0x17] = 0x05;
    rom[header + 0x19] = 0x01;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn cheats_patch_the_cartridge_and_set_work_ram() {
    let mut snes = Snes::new(copier(), None, 48_000).unwrap();
    snes.run_frame();
    assert_eq!(snes.system.wram[0x10], 0x11);
    // A Pro Action Replay code for the ROM byte, and one for work RAM.
    snes.set_cheats(&cheat::codes("00900022\n7E002033"));
    snes.run_frame();
    snes.run_frame();
    assert_eq!(snes.system.wram[0x10], 0x22);
    assert_eq!(snes.system.wram[0x20], 0x33);
    // Of an address past the bus's 24 lines the rest counts.
    let codes = [0xFF00_9000, 0x017E_0020].map(|address| cheat::Code {
        format: cheat::Format::ProActionReplay,
        address,
        value: 0x22,
    });
    snes.set_cheats(&codes);
    snes.run_frame();
    snes.run_frame();
    assert_eq!([snes.system.wram[0x10], snes.system.wram[0x20]], [0x22; 2]);
    // A state loaded keeps the cheats on.
    let mut state = Vec::new();
    snes.save_state(&mut state);
    snes.load_state(&state).unwrap();
    snes.system.wram[0x10] = 0;
    snes.run_frame();
    assert_eq!(snes.system.wram[0x10], 0x22);
    snes.set_cheats(&[]);
    snes.run_frame();
    assert_eq!(snes.system.wram[0x10], 0x11);
}

/// A HiROM game with a DSP-1 that has it multiply $4000 by $4000 forever, and keeps the
/// product in work RAM $0010.
fn dsp_game() -> Vec<u8> {
    let mut rom = vec![0; 0x1_0000];
    let program = [
        0x78, 0x18, 0xFB, // sei; clc; xce
        0xA0, 0x00, 0x88, 0xD0, 0xFD, // again: ldy #0; pause: dey; bne pause
        0xA2, 0x00, // ldx #0
        0xAD, 0x00, 0x70, 0x10, 0xFB, // give: lda $7000; bpl give
        0xBD, 0x00, 0x90, 0x8D, 0x00, 0x60, // lda $9000,x; sta $6000
        0xE8, 0xE0, 0x05, 0xD0, 0xF0, // inx; cpx #5; bne give
        0xA2, 0x00, // ldx #0
        0xAD, 0x00, 0x70, 0x10, 0xFB, // take: lda $7000; bpl take
        0xAD, 0x00, 0x60, 0x95, 0x10, // lda $6000; sta $10,x
        0xE8, 0xE0, 0x02, 0xD0, 0xF1, // inx; cpx #2; bne take
        0x80, 0xD2, // bra again
    ];
    rom[0x8000..][..program.len()].copy_from_slice(&program);
    rom[0x9000..0x9005].copy_from_slice(&[0x00, 0x00, 0x40, 0x00, 0x40]);
    rom[0xFFC0..0xFFD5].copy_from_slice(b"SUPER MARIO KART     ");
    rom[0xFFD5..0xFFDA].copy_from_slice(&[0x31, 0x05, 0x06, 0x01, 0x01]);
    rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn a_dsp1_game_runs_without_the_chips_dump() {
    let mut snes = Snes::new(dsp_game(), None, 48_000).unwrap();
    run(&mut snes, 2);
    assert_eq!(snes.system.wram[0x10..0x12], [0x00, 0x20]);

    let mut state = Vec::new();
    snes.save_state(&mut state);
    run(&mut snes, 3);
    let mut on = Vec::new();
    snes.save_state(&mut on);
    snes.load_state(&state).unwrap();
    run(&mut snes, 3);
    let mut again = Vec::new();
    snes.save_state(&mut again);
    assert!(on == again);

    // With the dump its program runs, and a state from here is carried on with as here; put in
    // anew, or given its own state, it has the program again.
    let dump = [0; 0x2000];
    let mut dumped = Snes::new(dsp_game(), Some(&dump), 48_000).unwrap();
    let mut own = Vec::new();
    dumped.save_state(&mut own);
    dumped.load_state(&state).unwrap();
    run(&mut dumped, 3);
    let mut there = Vec::new();
    dumped.save_state(&mut there);
    assert!(on == there);
    assert!(dumped.fresh().system.cart.chips.upd.is_some());
    dumped.load_state(&state).unwrap();
    // The stand-in may be amid a transfer, where it stays.
    for _ in 0..2000 {
        dumped.use_dump();
        if dumped.system.cart.chips.upd.is_some() {
            break;
        }
        dumped.cpu.step(&mut dumped.system);
    }
    assert!(dumped.system.cart.chips.upd.is_some() && dumped.system.cart.chips.dsp1.is_none());
    dumped.load_state(&own).unwrap();
    assert!(dumped.system.cart.chips.upd.is_some());

    // One made with the dump goes on without it.
    snes.load_state(&own).unwrap();
    run(&mut snes, 2);
    assert_eq!(snes.system.wram[0x10..0x12], [0x00, 0x20]);
    let mut snes = snes.fresh();
    run(&mut snes, 2);
    assert_eq!(snes.system.wram[0x10..0x12], [0x00, 0x20]);

    // A dump cut short is told of.
    let short = Snes::new(dsp_game(), Some(&dump[..0x1000]), 48_000).unwrap_err();
    assert_eq!(short, RomError::WrongDump(chip_dump(&dsp_game()).unwrap()));
}

/// A game with an ST018 that has it add 3 to the byte at work RAM $0010 forever, counting at $0011
/// how often.
fn st018_game() -> Vec<u8> {
    let mut rom = vec![0; 0x8_0000];
    let program = [
        0x78, 0xA9, 0x01, 0x8D, 0x04, 0x38, 0x9C, 0x04, 0x38, // sei; reset the ARM, let it go
        0x64, 0x10, 0x64, 0x11, // stz $10; stz $11
        0xAD, 0x04, 0x38, 0x10, 0xFB, // ready: lda $3804; bpl ready
        0xA5, 0x10, 0x8D, 0x02, 0x38, // again: lda $10; sta $3802
        0xAD, 0x04, 0x38, 0x4A, 0x90, 0xFA, // answer: lda $3804; lsr; bcc answer
        0xAD, 0x00, 0x38, 0x85, 0x10, 0xE6, 0x11, // lda $3800; sta $10; inc $11
        0x80, 0xEC, // bra again
    ];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x7FB0..0x7FC0].copy_from_slice(b"01ABCJ\0\0\0\0\0\0\0\0\0\x02");
    rom[0x7FC0..0x7FD5].copy_from_slice(b"INTACT ST018 TEST    ");
    rom[0x7FD5..0x7FDC].copy_from_slice(&[0x20, 0xF5, 0x09, 0x03, 0, 0x33, 0]);
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

/// The program for it, as a dump of the chip: 128 KiB of program, 32 KiB of data.
fn st018_dump() -> Vec<u8> {
    let program: [u32; 8] = [
        0xE3A0C101, // mov r12, #0x40000000
        0xE59C0020, // wait: ldr r0, [r12, #0x20]
        0xE3100008, // tst r0, #8
        0x0AFFFFFC, // beq wait
        0xE5DC0010, // ldrb r0, [r12, #0x10]
        0xE2800003, // add r0, r0, #3
        0xE5CC0000, // strb r0, [r12]
        0xEAFFFFF8, // b wait
    ];
    let mut dump: Vec<u8> = program.iter().flat_map(|op| op.to_le_bytes()).collect();
    dump.resize(0x2_8000, 0);
    dump
}

#[test]
fn an_st018_game_runs_with_the_chips_dump() {
    let wanted = chip_dump(&st018_game()).unwrap();
    assert_eq!((wanted.name, wanted.len, wanted.needed), ("st018.rom", 0x2_8000, true));
    let dump = st018_dump();
    let mut snes = Snes::new(st018_game(), Some(&dump), 48_000).unwrap();
    assert!(save_fits(&st018_game(), 0x2000));
    let counted = |snes: &Snes| {
        let [sum, times] = snes.system.wram[0x10..0x12] else { unreachable!() };
        // The time may be up between the two.
        assert!([0, 3].contains(&sum.wrapping_sub(times.wrapping_mul(3))), "{sum} {times}");
        times
    };
    run(&mut snes, 2);
    let before = counted(&snes);
    let mut state = Vec::new();
    snes.save_state(&mut state);
    run(&mut snes, 3);
    assert_ne!(counted(&snes), before);
    let mut on = Vec::new();
    snes.save_state(&mut on);
    snes.load_state(&state).unwrap();
    run(&mut snes, 3);
    let mut again = Vec::new();
    snes.save_state(&mut again);
    assert!(on == again);

    // Put in anew, it has the program still.
    let mut fresh = snes.fresh();
    run(&mut fresh, 2);
    assert_eq!(counted(&fresh), before);

    // Without the dump, or with one cut short, it is refused.
    let refused = [None, Some(&dump[..0x2_0000])].map(|dump| Snes::new(st018_game(), dump, 48_000).unwrap_err());
    assert_eq!(refused, [RomError::NoDump(wanted), RomError::WrongDump(wanted)]);
}

/// Dungeon Master's board, with a program that forever gets the DSP-2 in step, has it
/// mirror $1A, and keeps what it gives in work RAM $0010.
fn dsp2_game() -> Vec<u8> {
    let mut rom = vec![0; 0x10_0000];
    let program = [
        0x78, 0x18, 0xFB, // sei; clc; xce
        0xA0, 0x00, 0x88, 0xD0, 0xFD, // again: ldy #0; pause: dey; bne pause
        0xA2, 0x04, 0xA9, 0x0F, // ldx #4; lda #$0F
        0x8F, 0x00, 0x80, 0x3F, 0xCA, 0xD0, 0xF9, // step: sta $3F8000; dex; bne step
        0xA9, 0x06, 0x8F, 0x00, 0x80, 0x3F, // lda #6; sta $3F8000
        0xA9, 0x01, 0x8F, 0x00, 0x80, 0x3F, // lda #1; sta $3F8000
        0xA9, 0x1A, 0x8F, 0x00, 0x80, 0x3F, // lda #$1A; sta $3F8000
        0xAF, 0x00, 0xC0, 0x3F, 0x29, 0x60, 0xD0, 0xF8, // wait: lda $3FC000; and #$60; bne wait
        0xAF, 0x00, 0x80, 0x3F, 0x85, 0x10, // lda $3F8000; sta $10
        0x80, 0xCE, // bra again
    ];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x7FC0..0x7FD5].copy_from_slice(b"DUNGEON MASTER       ");
    rom[0x7FD5..0x7FDC].copy_from_slice(&[0x20, 0x05, 0x0A, 0x05, 0, 0x33, 0]);
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn a_dsp2_game_runs_without_the_chips_dump() {
    let taken = chip_dump(&dsp2_game()).unwrap();
    assert_eq!((taken.name, taken.len, taken.needed), ("dsp2.rom", 0x2000, false));
    let mut snes = Snes::new(dsp2_game(), None, 48_000).unwrap();
    run(&mut snes, 2);
    assert_eq!(snes.system.wram[0x10], 0xA1);
    let mut state = Vec::new();
    snes.save_state(&mut state);
    run(&mut snes, 3);
    let mut on = Vec::new();
    snes.save_state(&mut on);
    snes.load_state(&state).unwrap();
    run(&mut snes, 3);
    let mut again = Vec::new();
    snes.save_state(&mut again);
    assert!(on == again);

    // With the dump its program runs, and a state from here goes on as here until it is put in.
    let mut dumped = Snes::new(dsp2_game(), Some(&[0; 0x2000]), 48_000).unwrap();
    let mut own = Vec::new();
    dumped.save_state(&mut own);
    dumped.load_state(&state).unwrap();
    run(&mut dumped, 3);
    let mut there = Vec::new();
    dumped.save_state(&mut there);
    assert!(on == there);
    assert!(dumped.fresh().system.cart.chips.upd.is_some());
    for _ in 0..2000 {
        dumped.use_dump();
        if dumped.system.cart.chips.upd.is_some() {
            break;
        }
        dumped.cpu.step(&mut dumped.system);
    }
    assert!(dumped.system.cart.chips.upd.is_some() && dumped.system.cart.chips.dsp2.is_none());

    // One made with the dump goes on without it, wherever in the program it was made. (This dump
    // does nothing, so the game never waits for it and goes round.)
    let ahead = |own: &mut Vec<u8>, steps| {
        let mut dumped = Snes::new(dsp2_game(), Some(&[0; 0x2000]), 48_000).unwrap();
        dumped.load_state(own).unwrap();
        for _ in 0..steps {
            dumped.cpu.step(&mut dumped.system);
        }
        own.clear();
        dumped.save_state(own);
    };
    // The pause takes 512 instructions, the rest some 25.
    ahead(&mut own, 510);
    for step in 0..50 {
        snes.load_state(&own).unwrap();
        assert!(snes.system.cart.chips.dsp2.is_some());
        snes.system.wram[0x10] = 0;
        run(&mut snes, 2);
        assert_eq!(snes.system.wram[0x10], 0xA1, "{step}");
        ahead(&mut own, 1);
    }
}

/// A game with a DSP-3 that asks for the cell at 5, 2 of a map 16 wide into work RAM $0010 forever, and
/// tells of the map only at the start.
fn dsp3_game() -> Vec<u8> {
    let mut rom = vec![0; 0x10_0000];
    let program = [
        0x78, 0x18, 0xFB, // sei; clc; xce
        0xA9, 0x06, 0x8F, 0x00, 0x80, 0x3F, // lda #6; sta $3F8000
        0xA9, 0x10, 0x8F, 0x00, 0x80, 0x3F, // lda #16; sta $3F8000
        0x8F, 0x00, 0x80, 0x3F, // sta $3F8000
        0xA9, 0x03, 0x8F, 0x00, 0x80, 0x3F, // again: lda #3; sta $3F8000
        0xA9, 0x05, 0x8F, 0x00, 0x80, 0x3F, // lda #5; sta $3F8000
        0xA9, 0x02, 0x8F, 0x00, 0x80, 0x3F, // lda #2; sta $3F8000
        0xAF, 0x00, 0xC0, 0x3F, 0x10, 0xFA, // wait: lda $3FC000; bpl wait
        0xAF, 0x00, 0x80, 0x3F, 0x85, 0x10, // lda $3F8000; sta $10
        0xAF, 0x00, 0x80, 0x3F, 0x85, 0x11, // lda $3F8000; sta $11
        0x80, 0xDA, // bra again
    ];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x7FC0..0x7FD5].copy_from_slice(b"SD GUNDAM GX         ");
    rom[0x7FD5..0x7FDC].copy_from_slice(&[0x30, 0x05, 0x0A, 0x03, 0, 0x33, 0]);
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn a_dsp3_game_runs_without_the_chips_dump() {
    let taken = chip_dump(&dsp3_game()).unwrap();
    assert_eq!((taken.name, taken.len, taken.needed), ("dsp3.rom", 0x2000, false));
    let mut snes = Snes::new(dsp3_game(), None, 48_000).unwrap();
    run(&mut snes, 2);
    assert_eq!(snes.system.wram[0x10..0x12], [0x25, 0]);
    let mut state = Vec::new();
    snes.save_state(&mut state);
    snes.system.wram[0x10] = 0;
    run(&mut snes, 3);
    let mut on = Vec::new();
    snes.save_state(&mut on);
    snes.load_state(&state).unwrap();
    run(&mut snes, 3);
    let mut again = Vec::new();
    snes.save_state(&mut again);
    assert!(on == again);

    // The game tells the chip of its map only once, so a state keeps what it was made with: one from
    // here goes on as here on a console with the dump, and one from there is refused here.
    let mut dumped = Snes::new(dsp3_game(), Some(&[0; 0x2000]), 48_000).unwrap();
    assert!(dumped.system.cart.chips.upd.is_some() && dumped.system.cart.chips.dsp3.is_none());
    let mut own = Vec::new();
    dumped.save_state(&mut own);
    dumped.load_state(&state).unwrap();
    dumped.use_dump();
    run(&mut dumped, 3);
    let mut there = Vec::new();
    dumped.save_state(&mut there);
    assert!(on == there);
    assert!(dumped.fresh().system.cart.chips.upd.is_some());
    assert!(snes.load_state(&own).is_err());
    run(&mut snes, 1);
    assert_eq!(snes.system.wram[0x10], 0x25);
}

#[test]
fn any_time_can_be_told() {
    let mut snes = Snes::new(clock_game(), None, 48_000).unwrap();
    for unix in [i64::MIN, i64::MAX, 0, i64::MAX, i64::MIN] {
        snes.set_wall_clock(unix);
        run(&mut snes, 2);
        let mut state = Vec::new();
        snes.save_state(&mut state);
        snes.load_state(&state).unwrap();
        snes = snes.fresh();
        run(&mut snes, 2);
    }
}

/// A game with an SPC7110 and its clock that reads the seconds to work RAM $0010 forever.
fn clock_game() -> Vec<u8> {
    let mut rom = vec![0; 0x20_0000];
    let program = [
        0x78, // sei; then select the clock, "read", from register 0
        0xA9, 0x01, 0x8D, 0x40, 0x48, 0xA9, 0x0C, 0x8D, 0x41, 0x48, 0x9C, 0x41, 0x48, //
        0xAD, 0x41, 0x48, 0x85, 0x10, 0xAD, 0x41, 0x48, 0x85, 0x11, // to $10 and $11
        0x9C, 0x40, 0x48, 0x80, 0xE4, // deselect, and again
    ];
    rom[0x8000..0x8000 + program.len()].copy_from_slice(&program);
    rom[0xFFC0..0xFFD5].copy_from_slice(b"INTACT CLOCK TEST    ");
    rom[0xFFD5..0xFFDC].copy_from_slice(&[0x3A, 0xF9, 0x0B, 0x03, 0, 0x33, 0]);
    rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn a_clock_shows_the_real_time_it_is_told() {
    const MINUTE: i64 = 1_798_000_020;
    let second = |snes: &Snes| snes.system.wram[0x11] * 10 + snes.system.wram[0x10];
    let mut snes = Snes::new(clock_game(), None, 48_000).unwrap();
    assert!(snes.has_clock());
    // Told each frame, at a frame rate that isn't quite the console's, it never goes back.
    let mut last = 0;
    for frame in 0..600 {
        snes.set_wall_clock(MINUTE + frame / 60);
        assert_eq!(snes.system.cart.chips.now(), MINUTE + frame / 60);
        snes.run_frame();
        let now = second(&snes);
        assert!((last..=last + 1).contains(&now), "{last} {now}");
        last = now;
    }
    assert_eq!(last, 9);
    // Untold, it goes by the console's clock, and so does a state.
    let mut state = Vec::new();
    snes.save_state(&mut state);
    run(&mut snes, 300);
    let after = second(&snes);
    assert!((13..=15).contains(&after));
    snes.load_state(&state).unwrap();
    run(&mut snes, 300);
    assert_eq!(second(&snes), after);
    // A power cycle leaves the time as it is.
    let mut fresh = snes.fresh();
    run(&mut fresh, 2);
    assert_eq!(second(&fresh), after);
}

/// Another console with the cartridge has what the battery keeps, as saved or not as before.
#[test]
fn a_fresh_console_keeps_the_save() {
    let mut rom = copier();
    rom[0x7FD6..0x7FD9].copy_from_slice(&[0x02, 0x05, 0x03]);
    let mut snes = Snes::new(rom, None, 48_000).unwrap();
    let mut save = snes.battery_save().unwrap();
    save[5] = 0x55;
    snes.load_battery_save(&save).unwrap();
    assert_eq!(snes.load_battery_save(&save[1..]), Err(SaveError::WrongSize(0x1FFF)));
    snes.set_cheats(&cheat::codes("7E002033"));
    run(&mut snes, 2);
    let mut fresh = snes.fresh();
    assert_eq!(fresh.battery_save().unwrap(), save);
    assert_eq!(fresh.save_generation(), snes.save_generation());
    run(&mut fresh, 2);
    assert_eq!(fresh.system.wram[0x20], 0x33);
    let mut none = Snes::new(copier(), None, 48_000).unwrap();
    assert_eq!(none.battery_save(), None);
    assert_eq!(none.load_battery_save(&save), Err(SaveError::NoBattery));
    for len in [0, 0x100, 0x7FFF, 0x100_8000] {
        assert_eq!(Snes::new(vec![0; len], None, 48_000).unwrap_err(), RomError::WrongSize(len));
    }
}
