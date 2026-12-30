//! The SPC7110: a decompressor for its data ROM, reads of the data ROM through a pointer, a
//! multiplier/divider, banks of data ROM at $D0-$FF, and on one board an RTC-4513 clock.
//! After fullsnes's "SNES Cart SPC7110" chapters.

use super::rtc::Rtc4513;
use super::spc7110_unpack::Unpacker;

pub struct Spc7110 {
    regs: [u8; 0x50],
    /// The decompression under way, if any: its directory entry and how many bytes it has given.
    dc_mode: u8,
    dc_src: Option<u32>,
    dc_read: u32,
    unpacker: Option<Box<Unpacker>>,
    /// Whether the data ROM's ports give data yet: at power on they read 0.
    active: bool,
    /// $4818 as it was when both bytes of the offset last were written: the mode counts from then.
    data_mode: u8,
    /// Which bytes of the offset were written since both last were.
    offset_written: u8,
    pub rtc: Option<Rtc4513>,
}

crate::state::snapshot!(Spc7110 {
    regs: [u8; 0x50],
    dc_mode: u8,
    dc_src: Option<u32>,
    dc_read: u32,
    active: bool,
    data_mode: u8,
    offset_written: u8,
    rtc: Option<Rtc4513>,
} skip { unpacker });

impl Default for Spc7110 {
    fn default() -> Self {
        Self {
            regs: [0; 0x50],
            dc_mode: 0,
            dc_src: None,
            dc_read: 0,
            unpacker: None,
            active: false,
            data_mode: 0,
            offset_written: 0,
            rtc: None,
        }
    }
}

/// More bytes than any game decompresses in one go. A state's place among them is below it, so one from past there
/// would go on from there.
const LONGEST: u32 = 1 << 24;

impl Spc7110 {
    pub fn new(rtc: bool) -> Self {
        let mut chip = Self { rtc: rtc.then(Rtc4513::default), ..Self::default() };
        chip.regs[0x32] = 1;
        chip.regs[0x33] = 2;
        chip
    }

    /// Whether a loaded state's decompression can be taken up again in a moment.
    pub fn sane(&self) -> bool {
        self.dc_read < LONGEST
            && self.dc_mode < 4
            && self.dc_src.is_none_or(|src| src <= 0xFF_FFFF)
            && self.rtc.as_ref().is_none_or(|rtc| rtc.kept.sane())
    }

    /// The data ROM's 1 MiB bank at $D0, $E0 or $F0.
    pub fn bank(&self, which: usize) -> u8 {
        self.regs[0x31 + which]
    }

    pub fn sram_enabled(&self) -> bool {
        self.regs[0x30] & 0x80 != 0
    }

    fn r24(&self, at: usize) -> u32 {
        self.regs[at] as u32 | (self.regs[at + 1] as u32) << 8 | (self.regs[at + 2] as u32) << 16
    }

    fn r16(&self, at: usize) -> u32 {
        self.regs[at] as u32 | (self.regs[at + 1] as u32) << 8
    }

    fn set24(&mut self, at: usize, v: u32) {
        self.regs[at] = v as u8;
        self.regs[at + 1] = (v >> 8) as u8;
        self.regs[at + 2] = (v >> 16) as u8;
    }

    fn set16(&mut self, at: usize, v: u32) {
        self.regs[at] = v as u8;
        self.regs[at + 1] = (v >> 8) as u8;
    }

    /// A read of $4800-$484F; `data` reads the data ROM by offset.
    pub fn read(&mut self, data: &dyn Fn(u32) -> u8, a: u16, now: i64) -> u8 {
        let r = (a - 0x4800) as usize;
        match r {
            0x00 => self.read_decompressed(data),
            0x0C => {
                let v = self.regs[0x0C];
                self.regs[0x0C] &= 0x7F;
                v
            }
            0x10 | 0x1A if !self.active => 0,
            0x10 => self.direct_read(data),
            0x1A => self.offset_read(data),
            0x41 => self.rtc.as_mut().map_or(0, |rtc| rtc.read(now)),
            0x2F => 0,
            0x42 => 0x80,
            _ => self.regs.get(r).copied().unwrap_or(0),
        }
    }

