//! Files and states made up at random: a console runs them or refuses them, and never panics or
//! hangs. `ABUSE_ROUNDS=20000 cargo test abuse` tries more of them, and `ABUSE_SEED` others.

use crate::{Buttons, MOST_FINE, SaveError, Snes, cheat, chip_dump, gpu, save_fits};

/// Marsaglia's xorshift.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.roll().is_multiple_of(n)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll() % from.len()]
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        bytes.fill_with(|| self.roll() as u8);
    }
}

/// Chipset bytes and the sub-types that go with them: every chip there is, and none.
const CHIPS: [(u8, u8); 22] = [
    (0x00, 0), (0x02, 0), (0x03, 0), (0x05, 0), (0x05, 0), (0x05, 0), (0x13, 0), (0x15, 0), (0x1A, 0), (0x25, 0),
    (0x34, 0), (0x35, 0), (0x43, 0), (0x45, 0), (0x55, 0), (0xF5, 0), (0xF9, 0), (0xF6, 1), (0xF5, 2), (0xF3, 0x10),
    (0xE5, 0), (0xF5, 0x77),
];

/// Titles by which a DSP board's or Seta board's program is known.
const TITLES: [&[u8; 21]; 6] = [
    b"PILOTWINGS           ", b"DUNGEON MASTER       ", b"SD               GX  ", b"TOP GEAR 3000        ",
    b"MORITA SHOGI         ", b"ABUSE                ",
];

/// Registers worth writing to, by where a block of them starts and how many there are.
const REGISTERS: [(u16, u16); 14] = [
    (0x2100, 0x34), (0x2140, 4), (0x2180, 4), (0x2200, 0x5C), (0x2800, 2), (0x3000, 0x40), (0x4016, 2), (0x4200, 0x0E),
    (0x420B, 2), (0x4300, 0x80), (0x4800, 0x43), (0x6000, 0x2000), (0x7F40, 0xC0), (0x7FF0, 5),
];

/// Code for the console: mostly writes to registers, so that it gets somewhere, and else anything.
fn program(dice: &mut Dice, out: &mut [u8]) {
    let mut at = 0;
    while at + 16 < out.len() {
        let (from, len) = dice.pick(&REGISTERS);
        let [low, high] = (from + dice.roll() as u16 % len).to_le_bytes();
        let value = dice.pick(&[0, 1, 0x80, 0xFF, dice.0 as u8, dice.0 as u8]);
        let bank = dice.pick(&[0x00, 0x20, 0x30, 0x3F, 0x50, 0x60, 0x68, 0x70, 0x7E, 0x80, 0xC0]);
        let code: &[u8] = match dice.roll() % 24 {
            0..=11 => &[0xA9, value, 0x8D, low, high], // LDA #; STA abs
            12..=14 => &[0xAD, low, high], // LDA abs
            15 => &[0xAF, low, high, bank], // LDA long
            16 => &[0x8F, low, high, bank], // STA long
            17 => &[0x54, bank, value], // MVN
            18 => &[0xC2, value & 0x30], // REP
            19 => &[0xE2, value & 0x30], // SEP
            20 => &[0xCA, 0xD0, 0xFD], // DEX; BNE
            21 => &[0xAD, low, high, 0xD0, 0xFB], // LDA abs; BNE
            22 => &[0xEB, 0x1A, 0xEA],
            _ => &[value, low, high],
        };
        out[at..at + code.len()].copy_from_slice(code);
        at += code.len();
    }
    // JMP $8000, or $C000 in some other bank.
    let [low, high] = dice.pick(&[0x8000u16, 0xC000]).to_le_bytes();
    out[at..at + 3].copy_from_slice(&[0x4C, low, high]);
}

