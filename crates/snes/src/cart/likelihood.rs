//! Which of three places in a ROM holds the cartridge's header.
//!
//! Nothing in a ROM file says how the cartridge is wired, but the console always sees the header at $00:FFC0. So where
//! in the file something looks like a header tells the wiring. What a header holds is from fullsnes's "SNES Cartridge
//! ROM Header".

/// The ways a cartridge maps its ROM, each with a place of its own for the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 32 KiB a bank: the header is at $7FC0.
    LoRom,
    /// 64 KiB a bank: $FFC0.
    HiRom,
    /// 64 KiB a bank and over 4 MiB: $40FFC0.
    ExHiRom,
}

const HEADER_SIZE: usize = 0x40;
const TITLE_SIZE: usize = 0x15;

/// Points for the strongest signs. All the weaker ones together don't outweigh two of these.
const CHECKSUM_PAIR: i32 = 10;
const MAP_MODE: i32 = 8;
const RESET_VECTOR: i32 = 8;

/// How much the 64 bytes at `at` look like the header of a cartridge of this layout: the more the likelier. `None` if
/// they aren't all in the ROM.
pub fn likelihood(rom: &[u8], at: usize, layout: Layout) -> Option<i32> {
    let header: &[u8; HEADER_SIZE] = rom.get(at..)?.first_chunk()?;
    let title = &header[..TITLE_SIZE];
    let word = |place: usize| u16::from_le_bytes([header[place], header[place + 1]]);

    Some(
        title_points(title)
            + map_mode_points(header[0x15], layout)
            + field_points(header, rom.len())
            + checksum_points(word(0x1C), word(0x1E))
            + vector_points(word)
            + reset_points(rom, at, layout, word(0x3C)),
    )
}

/// -4 to 4: the more of it is text, the better. Blank bytes speak neither for nor against it.
fn title_points(title: &[u8]) -> i32 {
    let mut text = 0;
    let mut junk = 0;
    for &byte in title {
        match byte {
            // ASCII, or katakana in JIS X 0201.
            0x20..=0x7E | 0xA1..=0xDF => text += 1,
            0x00 | 0xFF => {}
            _ => junk += 1,
        }
    }
    // Junk weighs more, as over half of all byte values pass for text.
    ((text - junk * 3) / 5).clamp(-4, 4)
}

fn map_mode_points(mode: u8, layout: Layout) -> i32 {
    // Bit 4 is only the ROM's speed.
    let wired = match mode & !0x10 {
        // Plain LoROM, the S-DD1 and the SA-1.
        0x20 | 0x22 | 0x23 => Layout::LoRom,
        // Plain HiROM and the SPC7110.
        0x21 | 0x2A => Layout::HiRom,
        0x25 => Layout::ExHiRom,
        _ => return -MAP_MODE / 4,
    };
    if wired == layout { MAP_MODE } else { -MAP_MODE / 2 }
}

/// -4 to 5: the small fields, any of which may be wrong in a real header.
fn field_points(header: &[u8; HEADER_SIZE], rom_size: usize) -> i32 {
    let point = |good: bool| if good { 1 } else { -1 };
    let [chipset, rom, ram, region] = [header[0x16], header[0x17], header[0x18], header[0x19]];
    let known_chipset = matches!(chipset & 0xF, 0..=6 | 9 | 0xA) && matches!(chipset >> 4, 0..=5 | 0xE | 0xF);
    // The size is that of the ROM, rounded up to a power of 2.
    let right_size = (7..=13).contains(&rom) && rom_size.div_ceil(1024).next_power_of_two() == 1 << rom;
    point(known_chipset) + point((7..=13).contains(&rom)) + point(ram <= 8) + point(region <= 0x14) + right_size as i32
}

fn checksum_points(complement: u16, checksum: u16) -> i32 {
    match complement ^ checksum {
        // A pair that was never filled in, or two words of other data.
        0xFFFF if complement == 0 || checksum == 0 => CHECKSUM_PAIR / 2,
        0xFFFF => CHECKSUM_PAIR,
        _ => 0,
    }
}

/// -5 to 0: the interrupt vectors but for reset. Those that point where neither ROM nor RAM can be count against it.
fn vector_points(word: impl Fn(usize) -> u16) -> i32 {
    // COP, BRK, ABORT, NMI and IRQ of native mode; COP, ABORT, NMI and IRQ of emulation mode.
    let vectors = [0x24, 0x26, 0x28, 0x2A, 0x2E, 0x34, 0x38, 0x3A, 0x3E];
    // $0000-$1FFF is RAM; an unused vector is $0000 or $FFFF.
    let wild = vectors
        .into_iter()
        .filter(|&place| (0x2000..0x8000).contains(&word(place)))
        .count();
    -(wild as i32).min(5)
}

