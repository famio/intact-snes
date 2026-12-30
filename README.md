# intact-snes

A Super Nintendo (Super Famicom) emulator core in Rust. It has no window, no sound output and no file
access: you give it a ROM and the buttons, and it gives you pictures and sound. It is all safe Rust,
and depends only on [intact-arm](https://crates.io/crates/intact-arm), for the one game with an ARM
processor in its cartridge, and [intact-state](https://crates.io/crates/intact-state).

It is still at 0.1, so the API may change.

## Getting started

```sh
cargo add intact-snes
```

It needs Rust 1.89 or later.

Then load a game, and run it a frame at a time, here with sound at 48000 Hz:

```rust
use intact_snes::{Buttons, Snes};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut snes = Snes::new(std::fs::read("game.sfc")?, None, 48_000)?; // no dump of a chip
    if let Ok(save) = std::fs::read("game.srm") {
        snes.load_battery_save(&save)?;
    }

    let mut audio = Vec::new();
    for _ in 0..600 { // about 10 seconds
        snes.set_buttons(0, Buttons { start: true, ..Buttons::default() });
        snes.run_frame();
        show(snes.frame(), snes.size()); // the size can change from frame to frame
        snes.drain_audio(&mut audio);
        play(&audio);
        audio.clear();
    }

    if let Some(save) = snes.battery_save() {
        std::fs::write("game.srm", save)?;
    }
    Ok(())
}

// These two are yours to write, with whatever window and sound library you use.
fn show(_rgba: &[u8], (_width, _height): (usize, usize)) {}
fn play(_stereo: &[f32]) {} // left and right in turn, 48000 of each a second
```

A TV shows the dots a little wider than high, by `Region::pixel_aspect`. `cargo doc --open` describes
the rest of the API.

Build with optimization: a debug build is many times slower. To keep your own program a debug build
and optimize only its dependencies, put this in its `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 3
debug-assertions = false
overflow-checks = false
```

## What it runs

- **ROMs:** .sfc and .smc files, with or without a copier's header, wired as LoROM, HiROM or ExHiROM. Not
  interleaved ones, as some copiers made.
- **Consoles:** the Japanese and American one (NTSC) and the European one (PAL), by the game's header.
- **Pictures:** all eight background modes, with 512 dots a line and interlacing where games use them.
  Mode 7's plane, such as the ground in racing games, can also be drawn finer than the console does.
- **Also:** two controllers, save states, battery saves, and Pro Action Replay and Game Genie codes
  (`cheat::Code`).

### Chips in the cartridge

| Chip | |
|---|---|
| Super FX (GSU-1, GSU-2), SA-1, S-DD1, SPC7110, OBC1 | run without anything else |
| S-RTC, the SPC7110's RTC-4513 (clocks) | run without anything else |
| CX4 | runs without anything else, or with a dump of its table |
| DSP-1, DSP-1B, DSP-2, DSP-3 | run without a dump, by code of this crate's own that does the same work, or with one. A DSP-1's last digits and the time a sum takes can differ |
| DSP-4 (Top Gear 3000), ST010 and ST011 (Exhaust Heat II, Hayazashi Nidan Morita Shogi) | need a dump of the chip's program |
| ST018 (Hayazashi Nidan Morita Shogi 2) | needs a dump of the chip's program |

`chip_dump` tells which dump a game takes and whether it needs it, and `ChipDump` how such a file is laid
out. No dump is included.

The core never asks the system for the time: for a game with a clock (`Snes::has_clock`), tell it with
`Snes::set_wall_clock` before each frame.

### What it doesn't have

MSU-1, the mouse, the Super Scope and other special controllers, adapters for more than two
controllers, the Satellaview, the Super Game Boy, the Sufami Turbo, and the reset button (`Snes::fresh`
powers on anew).

### What hasn't been tried

- No chip has been run with a dump of the real one. The DSP-4, ST010, ST011 and ST018, which need one, have
  been run only with small programs made for tests, and so none of their games has been played.
- The chips' speeds are partly guesses. Those of the SA-1 are checked against measurements of real ones;
  for the others few measurements exist, so a game may slow down where the console wouldn't, or the other
  way round.
- What the DSP-1's, DSP-2's and DSP-3's programs do comes from descriptions of their commands and from
  what games expect of them. Each has been tried with one or two games.

If a game doesn't work, please open an issue with its name.

## The sound module's boot program

The console's sound module starts with a program of 64 bytes, which receives the game's own. This
crate has one written from the protocol it speaks, not Nintendo's. `Snes::with_boot_rom` takes a dump
of that one, for programs that look at its bytes.

## Accuracy

| Test suite | Result |
|---|---|
| SingleStepTests' 65816 and spc700 | All pass, every cycle of theirs, but for two things in the 65816's: where a (dp,X) pointer wraps in emulation mode, and what WDM's second cycle does. There the core follows gilyon's cputest and byuu's test_hdmatiming, which were checked on a console |
| paulb-nl's frame timing test | All 147 as measured on a console |
| blargg's spc_dsp6 | All 111 pass |
| blargg's spc_smp | 18 of 19 pass; the last one checks for Nintendo's boot program |
| Tests by blargg, byuu, Sour and Motive of the CPU, DMA, timers, interrupts and sprites, from the higan project's collection, which holds more than are run here | All pass, but for the first word of byuu's HDMA log, which depends on the console's version, and one of blargg's, whose checksum also takes in a byte that its own printing leaves behind |
| absindx's SA1RamProtectionTest | All pass |
| Vitor Vilela's SnesSpeedTest, for the SA-1 | Within 1% of what its author measured on a console |

The ROMs are not included. To run the tests yourself, which downloads about 2.8 GB, nearly all of it the 65816's cases:

```sh
tools/fetch-test-data.sh
cargo test --release -- --include-ignored
```

## Sources

Written from hardware documentation and test ROMs, never from another emulator's source: above all
Martin Korth's [fullsnes](https://problemkaputt.de/fullsnes.htm), whose chapters on the picture and
sound chips build on Anomie's documents, the [SNESdev Wiki](https://snes.nesdev.org/wiki/),
[SnesLab](https://sneslab.net/), and WDC's datasheet of the W65C816S. The source files name the documents
each part follows.

- The 512 values by which the sound chip interpolates are those in the chip, as fullsnes lists them.
- The point within a sample at which the sound chip does each thing was measured with blargg's spc_dsp6.
- How the S-DD1 packs its data was worked out by Andreas Naive, and the SPC7110's by neviksti and others.
- The DSP-1's commands follow the two wikis, and values that the
  [OpenSNES](https://github.com/k0b3n4irb/opensnes) SDK's documentation gives for a real one.

Thanks to them, to blargg, byuu, paulb-nl, Sour, absindx, Vitor Vilela and Motive, whose tests this core is
checked with, to Jonas Quinn and KungFuFurby for tests or collections of them, to the authors of
SingleStepTests, to gilyon and krom (Peter Lemon), whose tests settled how a few things go, and to everyone
who measured these machines and wrote it down.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

This project is not affiliated with Nintendo. Super Nintendo Entertainment System, SNES and Super
Famicom are trademarks of Nintendo.