    /// A read of $4800, or of bank $50: the next decompressed byte. The bank is taken to give the
    /// bytes in order whatever the address, as the port does; the game reads it from 0 on.
    pub fn read_decompressed(&mut self, data: &dyn Fn(u32) -> u8) -> u8 {
        let count = self.r16(0x09).wrapping_sub(1);
        self.set16(0x09, count);
        self.decompressed(data)
    }

    /// A write to $4800-$484F; `true` when the ROM's mapping changed.
    pub fn write(&mut self, data: &dyn Fn(u32) -> u8, a: u16, v: u8, now: i64) -> bool {
        let r = (a - 0x4800) as usize;
        if r >= self.regs.len() {
            return false;
        }
        self.regs[r] = v;
        match r {
            0x06 => self.start_decompression(data),
            0x13 if v != 0 => self.active = true,
            0x14 | 0x15 => {
                self.offset_written |= 1 << (r - 0x14);
                if self.offset_written == 3 {
                    self.offset_written = 0;
                    self.active = true;
                    self.data_mode = self.regs[0x18];
                    self.add_offset();
                }
            }
            0x25 => {
                let a = self.r16(0x20);
                let b = self.r16(0x24);
                let p = if self.regs[0x2E] & 1 != 0 {
                    (a as u16 as i16 as i32 * b as u16 as i16 as i32) as u32
                } else {
                    a * b
                };
                self.set16(0x28, p);
                self.set16(0x2A, p >> 16);
            }
            0x27 => {
                let dividend = self.r16(0x20) | self.r16(0x22) << 16;
                let divisor = self.r16(0x26);
                let (q, r) = if divisor == 0 {
                    (0, dividend & 0xFFFF)
                } else if self.regs[0x2E] & 1 != 0 {
                    let (n, d) = (dividend as i32, divisor as u16 as i16 as i32);
                    (n.wrapping_div(d) as u32, n.wrapping_rem(d) as u32)
                } else {
                    (dividend / divisor, dividend % divisor)
                };
                self.set16(0x28, q);
                self.set16(0x2A, q >> 16);
                self.set16(0x2C, r);
            }
            0x2E => {
                for i in 0x20..0x2E {
                    self.regs[i] = 0;
                }
                self.regs[0x2E] = v;
            }
            0x31..=0x33 => return true,
            0x40 => {
                if let Some(rtc) = &mut self.rtc {
                    rtc.select(v & 1 != 0, now);
                }
            }
            0x41 => {
                if let Some(rtc) = &mut self.rtc {
                    rtc.write(v & 0xF, now);
                }
            }
            _ => {}
        }
        false
    }

    // Decompression.

    fn start_decompression(&mut self, data: &dyn Fn(u32) -> u8) {
        let entry = self.r24(0x01).wrapping_add(self.regs[0x04] as u32 * 4);
        self.dc_mode = data(entry) & 3;
        let src = (data(entry + 1) as u32) << 16 | (data(entry + 2) as u32) << 8 | data(entry + 3) as u32;
        self.dc_src = Some(src);
        // The first bytes up to the target offset are skipped, once the console reads.
        self.dc_read = self.r16(0x05);
        self.unpacker = None;
        self.regs[0x0C] = 0x80;
    }

    fn decompressed(&mut self, data: &dyn Fn(u32) -> u8) -> u8 {
        if self.unpacker.is_none()
            && let Some(src) = self.dc_src
        {
            // It begins, or is rebuilt after a state load, by decoding up to where it is.
            let mut d = Unpacker::new(data, self.dc_mode, src);
            for _ in 0..self.dc_read {
                d.next(data);
            }
            self.unpacker = Some(Box::new(d));
        }
        let Some(d) = &mut self.unpacker else { return 0 };
        self.dc_read = (self.dc_read + 1).min(LONGEST - 1);
        d.next(data)
    }

    // Direct data ROM reads.

    fn step(&self) -> u32 {
        let s = self.r16(0x16);
        if self.data_mode & 0x04 != 0 { s as u16 as i16 as i32 as u32 } else { s }
    }

