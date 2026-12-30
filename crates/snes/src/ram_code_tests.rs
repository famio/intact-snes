//! Code in work RAM, in a small ROM made here.

use crate::Snes;

/// A long call from work RAM to the ROM of the same bank ($00) pushes its return address once.
#[test]
fn a_call_from_work_ram_to_rom_in_its_bank() {
    let mut rom = vec![0; 0x8000];
    #[rustfmt::skip]
    let program = [
        0x78, 0x18, 0xFB, 0xC2, 0x30, // sei; clc; xce; rep #$30
        0xA2, 0xFF, 0x1F, 0x9A, // ldx #$1FFF; txs
        0xA2, 0x0E, 0x00, // ldx #14
        0xBD, 0x00, 0x82, 0x9D, 0x00, 0x10, // copy: lda $8200,x; sta $1000,x
        0xCA, 0xCA, 0x10, 0xF6, // dex; dex; bpl copy
        0x4C, 0x00, 0x10, // jmp $1000
    ];
    rom[..program.len()].copy_from_slice(&program);
    // sub: rtl
    rom[0x100] = 0x6B;
    // loop: jsl $008100; inc $10; tsc; sta $12; bra loop
    let moved = [0x22, 0x00, 0x81, 0x00, 0xE6, 0x10, 0x3B, 0x85, 0x12, 0x80, 0xF5];
    rom[0x200..0x200 + moved.len()].copy_from_slice(&moved);
    let header = 0x7FC0;
    rom[header..header + 21].copy_from_slice(b"INTACT QUICK TEST    ");
    rom[header + 0x15] = 0x20;
    rom[header + 0x17] = 0x05;
    rom[header + 0x19] = 0x01;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    let mut snes = Snes::new(rom, None, 48_000).unwrap();
    for _ in 0..3 {
        snes.run_frame();
    }
    let word = |at: usize| u16::from_le_bytes([snes.system.wram[at], snes.system.wram[at + 1]]);
    assert!(word(0x10) > 1000, "{}", word(0x10));
    assert_eq!(word(0x12), 0x1FFF);
}
