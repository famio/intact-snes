//! Runs a ROM for some frames and writes the last one as a PNG, to look at; with a scale, drawn
//! finer, as `Snes::fine_frame` does. With MASH set in the environment the buttons are pressed that
//! get most games going.
//!
//! cargo run --release -p intact-snes --example shot -- <rom.sfc> <frames> <out.png> [scale]

use intact_snes::{Buttons, Snes};

/// As `bench` has it.
fn pad(frame: u32) -> Buttons {
    let p = frame % 64;
    let on = frame >= 120;
    Buttons {
        start: on && p < 6,
        a: on && (16..22).contains(&p),
        b: on && (32..52).contains(&p),
        y: on && (40..46).contains(&p),
        right: on && (frame / 512) & 1 != 0,
        ..Buttons::default()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, rom, frames, out, rest @ ..] = &args[..] else {
        eprintln!("usage: shot <rom.sfc> <frames> <out.png> [scale]");
        std::process::exit(2);
    };
    let rom = std::fs::read(rom).expect("rom");
    let mut snes = Snes::new(rom, None, 48_000).expect("a game");
    eprintln!("{}: {:?}", snes.title(), snes.region());
    let start = std::time::Instant::now();
    let frames = frames.parse::<u32>().expect("frames");
    let mash = std::env::var_os("MASH").is_some();
    snes.set_fine(!rest.is_empty());
    for frame in 0..frames {
        if mash {
            snes.set_buttons(0, pad(frame));
        }
        snes.run_frame();
    }
    let took = start.elapsed();
    eprintln!("{frames} frames in {took:?} ({:.0} fps)", frames as f64 / took.as_secs_f64());
    let (w, h) = snes.size();
    let mut picture = snes.frame().to_vec();
    let mut scale = 1;
    if let Some(finer) = rest.first() {
        let finer = finer.parse().expect("scale");
        match snes.fine_frame(finer, &mut picture) {
            Some(left) => {
                scale = finer;
                eprintln!("{left} dots left as they are");
            }
            None => eprintln!("no finer picture"),
        }
    }
    std::fs::write(out, png(&picture, w * scale, h * scale)).expect("write");
}

/// An RGBA PNG with its pixels stored, not compressed.
fn png(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks(width * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(0xFFFF).collect();
    for (i, block) in blocks.iter().enumerate() {
        zlib.push((i + 1 == blocks.len()) as u8);
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", &header), (b"IDAT", &zlib), (b"IEND", &Vec::new())] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
