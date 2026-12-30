//! Cheat codes for the Pro Action Replay and the Game Genie, as fullsnes's "SNES Cart Cheat
//! Devices - Code Formats" describes them. A code for work RAM is written there at the start of
//! each V-blank, as a Pro Action Replay's NMI hook does; any other address reads as the code's
//! byte, as both devices patch the cartridge's bus.
//!
//! ```
//! use intact_snes::cheat::{Code, Format};
//!
//! assert_eq!(Code::parse("DD62-6D04").unwrap().format, Format::GameGenie);
//! let lives = Code::parse("7E0DBE:09").unwrap();
//! assert_eq!((lives.address, lives.value), (0x7E_0DBE, 0x09));
//! ```

/// How a code is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    /// `AAAAAADD`, or with a colon or space before the data.
    ProActionReplay,
    /// `DDAA-AAAA` in the Game Genie's own digits.
    GameGenie,
}

/// A code, as [`Snes::set_cheats`](crate::Snes::set_cheats) takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    /// How it was written.
    pub format: Format,
    /// Where the CPU finds the byte, in 24 bits: work RAM in banks $7E and $7F, else what the
    /// cartridge has there.
    pub address: u32,
    /// What it finds there.
    pub value: u8,
}

impl Code {
    /// Reads one code, whatever the letters' case; `None` for anything else.
    pub fn parse(line: &str) -> Option<Code> {
        let line = line.trim();
        if let Some((data, address)) = line.split_once('-') {
            return genie(data.trim(), address.trim());
        }
        let digits: String = line.chars().filter(|c| *c != ':' && *c != ' ').collect();
        if digits.len() != 8 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let raw = u32::from_str_radix(&digits, 16).ok()?;
        Some(Code {
            format: Format::ProActionReplay,
            address: raw >> 8,
            value: raw as u8,
        })
    }

    /// Whether the code writes work RAM each frame rather than patching what the cartridge reads.
    pub(crate) fn in_wram(&self) -> bool {
        self.address >> 17 == 0x7E >> 1
    }
}

// The Game Genie's sixteen digits, in the order of the hex digits they stand for.
const GENIE: &[u8; 16] = b"DF4709156BC8A23E";

fn genie(data: &str, address: &str) -> Option<Code> {
    if data.len() != 4 || address.len() != 4 {
        return None;
    }
    let mut raw = 0u32;
    for c in data.chars().chain(address.chars()) {
        let digit = GENIE
            .iter()
            .position(|&g| g as char == c.to_ascii_uppercase())?;
        raw = raw << 4 | digit as u32;
    }
    let value = (raw >> 24) as u8;
    let g = raw & 0xFF_FFFF;
    // Genie bits ijklqrst opabcduv wxefghmn make SNES bits abcdefgh ijklmnop qrstuvwx.
    let letters = b"ijklqrstopabcduvwxefghmn";
    let mut address = 0u32;
    for (n, &letter) in b"abcdefghijklmnopqrstuvwx".iter().enumerate() {
        let at = letters.iter().position(|&l| l == letter).unwrap();
        address |= (g >> (23 - at) & 1) << (23 - n);
    }
    Some(Code {
        format: Format::GameGenie,
        address,
        value,
    })
}

/// The codes of `lines` that read, one a line; blank lines and others are passed over.
pub fn codes(lines: &str) -> Vec<Code> {
    lines.lines().filter_map(Code::parse).collect()
}

/// What [`read`] finds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The format of the first line that reads.
    pub format: Option<Format>,
    /// How many lines read.
    pub good: usize,
    /// The lines, counted from 0 among all of them blank ones included, that do not read or read
    /// as another format.
    pub bad: Vec<usize>,
}

/// Reads each line of `text` as a code, and says what is on it.
pub fn read(text: &str) -> Reading {
    let mut reading = Reading::default();
    for (n, line) in text.split('\n').enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match Code::parse(line) {
            Some(code) if reading.format.is_none_or(|f| f == code.format) => {
                reading.format = Some(code.format);
                reading.good += 1;
            }
            _ => reading.bad.push(n),
        }
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pro_action_replay_code_is_address_and_data() {
        let code = Code::parse("7E0DBE09").unwrap();
        assert_eq!((code.address, code.value), (0x7E0DBE, 0x09));
        assert!(code.in_wram());
        assert_eq!(Code::parse("7e0dbe:09"), Some(code));
        let rom = Code::parse("00A1B2EA").unwrap();
        assert!(!rom.in_wram());
        assert_eq!(Code::parse("7E0DBE0"), None);
        assert_eq!(Code::parse("7E0DBEGG"), None);
    }

    #[test]
    fn a_game_genie_code_unshuffles_by_the_table() {
        // All-zero genie digits ("D") are address 0, data 0.
        let zero = Code::parse("DDDD-DDDD").unwrap();
        assert_eq!((zero.address, zero.value), (0, 0));
        // Genie "F" is 1: in the data's low digit it is the data's bit 0.
        assert_eq!(Code::parse("DFDD-DDDD").unwrap().value, 1);
        // Genie "7" is 3: genie address bits 21 and 20 (k, l) are SNES bits 13 and 12.
        assert_eq!(Code::parse("DD7D-DDDD").unwrap().address, 0x3000);
        // Genie bit 0 (n) is SNES bit 10.
        assert_eq!(Code::parse("DDDD-DDDF").unwrap().address, 1 << 10);
        // Genie "C" is 1010: genie bits 7 (w) and 5 (e) are SNES bits 1 and 19.
        assert_eq!(Code::parse("DDDD-DDCD").unwrap().address, 1 << 19 | 1 << 1);
    }

    #[test]
    fn codes_are_those_that_read() {
        let codes = codes("7E000000\n\nnonsense\r\n7E0DBE09\r\n");
        assert_eq!(codes.iter().map(|code| code.value).collect::<Vec<_>>(), [0, 9]);
        assert_eq!(Code::parse("\u{144}DDD-DDDD"), None);
    }

    #[test]
    fn a_reading_marks_lines_of_another_format() {
        let reading = read("7E0DBE09\n\nDDDD-DDDD\nnonsense");
        assert_eq!(reading.format, Some(Format::ProActionReplay));
        assert_eq!(reading.good, 1);
        assert_eq!(reading.bad, [2, 3]);
    }
}
