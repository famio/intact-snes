//! Times the core: `cargo run --release -p intact-snes --example bench -- <rom.sfc> [frames] [warm]`.
//! Prints µs a frame over the timed frames only. Each frame is run, laid out as RGBA and its
//! sound resampled and drained, as a host would. No buttons are pressed, or with MASH set in the
//! environment, the ones that get most games going (`pad`).
use intact_snes::{Buttons, Snes};

/// Start, A, B and Y in turn, and right held in every other stretch of 512 frames.
fn pad(frame: u32) -> Buttons {
    let p = frame % 64;
    let on = frame >= 120;
    Buttons {
        start: on && p < 6,
        a: on && (16..22).contains(&p),
        b: on && (32..52).contains(&p),
        y: on && (40..46).contains(&p),
        right: on && frame / 512 & 1 != 0,
        ..Buttons::default()
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let rom = std::fs::read(args.next().expect("a ROM's path")).expect("the ROM");
    let frames: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(600);
    let warm: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(60);
    let mut snes = Snes::new(rom, None, 48_000).expect("a game");
    let mut audio = Vec::new();
    let mash = std::env::var_os("MASH").is_some();
    let mut frame = 0;
    let mut run = |snes: &mut Snes| {
        if mash {
            snes.set_buttons(0, pad(frame));
        }
        frame += 1;
        snes.run_frame();
        audio.clear();
        snes.drain_audio(&mut audio);
    };
    for _ in 0..warm {
        run(&mut snes);
    }
    let started = std::time::Instant::now();
    for _ in 0..frames {
        run(&mut snes);
    }
    let each = started.elapsed().as_secs_f64() * 1e6 / frames as f64;
    println!("{each:.1} us");
}