fn cartridge(dice: &mut Dice) -> Vec<u8> {
    let len = dice.pick(&[0x8000, 0x1_0000, 0x2_0000, 0x4_0000, 0x4_0000, 0xC_0000, 0x18_0000]);
    let len = if dice.one_in(60) { 0x48_0000 } else { len };
    let mut rom = vec![0; len];
    // Quicker than a roll for each byte.
    let noise: Vec<u8> = (0..0x1F3).map(|_| dice.roll() as u8).collect();
    for (byte, noise) in rom.iter_mut().zip(noise.iter().cycle()) {
        *byte = *noise;
    }
    let (chipset, subtype) = dice.pick(&CHIPS);
    for place in [0x7FC0, 0xFFC0, 0x40_FFC0] {
        if place >= len {
            break;
        }
        let bank = place & !0x7FFF;
        program(dice, &mut rom[bank..bank + 0x4000]);
        program(dice, &mut rom[bank + 0x4000..bank + 0x7F00]);
        let header = &mut rom[place - 16..place + 0x40];
        header[13] = dice.roll() as u8 % 9;
        header[15] = subtype;
        let header = &mut header[16..];
        header[..21].copy_from_slice(&dice.pick(&TITLES.map(|title| *title)));
        header[0x15] = dice.pick(&[0x20, 0x21, 0x23, 0x25, 0x30, 0x31, 0x35, 0x3A]);
        header[0x16] = chipset;
        header[0x18] = dice.pick(&[0, 1, 3, 5, 7, 8, 9, 0xFF]);
        header[0x19] = dice.pick(&[0, 1, 2, 0xFF]);
        header[0x1A] = dice.pick(&[0x33, 1]);
        for vector in header[0x24..].chunks_exact_mut(2) {
            vector.copy_from_slice(&dice.pick(&[0x8000u16, 0xC000, 0x9000]).to_le_bytes());
        }
    }
    if dice.one_in(8) {
        rom.truncate(dice.roll() % dice.pick(&[1, 0x100, 0x8000, len]));
    } else if dice.one_in(8) {
        rom.splice(0..0, [0; 0x200]);
    }
    rom
}

/// The dump a game asks for, or one of another length.
fn dump(dice: &mut Dice, rom: &[u8]) -> Option<Vec<u8>> {
    let wanted = chip_dump(rom)?;
    if dice.one_in(if wanted.needed { 20 } else { 2 }) {
        return None;
    }
    let len = if dice.one_in(8) { dice.roll() % (wanted.len + 100) } else { wanted.len };
    let mut dump = vec![0; len];
    dice.fill(&mut dump);
    Some(dump)
}

/// Runs on for a frame with something of everything a host can ask for.
fn play(dice: &mut Dice, snes: &mut Snes, sound: &mut Vec<f32>) {
    let buttons = Buttons { a: dice.one_in(2), start: dice.one_in(2), ..Buttons::default() };
    snes.set_buttons(dice.roll() & 1, buttons);
    snes.set_resample_ratio(dice.pick(&[0.1, 0.99, 1.0, 1.01, 9.0, f64::NAN]));
    snes.set_wall_clock(dice.pick(&[0, -1, 1_800_000_000, i64::MIN, i64::MAX, 1 << 40]));
    snes.set_fine(dice.one_in(2));
    snes.set_crop_overscan(dice.one_in(2));
    snes.run_frame();
    let (width, height) = snes.size();
    assert_eq!(snes.frame().len(), width * height * 4);
    let mut finer = Vec::new();
    let scale = 1 + dice.roll() % MOST_FINE;
    if dice.one_in(4) && snes.fine_frame(scale, &mut finer).is_some() {
        assert_eq!(finer.len(), width * height * 4 * scale * scale);
    }
    gpu::scene(snes, scale);
    snes.drain_audio(sound);
    assert!(sound.iter().all(|sample| sample.is_finite()));
    sound.clear();
}

/// Bytes of the sound module's RAM and where its processor is: it wouldn't get far by itself, as
/// the console has to send it a program.
fn stir_sound(dice: &mut Dice, snes: &mut Snes) {
    let apu = &mut snes.system.apu;
    dice.fill(&mut apu.io.ram[..0x2000]);
    for at in (0x200..0x1000).step_by(5) {
        if dice.one_in(3) {
            // MOV $F2,#register; MOV $F3,#value, or a timer's or other register.
            let (reg, value) = (dice.roll() as u8 & 0x7F, dice.roll() as u8);
            let one = [0x8F, reg, 0xF2, 0x8F, value];
            let two = [0xF3, 0x8F, value, 0xF0 | reg & 15, 0x00];
            apu.io.ram[at..at + 5].copy_from_slice(&if at / 5 % 2 == 0 { one } else { two });
        }
    }
    apu.spc.pc = 0x200;
}