/// The console starts at the reset vector, so without code there it can't be a header.
fn reset_points(rom: &[u8], at: usize, layout: Layout, vector: u16) -> i32 {
    if vector >= 0x8000 && has_code(rom, at, layout, vector) {
        RESET_VECTOR
    } else {
        -RESET_VECTOR * 2
    }
}

/// Whether there may be code at an address in the header's own bank: not when it is a run of $00 or $FF.
fn has_code(rom: &[u8], at: usize, layout: Layout, address: u16) -> bool {
    let bank_size = if layout == Layout::LoRom { 0x8000 } else { 0x1_0000 };
    let bank = at - at % bank_size;
    let offset = usize::from(address) % bank_size;
    let Some(rest) = rom
        .get(bank..)
        .and_then(|rom| rom[..rom.len().min(bank_size)].get(offset..))
    else {
        return false;
    };
    let start = &rest[..rest.len().min(8)];
    // The least that leads anywhere is a jump, of 3 bytes.
    start.len() >= 3 && !start.iter().all(|&byte| byte == 0x00) && !start.iter().all(|&byte| byte == 0xFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LO: usize = 0x7FC0;
    const HI: usize = 0xFFC0;
    const EX: usize = 0x40_FFC0;
    const CODE: [u8; 8] = [0x78, 0x18, 0xFB, 0xC2, 0x30, 0xA2, 0xFF, 0x1F];

    /// As the core does it: the highest, and the first at a tie.
    fn choose(rom: &[u8]) -> Layout {
        let mut places = vec![(LO, Layout::LoRom), (HI, Layout::HiRom)];
        if rom.len() > 0x40_0000 {
            places.push((EX, Layout::ExHiRom));
        }
        let mut best = (i32::MIN, Layout::LoRom);
        for (at, layout) in places {
            if let Some(score) = likelihood(rom, at, layout)
                && score > best.0
            {
                best = (score, layout);
            }
        }
        best.1
    }

    fn put(rom: &mut [u8], at: usize, bytes: &[u8]) {
        rom[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// A whole header, with code at its reset vector, $8100.
    fn put_header(rom: &mut [u8], at: usize, mode: u8) {
        let size = rom.len().div_ceil(1024).next_power_of_two().ilog2() as u8;
        put(rom, at, b"SOME GAME OR OTHER   ");
        put(
            rom,
            at + 0x15,
            &[mode, 0x02, size, 3, 1, 0x33, 0, 0x34, 0x12, 0xCB, 0xED],
        );
        put(rom, at + 0x20, &[0; 0x20]);
        for vector in [0x24, 0x26, 0x2A, 0x2E, 0x3A, 0x3E] {
            put(rom, at + vector, &[0x00, 0x90]);
        }
        put_reset(rom, at);
    }

    fn put_reset(rom: &mut [u8], at: usize) {
        put(rom, at + 0x3C, &[0x00, 0x81]);
        let bank = if at == LO { 0 } else { at - 0xFFC0 + 0x8000 };
        put(rom, bank + 0x100, &CODE);
    }

    fn noise(size: usize, seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9E37_79B1) | 1;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 11) as u8
        };
        (0..size).map(|_| next()).collect()
    }

    /// Every place filled with blank, with noise, and with text.
    fn backgrounds(size: usize) -> impl Iterator<Item = Vec<u8>> {
        let text = b"You found a sword! Take it? "
            .iter()
            .copied()
            .cycle()
            .take(size)
            .collect();
        [vec![0; size], vec![0xFF; size], text]
            .into_iter()
            .chain((0..60).map(move |seed| noise(size, seed)))
    }

    #[test]
    fn only_headers_inside_the_rom_count() {
        assert_eq!(likelihood(&[], LO, Layout::LoRom), None);
        assert_eq!(likelihood(&[0; 0x7FFF], LO, Layout::LoRom), None);
        assert!(likelihood(&[0; 0x8000], LO, Layout::LoRom).is_some());
        assert_eq!(likelihood(&[0; 0x8000], HI, Layout::HiRom), None);
        assert_eq!(likelihood(&[0; 0x8000], usize::MAX, Layout::HiRom), None);
        assert!(likelihood(&[0; 0x40], 0, Layout::HiRom).is_some());
    }

    #[test]
    fn whole_headers_win_over_anything_else() {
        let cases = [
            (LO, Layout::LoRom, &[0x20, 0x30, 0x22, 0x32, 0x23, 0x33][..]),
            (HI, Layout::HiRom, &[0x21, 0x31, 0x2A, 0x3A]),
        ];
        for (at, layout, modes) in cases {
            for mut rom in backgrounds(0x2_0000) {
                for &mode in modes {
                    put_header(&mut rom, at, mode);
                    assert_eq!(choose(&rom), layout, "mode {mode:02X}");
                }
            }
        }
    }

    #[test]
    fn over_four_mebibytes() {
        for mut rom in backgrounds(0x41_0000).take(8) {
            put_header(&mut rom, EX, 0x35);
            assert_eq!(choose(&rom), Layout::ExHiRom);
            // The header may be in the first bank too.
            put_header(&mut rom, HI, 0x35);
            assert_eq!(choose(&rom), Layout::ExHiRom);
        }
        let mut rom = vec![0; 0x60_0000];
        put_header(&mut rom, LO, 0x32);
        assert_eq!(choose(&rom), Layout::LoRom);
    }

    #[test]
    fn japanese_titles_are_text() {
        let mut rom = vec![0; 0x1_0000];
        put_header(&mut rom, LO, 0x20);
        let ascii = likelihood(&rom, LO, Layout::LoRom);
        put(
            &mut rom,
            LO,
            b"\xC0\xDE\xB2\xB6\xB2\xBC\xDE\xAD\xB3 \xD3\xC9\xB6\xDE\xC0\xD8     ",
        );
        assert_eq!(likelihood(&rom, LO, Layout::LoRom), ascii);
        put(&mut rom, LO, &[0x03; 21]);
        assert!(likelihood(&rom, LO, Layout::LoRom) < ascii);
    }

    #[test]
    fn homebrew_with_little_but_a_map_mode() {
        for (at, layout, mode) in [(LO, Layout::LoRom, 0x20), (HI, Layout::HiRom, 0x21)] {
            for blank in [0x00, 0xFF] {
                let mut rom = vec![blank; 0x2_0000];
                put(&mut rom, at + 0x15, &[mode]);
                put_reset(&mut rom, at);
                assert_eq!(choose(&rom), layout);
            }
        }
        // Even without one, the reset vector shows the way.
        let mut rom = vec![0; 0x2_0000];
        put_reset(&mut rom, HI);
        assert_eq!(choose(&rom), Layout::HiRom);
    }

    #[test]
    fn wrong_checksums_and_sizes_dont_matter_much() {
        for (at, layout, mode) in [(LO, Layout::LoRom, 0x20), (HI, Layout::HiRom, 0x31)] {
            for mut rom in backgrounds(0x2_0000) {
                put_header(&mut rom, at, mode);
                put(&mut rom, at + 0x17, &[0x55]);
                put(&mut rom, at + 0x1C, &[1, 2, 3, 4]);
                assert_eq!(choose(&rom), layout);
            }
        }
    }

    #[test]
    fn a_title_that_runs_over_the_map_mode() {
        for (at, layout) in [(LO, Layout::LoRom), (HI, Layout::HiRom)] {
            for mut rom in backgrounds(0x2_0000) {
                put_header(&mut rom, at, b'S');
                assert_eq!(choose(&rom), layout);
            }
        }
    }

    #[test]
    fn equal_headers_go_by_the_map_mode() {
        for (mode, layout) in [(0x20, Layout::LoRom), (0x21, Layout::HiRom)] {
            let mut half = vec![0; 0x8000];
            put_header(&mut half, LO, mode);
            assert_eq!(choose(&half.repeat(4)), layout);
        }
        // A small ROM has the first place only, whatever its header says.
        let mut rom = vec![0; 0x8000];
        put_header(&mut rom, LO, 0x21);
        assert_eq!(choose(&rom), Layout::LoRom);
    }

    #[test]
    fn a_reset_vector_must_lead_to_code() {
        let mut rom = vec![0x5A; 0x1_0000];
        put_header(&mut rom, HI, 0x21);
        let good = likelihood(&rom, HI, Layout::HiRom).unwrap();
        for vector in [0x0000_u16, 0x1FFF, 0x7FFF, 0xFFFF] {
            put(&mut rom, HI + 0x3C, &vector.to_le_bytes());
            assert!(likelihood(&rom, HI, Layout::HiRom).unwrap() < good - 20, "{vector:04X}");
        }
        put_reset(&mut rom, HI);
        for blank in [0x00, 0xFF] {
            put(&mut rom, 0x8100, &[blank; 8]);
            assert!(likelihood(&rom, HI, Layout::HiRom).unwrap() < good - 20);
        }
        put(&mut rom, 0x8100, &CODE);
        assert_eq!(likelihood(&rom, HI, Layout::HiRom), Some(good));
    }

    #[test]
    fn vectors_into_ram_are_fine_and_into_registers_arent() {
        let mut rom = vec![0; 0x1_0000];
        put_header(&mut rom, LO, 0x20);
        let good = likelihood(&rom, LO, Layout::LoRom);
        put(&mut rom, LO + 0x2A, &[0x00, 0x01]);
        assert_eq!(likelihood(&rom, LO, Layout::LoRom), good);
        put(&mut rom, LO + 0x2A, &[0x00, 0x42]);
        assert!(likelihood(&rom, LO, Layout::LoRom) < good);
    }
}