    fn offset(&self) -> u32 {
        let o = self.r16(0x14);
        if self.data_mode & 0x08 != 0 { o as u16 as i16 as i32 as u32 } else { o }
    }

    /// Once both bytes of the offset are written: adds it to the base, if the mode says so.
    fn add_offset(&mut self) {
        let offset = match (self.data_mode >> 5) & 3 {
            1 if self.data_mode & 0x08 != 0 => self.regs[0x14] as i8 as u32,
            1 => self.regs[0x14] as u32,
            2 => self.offset(),
            _ => return,
        };
        self.set24(0x11, self.r24(0x11).wrapping_add(offset) & 0xFF_FFFF);
    }

    fn direct_read(&mut self, data: &dyn Fn(u32) -> u8) -> u8 {
        let mode = self.data_mode;
        let base = self.r24(0x11);
        let addr = if mode & 0x02 != 0 { base.wrapping_add(self.offset()) } else { base };
        let v = data(addr & 0xFF_FFFF);
        let step = if mode & 0x01 != 0 { self.step() } else { 1 };
        if mode & 0x10 != 0 {
            let o = self.r16(0x14).wrapping_add(step);
            self.set16(0x14, o);
        } else {
            self.set24(0x11, base.wrapping_add(step) & 0xFF_FFFF);
        }
        v
    }

