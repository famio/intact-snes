//! Prints a hash of each frame's picture and sound for some ROMs, to see that a change to
//! speed leaves them as they were.
//!
//! cargo run --release -p intact-snes --example check -- <frames> <rom.sfc>...

use intact_snes::Snes;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let frames: u32 = args[1].parse().expect("frames");
    let mut total = std::time::Duration::ZERO;
    for path in &args[2..] {
        let rom = std::fs::read(path).expect("rom");
        let mut snes = Snes::new(rom, None, 48_000).expect("a game");
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |bytes: &[u8]| {
            for chunk in bytes.chunks(8) {
                let mut word = [0u8; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                hash = (hash ^ u64::from_le_bytes(word)).wrapping_mul(0x100_0000_01b3).rotate_left(29);
            }
        };
        let mut took = std::time::Duration::ZERO;
        for _ in 0..frames {
            let start = std::time::Instant::now();
            snes.run_frame();
            took += start.elapsed();
            eat(snes.frame());
            let sound: Vec<u8> = snes.frame_samples().iter().flat_map(|s| s.to_le_bytes()).collect();
            eat(&sound);
        }
        total += took;
        println!("{hash:016x} {:>6.0} fps {}", frames as f64 / took.as_secs_f64(), path.rsplit('/').next().unwrap());
    }
    eprintln!("total {total:?}");
}