/// The places in `state` that aren't in one of the big memories, where damage mostly does nothing.
fn small_parts(snes: &Snes, state: &[u8]) -> Vec<usize> {
    let vram: Vec<u8> = snes.system.ppu.vram.iter().flat_map(|word| word.to_le_bytes()).collect();
    let mut big: Vec<std::ops::Range<usize>> = Vec::new();
    for memory in [&snes.system.wram[..], &snes.system.apu.io.ram[..], &vram, &snes.system.cart.ram] {
        if memory.len() < 0x400 {
            continue;
        }
        if let Some(at) = state.windows(memory.len()).position(|part| part == memory) {
            big.push(at..at + memory.len());
        }
    }
    // Nor in the text that says what the fields are, which is refused for next to anything.
    let text = |byte: &u8| byte.is_ascii_graphic();
    let mut at = 0;
    for run in state.chunk_by(|a, b| text(a) == text(b)) {
        if run.len() > 0x400 && text(&run[0]) {
            big.push(at..at + run.len() - 8);
        }
        at += run.len();
    }
    let mut parts = Vec::new();
    let mut at = 0;
    while at < state.len() {
        match big.iter().find(|range| range.contains(&at)) {
            Some(range) => at = range.end,
            None => {
                parts.push(at);
                at += 1;
            }
        }
    }
    parts
}

fn try_one(dice: &mut Dice) {
    let rom = cartridge(dice);
    let dump = dump(dice, &rom);
    save_fits(&rom, dice.roll() % 0x4000);
    let rate = dice.pick(&[1, 8_000, 44_100, 48_000, 192_000]);
    let Ok(mut snes) = Snes::new(rom.clone(), dump.as_deref(), rate) else {
        return;
    };
    snes.set_cheats(&cheat::codes("7E001022\n7E0011FF\n00800033\nDD62-6D04"));
    let mut sound = Vec::new();
    for frame in 0..6 {
        if frame == 2 && dice.one_in(2) {
            stir_sound(dice, &mut snes);
        }
        play(dice, &mut snes, &mut sound);
    }
    if let Some(mut save) = snes.battery_save() {
        assert!(save_fits(&rom, save.len()));
        dice.fill(&mut save);
        let mut other = snes.fresh();
        other.load_battery_save(&save).unwrap();
        play(dice, &mut other, &mut sound);
        save.resize(save.len() + 100, 0);
        assert_eq!(other.load_battery_save(&save), Err(SaveError::WrongSize(save.len())));
    }

    let mut whole = Vec::new();
    snes.save_snapshot(&mut whole);
    let mut other = snes.fresh();
    other.load_snapshot(&whole).unwrap();
    let parts = small_parts(&snes, &whole);
    for _ in 0..12 {
        let mut state = whole.clone();
        for _ in 0..dice.pick(&[1, 1, 2, 8]) {
            let at = parts[dice.roll() % parts.len()];
            let len = dice.pick(&[1, 1, 2, 4, 8]).min(state.len() - at);
            let value = dice.pick(&[0, 1, 0x7F, 0x80, 0xFF, dice.0 as u8]);
            state[at..at + len].fill(value);
        }
        if dice.one_in(10) {
            state.truncate(dice.roll() % state.len());
        }
        if other.load_snapshot(&state).is_ok() {
            play(dice, &mut other, &mut sound);
            other.use_dump();
            play(dice, &mut other, &mut sound);
            let mut again = Vec::new();
            other.save_snapshot(&mut again);
            other.load_snapshot(&again).unwrap();
        }
    }
}

#[test]
fn abuse() {
    let set = |name| std::env::var(name).ok().and_then(|value| value.parse().ok());
    let rounds = set("ABUSE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 40 } else { 400 });
    let seed: u64 = set("ABUSE_SEED").unwrap_or(1);
    for round in 0..rounds {
        // Named by what makes it again with one round.
        let seed = seed + round;
        println!("ABUSE_SEED={seed} ABUSE_ROUNDS=1");
        let start = std::time::Instant::now();
        try_one(&mut Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
        println!("{:?}", start.elapsed());
    }
}
