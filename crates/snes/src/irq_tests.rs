//! The H/V IRQ at the end of a line, in a small ROM made here.

use crate::Snes;

/// The IRQs that come in each of 8 interlaced frames with the IRQ at dot 337 of line `v`, and
/// the field the last one came in.
fn irqs(v: u16) -> (Vec<u8>, u8) {
    let mut rom = vec![0; 0x8000];
    let [low, high] = v.to_le_bytes();
    #[rustfmt::skip]
    let program = [
        0x78, 0x18, 0xFB, // sei; clc; xce
        0xA9, 0x01, 0x8D, 0x33, 0x21, // interlace on
        0xA9, 0x51, 0x8D, 0x07, 0x42, 0xA9, 0x01, 0x8D, 0x08, 0x42, // HTIME = 337
        0xA9, low, 0x8D, 0x09, 0x42, 0xA9, high, 0x8D, 0x0A, 0x42, // VTIME
        0xA9, 0x30, 0x8D, 0x00, 0x42, // the H/V IRQ on
        0x58, 0x80, 0xFE, // cli; loop: bra loop
    ];
    rom[..program.len()].copy_from_slice(&program);
    // lda $4211; inc $0010; lda $213F; sta $0011; rti
    let handler = [0xAD, 0x11, 0x42, 0xEE, 0x10, 0x00, 0xAD, 0x3F, 0x21, 0x8D, 0x11, 0x00, 0x40];
    rom[0x100..0x100 + handler.len()].copy_from_slice(&handler);
    let header = 0x7FC0;
    rom[header..header + 21].copy_from_slice(b"INTACT IRQ TEST      ");
    rom[header + 0x15] = 0x20;
    rom[header + 0x17] = 0x05;
    rom[header + 0x19] = 0x01;
    rom[0x7FEE..0x7FF0].copy_from_slice(&0x8100u16.to_le_bytes());
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    let mut snes = Snes::new(rom, None, 48_000).unwrap();
    for _ in 0..4 {
        snes.run_frame();
    }
    let counts = (0..8).map(|_| {
        let before = snes.system.wram[0x10];
        snes.run_frame();
        snes.system.wram[0x10].wrapping_sub(before)
    });
    (counts.collect(), snes.system.wram[0x11] >> 7)
}

/// The IRQ for dot 337 comes after its line has ended: once a frame in every line, the last
/// one too, which only every other interlaced frame has.
#[test]
fn dot_337_in_interlaced_frames() {
    assert_eq!(irqs(100).0, [1; 8]);
    assert_eq!(irqs(261).0, [1; 8]);
    // It is the first field's line, and its IRQ comes when the second has begun.
    let (counts, field) = irqs(262);
    assert_eq!(counts.iter().sum::<u8>(), 4);
    assert_eq!(field, 1);
}