    fn offset_read(&mut self, data: &dyn Fn(u32) -> u8) -> u8 {
        let base = self.r24(0x11);
        let v = data(base.wrapping_add(self.offset()) & 0xFF_FFFF);
        if (self.data_mode >> 5) & 3 == 3 {
            self.set24(0x11, base.wrapping_add(self.offset()) & 0xFF_FFFF);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intact_state::{Layout, Reader, Snapshot};

    /// A data ROM of 8 MiB where each byte tells its address.
    fn hash(o: u32) -> u8 {
        (o ^ o >> 8 ^ o >> 16).wrapping_mul(0x9D) as u8
    }

    fn put(chip: &mut Spc7110, regs: &[(u16, u8)]) {
        for &(a, v) in regs {
            chip.write(&hash, a, v, 0);
        }
    }

    fn get(chip: &mut Spc7110, a: u16) -> u8 {
        chip.read(&hash, a, 0)
    }

    fn get24(chip: &mut Spc7110, a: u16) -> u32 {
        (0..3).fold(0, |v, i| v | (get(chip, a + i) as u32) << (8 * i))
    }

    /// The order Epson's own check program in the game sets the data port up in.
    fn data_port(mode: u8, base: u32, offset: u16, step: u16) -> Spc7110 {
        let mut chip = Spc7110::new(false);
        let (b, o, s) = (base.to_le_bytes(), offset.to_le_bytes(), step.to_le_bytes());
        put(&mut chip, &[(0x4818, mode), (0x4811, b[0]), (0x4812, b[1]), (0x4813, b[2])]);
        put(&mut chip, &[(0x4816, s[0]), (0x4817, s[1]), (0x4814, o[0]), (0x4815, o[1])]);
        chip
    }

    #[test]
    fn registers_at_power_on() {
        let mut chip = Spc7110::new(false);
        for a in (0x4801..0x4835).filter(|a| !matches!(a, 0x4832 | 0x4833)) {
            assert_eq!(get(&mut chip, a), 0, "{a:04X}");
        }
        assert_eq!((get(&mut chip, 0x4832), get(&mut chip, 0x4833)), (1, 2));
        assert_eq!((chip.bank(0), chip.bank(1), chip.bank(2)), (0, 1, 2));
        // Nothing decompressed yet either, and no clock.
        assert_eq!((get(&mut chip, 0x4800), get(&mut chip, 0x4841), get(&mut chip, 0x4842)), (0, 0, 0x80));
    }

    #[test]
    fn data_ports_start_with_a_bank_or_a_whole_offset() {
        let dead = |chip: &mut Spc7110| get(chip, 0x4810) == 0 && get(chip, 0x481A) == 0 && get24(chip, 0x4811) == 5;
        let mut chip = Spc7110::new(false);
        put(&mut chip, &[(0x4811, 5), (0x4812, 0), (0x4813, 0), (0x4814, 0)]);
        assert!(dead(&mut chip));
        put(&mut chip, &[(0x4815, 0)]);
        assert_eq!(get(&mut chip, 0x4810), hash(5));
        // A bank other than 0 does it, if only for a moment.
        let mut chip = Spc7110::new(false);
        put(&mut chip, &[(0x4811, 5), (0x4813, 1), (0x4813, 0)]);
        assert_eq!(get(&mut chip, 0x4810), hash(5));
    }

    #[test]
    fn data_port_modes() {
        // Mode, offset, step; then the address read, the base and the offset after a read of $4810.
        for (mode, offset, step, at, base, after) in [
            (0x00, 0x2000, 8, 0x9_0000, 0x9_0001, 0x2000),
            (0x01, 0x2000, 8, 0x9_0000, 0x9_0008, 0x2000),
            (0x01, 0x2000, 0xFFFF, 0x9_0000, 0x9_FFFF, 0x2000),
            (0x05, 0x2000, 0xFFFF, 0x9_0000, 0x8_FFFF, 0x2000),
            (0x02, 0x2000, 8, 0x9_2000, 0x9_0001, 0x2000),
            (0x02, 0xFFFF, 8, 0x9_FFFF, 0x9_0001, 0xFFFF),
            (0x0A, 0xFFFF, 8, 0x8_FFFF, 0x9_0001, 0xFFFF),
            (0x10, 0x2000, 8, 0x9_0000, 0x9_0000, 0x2001),
            (0x11, 0x2000, 8, 0x9_0000, 0x9_0000, 0x2008),
            (0x13, 0xFFFF, 8, 0x9_FFFF, 0x9_0000, 0x0007),
            (0x15, 0x2000, 0xFFFF, 0x9_0000, 0x9_0000, 0x1FFF),
            // The offset goes on the base as it is written: its low byte, or all of it.
            (0x20, 0x20FF, 8, 0x9_00FF, 0x9_0100, 0x20FF),
            (0x28, 0x20FF, 8, 0x8_FFFF, 0x9_0000, 0x20FF),
            (0x40, 0xFFFF, 8, 0x9_FFFF, 0xA_0000, 0xFFFF),
            (0x48, 0xFFFF, 8, 0x8_FFFF, 0x9_0000, 0xFFFF),
            (0x60, 0x2000, 8, 0x9_0000, 0x9_0001, 0x2000),
        ] {
            let mut chip = data_port(mode, 0x9_0000, offset, step);
            assert_eq!(get(&mut chip, 0x4810), hash(at), "{mode:02X}");
            let left = (get24(&mut chip, 0x4811), get24(&mut chip, 0x4814) & 0xFFFF);
            assert_eq!(left, (base, after), "{mode:02X}");
        }
    }

    #[test]
    fn port_481a_reads_at_the_offset() {
        // Mode, offset; the address read and the base after: only special action 3 moves it.
        for (mode, offset, at, base) in [
            (0x00, 0x2000, 0x9_2000, 0x9_0000),
            (0x00, 0xFFFF, 0x9_FFFF, 0x9_0000),
            (0x08, 0xFFFF, 0x8_FFFF, 0x9_0000),
            (0x13, 0x2000, 0x9_2000, 0x9_0000),
            (0x60, 0x2000, 0x9_2000, 0x9_2000),
            (0x68, 0xFFFF, 0x8_FFFF, 0x8_FFFF),
        ] {
            let mut chip = data_port(mode, 0x9_0000, offset, 8);
            assert_eq!(get(&mut chip, 0x481A), hash(at), "{mode:02X}");
            assert_eq!(get24(&mut chip, 0x4811), base, "{mode:02X}");
        }
    }

    #[test]
    fn the_data_mode_waits_for_the_offset() {
        let mut chip = data_port(0x00, 0x9_0000, 0, 8);
        put(&mut chip, &[(0x4818, 0x41)]);
        assert_eq!(get(&mut chip, 0x4818), 0x41);
        get(&mut chip, 0x4810);
        assert_eq!(get24(&mut chip, 0x4811), 0x9_0001);
        // Either byte first; one byte twice isn't both, and the offset is added but once.
        put(&mut chip, &[(0x4815, 0x10), (0x4815, 0x20)]);
        get(&mut chip, 0x4810);
        assert_eq!(get24(&mut chip, 0x4811), 0x9_0002);
        put(&mut chip, &[(0x4814, 0x01)]);
        assert_eq!(get24(&mut chip, 0x4811), 0x9_2003);
        get(&mut chip, 0x4810);
        assert_eq!(get24(&mut chip, 0x4811), 0x9_200B);
        // The base stays within 24 bits.
        let mut chip = data_port(0x00, 0xFF_FFFF, 0, 0);
        assert_eq!(get(&mut chip, 0x4810), hash(0xFF_FFFF));
        assert_eq!(get24(&mut chip, 0x4811), 0);
    }

    fn math(chip: &mut Spc7110, regs: &[(u16, u8)]) -> (u32, u32) {
        put(chip, regs);
        let long = get24(chip, 0x4828) | (get(chip, 0x482B) as u32) << 24;
        (long, get24(chip, 0x482C) & 0xFFFF)
    }

    #[test]
    fn multiplies() {
        let mut chip = Spc7110::new(false);
        for (sign, a, b) in [(0, 0x1234u16, 0x5678u16), (0, 0xFFFF, 0xFFFF), (1, 0xFFFF, 0x7FFF), (1, 0x8000, 0x8000)] {
            let want = if sign == 1 { (a as i16 as i32 * b as i16 as i32) as u32 } else { a as u32 * b as u32 };
            let ([a0, a1], [b0, b1]) = (a.to_le_bytes(), b.to_le_bytes());
            let before = math(&mut chip, &[(0x482E, sign), (0x4820, a0), (0x4821, a1), (0x4824, b0)]);
            assert_eq!(before, (0, 0), "not before $4825");
            assert_eq!(math(&mut chip, &[(0x4825, b1)]), (want, 0));
            assert_eq!(get(&mut chip, 0x482F), 0);
        }
    }

    #[test]
    fn divides() {
        let mut chip = Spc7110::new(false);
        for (sign, n, d, q, r) in [
            (0, 0x1234_5678u32, 0x9ABCu16, 0x1234_5678 / 0x9ABC, 0x1234_5678 % 0x9ABC),
            (0, 0xFFFF_FFFF, 1, 0xFFFF_FFFF, 0),
            (0, 0x1234_5678, 0, 0, 0x5678),
            (1, -100i32 as u32, 7, -14i32 as u32, 0xFFFE),
            (1, 100, -7i16 as u16, -14i32 as u32, 2),
            (1, -100i32 as u32, 0, 0, 0xFF9C),
            // What it gives here isn't known; it mustn't stop us.
            (1, 0x8000_0000, 0xFFFF, 0x8000_0000, 0),
        ] {
            let (n, d) = (n.to_le_bytes(), d.to_le_bytes());
            put(&mut chip, &[(0x482E, sign), (0x4820, n[0]), (0x4821, n[1]), (0x4822, n[2]), (0x4823, n[3])]);
            assert_eq!(math(&mut chip, &[(0x4826, d[0]), (0x4827, d[1])]), (q, r));
        }
        put(&mut chip, &[(0x482F, 0x80), (0x482E, 0)]);
        assert!((0x4820..=0x482F).all(|a| get(&mut chip, a) == 0));
    }

    /// Entry 3 of a directory at $12000 names a stream of no meaning in mode 2 at $034567.
    fn packed(o: u32) -> u8 {
        match o {
            0x1_200C..0x1_2010 => [2, 0x03, 0x45, 0x67][o as usize - 0x1_200C],
            _ => hash(o.wrapping_mul(0x2545_F491) >> 7),
        }
    }

    /// What is packed there.
    fn plain() -> Vec<u8> {
        let mut unpacker = Unpacker::new(&packed, 2, 0x3_4567);
        let plain: Vec<u8> = (0..64).map(|_| unpacker.next(&packed)).collect();
        assert!(plain.iter().any(|&byte| byte != plain[0]));
        plain
    }

    fn decompress(chip: &mut Spc7110, skip: u16) {
        let [lo, hi] = skip.to_le_bytes();
        for (a, v) in [(1, 0), (2, 0x20), (3, 1), (4, 3), (7, 0), (9, 0x41), (0xA, 0), (0xB, 0), (5, lo), (6, hi)] {
            chip.write(&packed, 0x4800 + a, v, 0);
        }
    }

    #[test]
    fn decompresses_a_directory_entry() {
        let mut chip = Spc7110::new(false);
        decompress(&mut chip, 0);
        assert_eq!((get(&mut chip, 0x480C), get(&mut chip, 0x480C)), (0x80, 0), "ready till it is read");
        let out: Vec<u8> = (0..63).map(|_| chip.read(&packed, 0x4800, 0)).collect();
        assert_eq!(out, plain()[..63]);
        assert_eq!((get(&mut chip, 0x4809), get(&mut chip, 0x480A)), (2, 0));
        assert_eq!(chip.read_decompressed(&packed), plain()[63], "bank $50 goes on from $4800");
        assert_eq!(get(&mut chip, 0x4809), 1);
        // The length doesn't stop it.
        chip.read_decompressed(&packed);
        chip.read_decompressed(&packed);
        assert_eq!((get(&mut chip, 0x4809), get(&mut chip, 0x480A)), (0xFF, 0xFF));
        // A target offset skips bytes, uncounted.
        decompress(&mut chip, 10);
        assert_eq!(get(&mut chip, 0x4809), 0x41);
        assert_eq!(chip.read(&packed, 0x4800, 0), plain()[10]);
    }

    #[test]
    fn skips_nothing_until_it_is_read() {
        let read = std::cell::Cell::new(0);
        let mut chip = Spc7110::new(false);
        for _ in 0..1000 {
            chip.write(&|_| (read.set(read.get() + 1), 1).1, 0x4806, 0xFF, 0);
        }
        assert_eq!(read.get(), 4000, "only the directory's entry each time");
    }

    #[test]
    fn a_state_goes_on_in_the_middle_of_a_stream() {
        let mut chip = Spc7110::new(true);
        decompress(&mut chip, 3);
        for _ in 0..20 {
            chip.read(&packed, 0x4800, 0);
        }
        let (mut state, mut layout) = (Vec::new(), String::new());
        chip.save_to(&mut state);
        Spc7110::layout(&mut layout);
        let mut other = Spc7110::new(true);
        other.load_from(&mut Reader::new(&state), &Layout::parse(&layout).unwrap()).unwrap();
        assert_eq!(other.read(&packed, 0x4800, 0), plain()[23]);
        assert_eq!(other.read(&packed, 0x4800, 0), plain()[24]);
        assert!(other.sane());
        other.dc_read = u32::MAX;
        assert!(!other.sane(), "decoding up to there would take minutes");
    }

    #[test]
    fn a_state_goes_on_in_a_stream_from_the_start_of_the_rom() {
        // Entry 0 of a directory at 0 names itself.
        let data = |o: u32| if o < 4 { 0 } else { hash(o) };
        let mut chip = Spc7110::new(false);
        chip.write(&data, 0x4806, 0, 0);
        (0..40).for_each(|_| _ = chip.read(&data, 0x4800, 0));
        chip.unpacker = None; // as a state leaves it
        let after: Vec<u8> = (0..20).map(|_| chip.read(&data, 0x4800, 0)).collect();
        chip.write(&data, 0x4806, 0, 0);
        let whole: Vec<u8> = (0..60).map(|_| chip.read(&data, 0x4800, 0)).collect();
        assert_eq!(after, whole[40..]);
        assert!(after.iter().any(|&v| v != 0));
    }

    #[test]
    fn mapping_registers() {
        let mut chip = Spc7110::new(false);
        assert!(!chip.sram_enabled());
        put(&mut chip, &[(0x4830, 0x80)]);
        assert!(chip.sram_enabled());
        for (i, v) in [(0u16, 3u8), (1, 0), (2, 1)] {
            assert!(chip.write(&hash, 0x4831 + i, v, 0), "the map changes");
            assert_eq!((chip.bank(i as usize), get(&mut chip, 0x4831 + i)), (v, v));
        }
        assert!(!chip.write(&hash, 0x4830, 0, 0));
    }
}
