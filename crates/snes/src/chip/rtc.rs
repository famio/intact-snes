//! Epson's RTC-4513, the clock behind the SPC7110. It keeps what ties it to the real time, so the
//! clock runs on while the console is off. After fullsnes's chapter on it.

use super::calendar::{Moment, days_since_1970};

fn bcd(v: u32) -> (u8, u8) {
    ((v % 10) as u8, (v / 10 % 10) as u8)
}

fn from_bcd(lo: u8, hi: u8) -> u32 {
    (hi as u32 & 0xF) * 10 + (lo as u32 & 0xF)
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum RtcMode {
    /// Not selected.
    #[default]
    Idle,
    Command,
    Index,
    Read,
    Write,
    /// Selected, but given a command it doesn't know.
    Refused,
}

crate::state::snapshot_enum!(RtcMode { Idle, Command, Index, Read, Write, Refused });

// Control register D.
const HOLD: u8 = 1;
const CALENDAR: u8 = 2;
const ADJUST: u8 = 8;
// Control register F.
const RESET: u8 = 1;
const STOP: u8 = 2;
const HOURS_24: u8 = 4;
const TEST: u8 = 8;

/// The bits registers D, E and F keep: not ADJUST, which is done at once, nor the interrupt's
/// flag, nor TEST.
const CONTROL_BITS: [u8; 3] = [HOLD | CALENDAR, 15, 15 & !TEST];

/// The bits of the date's six digits that count; the rest of each but WRAP's are plain RAM.
const DATE_BITS: [u8; 6] = [15, 3, 15, 1, 15, 15];

/// 2000-01-01, where the chip's two-digit years start.
const YEAR_0: i64 = 946_684_800;
/// Days till the years come round again: every fourth is a leap year.
const CENTURY: i64 = 36_525;

/// What the RTC-4513's battery keeps. Its registers are counters, and hold any digits written to
/// them, a date that doesn't exist too (as the game's half-written ones), till a carry gets there.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RtcKept {
    /// Registers 0-C as they were at the real time `since`, but for the WRAP bits.
    digits: [u8; 13],
    since: i64,
    /// Registers D, E and F.
    control: [u8; 3],
}

crate::state::snapshot!(RtcKept { digits: [u8; 13], since: i64, control: [u8; 3] });

impl Default for RtcKept {
    /// A clock that shows the real time, as if it had been set when the cartridge was made.
    fn default() -> Self {
        // A Saturday.
        let digits = [0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 6];
        Self { digits, since: YEAR_0, control: [CALENDAR, 0, HOURS_24] }
    }
}

/// The real times taken are within this many seconds of 1970: over 30,000 years.
pub const FAR: i64 = 1 << 40;

impl RtcKept {
    /// Bytes of it in a save file.
    pub const LEN: usize = 24;

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut b = [0; Self::LEN];
        b[..8].copy_from_slice(&self.since.to_le_bytes());
        b[8..21].copy_from_slice(&self.digits);
        b[21..].copy_from_slice(&self.control);
        b
    }

    pub fn from_bytes(b: &[u8; Self::LEN]) -> Self {
        let since = i64::from_le_bytes(std::array::from_fn(|i| b[i]));
        let mut control = std::array::from_fn(|i| b[21 + i] & CONTROL_BITS[i]);
        // A chip without power isn't selected, which ends this.
        control[2] &= !RESET;
        Self {
            digits: std::array::from_fn(|i| b[8 + i] & 0xF),
            // Kept within reach of the calendar, whatever the file says.
            since: since.clamp(-FAR, FAR),
            control,
        }
    }

    /// Whether a loaded state's clock can go on.
    pub fn sane(&self) -> bool {
        // A console told of a time at the end of what it takes runs on past it.
        (-2 * FAR..=2 * FAR).contains(&self.since)
    }

    fn has_calendar(&self) -> bool {
        self.control[0] & CALENDAR != 0
    }

    /// Whether HOLD, STOP or RESET keep the clock where it is.
    fn halted(&self) -> bool {
        self.control[0] & HOLD != 0 || self.control[2] & (STOP | RESET) != 0
    }

    /// Registers 0-C now, but for the WRAP bits.
    fn show(&self, now: i64) -> [u8; 13] {
        if self.halted() { self.digits } else { self.later(now - self.since) }
    }

    /// The registers `seconds` later. Those no carry gets to stay as they are.
    fn later(&self, seconds: i64) -> [u8; 13] {
        let mut d = self.digits;
        if seconds == 0 {
            return d;
        }
        let second = from_bcd(d[0], d[1] & 7) as i64 + seconds;
        let (lo, hi) = bcd(second.rem_euclid(60) as u32);
        (d[0], d[1]) = (lo, d[1] & 8 | hi);
        let minutes = second.div_euclid(60);
        if minutes == 0 {
            return d;
        }
        let minute = from_bcd(d[2], d[3] & 7) as i64 + minutes;
        (d[2], d[3]) = bcd(minute.rem_euclid(60) as u32);
        let hours = minute.div_euclid(60);
        if hours == 0 {
            return d;
        }
        let half = self.control[2] & HOURS_24 == 0;
        let mut hour = from_bcd(d[4], d[5] & 3) as i64;
        if half {
            hour = hour % 12 + (d[5] & 4) as i64 * 3;
        }
        hour += hours;
        let h = hour.rem_euclid(24) as u32;
        (d[4], d[5]) = bcd(if half { (h + 11) % 12 + 1 } else { h });
        d[5] |= (half && h >= 12) as u8 * 4;
        let days = hour.div_euclid(24);
        if days == 0 {
            return d;
        }
        d[12] = (d[12] as i64 + days).rem_euclid(7) as u8;
        if self.has_calendar() {
            let year = 2000 + from_bcd(d[10], d[11]) as i64;
            let month = from_bcd(d[8], d[9] & 1).clamp(1, 12);
            let day = days_since_1970(year, month, from_bcd(d[6], d[7] & 3)) - YEAR_0 / 86_400;
            let c = Moment::from_unix((day + days).rem_euclid(CENTURY) * 86_400 + YEAR_0);
            let ((d0, d1), (m0, m1), (y0, y1)) = (bcd(c.day), bcd(c.month), bcd((c.year - 2000) as u32));
            for (i, v) in [d0, d1, m0, m1, y0, y1].into_iter().enumerate() {
                d[6 + i] = d[6 + i] & !DATE_BITS[i] | v;
            }
        }
        d
    }

    /// Brings the registers to `now`, for a write to change them.
    fn settle(&mut self, now: i64) {
        self.digits = self.show(now);
        if !self.halted() {
            self.since = now;
        }
    }

    /// The bits of one of registers 0-C that hold what is written: all but WRAP.
    fn mask(&self, i: usize) -> u8 {
        if matches!(i, 3 | 5 | 0xC) || matches!(i, 7 | 9) && self.has_calendar() { 7 } else { 15 }
    }

    /// A write to one of registers 0-C. One that changes nothing leaves nothing to save.
    fn set(&mut self, i: usize, v: u8, now: i64) {
        let v = v & self.mask(i);
        if self.show(now)[i] != v {
            self.settle(now);
            self.digits[i] = v;
        }
    }

    /// Seconds back to 0; `round` adds a minute when they were 30 or more.
    fn clear_seconds(&mut self, round: bool) {
        let second = from_bcd(self.digits[0], self.digits[1] & 7) as i64;
        self.digits = self.later(if round && second >= 30 { 60 - second } else { -second });
    }

    /// A write to control register D, E or F.
    fn set_control(&mut self, which: usize, v: u8, now: i64) {
        let kept = v & CONTROL_BITS[which];
        let adjust = which == 0 && v & ADJUST != 0;
        let reset = which == 2 && v & RESET != 0;
        if self.control[which] == kept && !adjust && !reset {
            return;
        }
        self.settle(now);
        if adjust || reset {
            self.clear_seconds(adjust);
        }
        let (halted, held) = (self.halted(), self.control[0] & HOLD != 0);
        self.control[which] = kept;
        self.start_or_stop(halted, held, now);
    }

    /// After a change to the control registers, with whether the clock was halted before, and held.
    fn start_or_stop(&mut self, halted: bool, held: bool, now: i64) {
        let holds = self.control[0] & HOLD != 0;
        if halted && !self.halted() {
            // The end of a hold makes up for a second that passed in it, but one only.
            if held && now > self.since {
                self.digits = self.later(1);
            }
            self.since = now;
        } else if holds && !held {
            self.since = now;
        }
    }
}

/// Epson's RTC-4513, reached a nibble at a time through the SPC7110. Its interrupt goes nowhere
/// on this board, so its flag always reads 0.
#[derive(Default)]
pub struct Rtc4513 {
    pub kept: RtcKept,
    mode: RtcMode,
    writing: bool,
    index: u8,
    /// When the chip was selected: WRAP shows the clock has moved since.
    selected: i64,
}

crate::state::snapshot!(Rtc4513 { kept: RtcKept, mode: RtcMode, writing: bool, index: u8, selected: i64 });

impl Rtc4513 {
    /// The chip after the console was off: its battery keeps it going, deselected.
    pub fn restarted(&self, now: i64) -> Self {
        let mut chip = Self { kept: self.kept.clone(), mode: RtcMode::Command, ..Self::default() };
        chip.select(false, now);
        chip
    }

    pub fn select(&mut self, on: bool, now: i64) {
        if on == (self.mode != RtcMode::Idle) {
            return;
        }
        if on {
            self.mode = RtcMode::Command;
            self.selected = now;
        } else {
            self.mode = RtcMode::Idle;
            // RESET ends with the chip's selection.
            let halted = self.kept.halted();
            self.kept.control[2] &= !RESET;
            self.kept.start_or_stop(halted, self.kept.control[0] & HOLD != 0, now);
        }
    }

    pub fn read(&mut self, now: i64) -> u8 {
        if self.mode != RtcMode::Read {
            return 0;
        }
        let i = (self.index & 0xF) as usize;
        self.index = self.index.wrapping_add(1) & 0xF;
        if i > 0xC {
            return self.kept.control[i - 0xD];
        }
        let mask = self.kept.mask(i);
        let wrap = !self.kept.halted() && now != self.selected;
        self.kept.show(now)[i] & mask | (wrap as u8 * 8) & !mask
    }

    pub fn write(&mut self, v: u8, now: i64) {
        match self.mode {
            RtcMode::Command => {
                self.writing = v == 0x03;
                self.mode = if v == 0x03 || v == 0x0C { RtcMode::Index } else { RtcMode::Refused };
            }
            RtcMode::Index => {
                self.index = v & 0xF;
                self.mode = if self.writing { RtcMode::Write } else { RtcMode::Read };
            }
            RtcMode::Write => {
                let i = (self.index & 0xF) as usize;
                self.index = self.index.wrapping_add(1) & 0xF;
                match i {
                    0..=0xC => self.kept.set(i, v & 0xF, now),
                    _ => self.kept.set_control(i - 0xD, v & 0xF, now),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The RTC-4513.

    /// A write (or a read, of `n`) from register `from` on, in a selection of its own.
    fn set(rtc: &mut Rtc4513, from: u8, values: &[u8], now: i64) {
        rtc.select(true, now);
        rtc.write(3, now);
        rtc.write(from, now);
        values.iter().for_each(|&v| rtc.write(v, now));
        rtc.select(false, now);
    }

    fn get(rtc: &mut Rtc4513, from: u8, n: usize, now: i64) -> Vec<u8> {
        rtc.select(true, now);
        rtc.write(0xC, now);
        rtc.write(from, now);
        let v = (0..n).map(|_| rtc.read(now)).collect();
        rtc.select(false, now);
        v
    }

    /// Registers 0-C of "yy-mm-dd w hh:mm:ss".
    fn regs(text: &str) -> Vec<u8> {
        let d: Vec<u8> = text.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        [12, 11, 10, 9, 8, 7, 5, 4, 3, 2, 1, 0, 6].map(|i| d[i]).to_vec()
    }

    fn clock(text: &str) -> Rtc4513 {
        let mut rtc = Rtc4513::default();
        set(&mut rtc, 0, &regs(text), NOW);
        rtc
    }

    #[track_caller]
    fn shows(rtc: &mut Rtc4513, later: i64, text: &str) {
        assert_eq!(get(rtc, 0, 13, NOW + later), regs(text), "{text}");
    }

    const NOW: i64 = 1_798_000_000; // 2026-12-23 04:26:40, a Wednesday
    const DAY: i64 = 86_400;

    #[test]
    fn a_new_rtc4513_shows_the_real_time() {
        let mut rtc = Rtc4513::default();
        shows(&mut rtc, 0, "26-12-23 3 04:26:40");
        assert_eq!(get(&mut rtc, 0xD, 3, NOW), [2, 0, 4]);
        for t in [951_782_400, 1_709_208_000, 4_102_444_799] {
            let c = Moment::from_unix(t);
            let ((d0, d1), (m0, m1), (y0, y1)) = (bcd(c.day), bcd(c.month), bcd((c.year - 2000) as u32));
            assert_eq!(get(&mut rtc, 6, 7, t), [d0, d1, m0, m1, y0, y1, c.weekday as u8], "{t}");
        }
    }

    #[test]
    fn rtc4513_counts_on() {
        let mut rtc = clock("95-12-22 5 12:00:00");
        shows(&mut rtc, 0, "95-12-22 5 12:00:00");
        shows(&mut rtc, 59, "95-12-22 5 12:00:59");
        shows(&mut rtc, 3661, "95-12-22 5 13:01:01");
        shows(&mut rtc, DAY / 2, "95-12-23 6 00:00:00");
        shows(&mut rtc, 10 * DAY - 1, "96-01-01 1 11:59:59");
        shows(&mut rtc, 69 * DAY, "96-02-29 4 12:00:00");
        // The century's end, and a year in it that is no leap year.
        let mut rtc = clock("99-12-31 5 23:59:59");
        shows(&mut rtc, 1, "00-01-01 6 00:00:00");
        let mut rtc = clock("97-02-28 5 23:59:59");
        shows(&mut rtc, 1, "97-03-01 6 00:00:00");
    }

    #[test]
    fn rtc4513_goes_back_with_the_real_time() {
        let mut rtc = clock("00-01-01 6 00:00:00");
        shows(&mut rtc, -1, "99-12-31 5 23:59:59");
        shows(&mut rtc, -32 * DAY, "99-11-30 2 00:00:00");
        shows(&mut rtc, 0, "00-01-01 6 00:00:00");
    }

    #[test]
    fn rtc4513_takes_a_date_digit_by_digit() {
        // As the game does, whatever the clock showed: a digit alone may make no real date.
        for start in ["95-12-31 0 23:59:00", "96-02-29 4 19:00:00", "00-01-01 6 00:00:00", "26-11-30 1 04:00:00"] {
            let mut rtc = clock(start);
            let want = regs("95-12-22 5 12:45:00");
            for i in [6, 7, 8, 9, 0xA, 0xB, 0xC, 0, 1, 2, 3, 4, 5] {
                set(&mut rtc, i, &want[i as usize..][..1], NOW);
            }
            shows(&mut rtc, 0, "95-12-22 5 12:45:00");
        }
        // A date that isn't stays till midnight; the day of the week is what it was set to.
        let mut rtc = clock("95-02-31 1 23:59:58");
        shows(&mut rtc, 1, "95-02-31 1 23:59:59");
        shows(&mut rtc, 2, "95-03-04 2 00:00:00");
        // Seconds past 59 carry with the next one, once.
        let mut rtc = clock("95-12-22 5 12:10:70");
        shows(&mut rtc, 0, "95-12-22 5 12:10:70");
        set(&mut rtc, 0xA, &[6], NOW);
        shows(&mut rtc, 1, "96-12-22 5 12:11:11");
    }

    #[test]
    fn rtc4513_in_twelve_hours() {
        let mut rtc = clock("95-12-22 5 00:59:59");
        set(&mut rtc, 0xF, &[0], NOW);
        // 12 AM, 11 AM, 12 PM, 11 PM: PM is bit 2 of register 5.
        set(&mut rtc, 4, &[2, 1], NOW);
        assert_eq!(get(&mut rtc, 4, 2, NOW + 1), [1, 0]);
        assert_eq!(get(&mut rtc, 4, 2, NOW + 10 * 3600 + 1), [1, 1]);
        assert_eq!(get(&mut rtc, 4, 2, NOW + 11 * 3600 + 1), [2, 5]);
        assert_eq!(get(&mut rtc, 4, 3, NOW + 22 * 3600 + 1), [1, 5, 2]);
        assert_eq!(get(&mut rtc, 4, 3, NOW + 23 * 3600 + 1), [2, 1, 3]);
    }

    #[test]
    fn rtc4513_holds_stops_and_resets() {
        // A hold makes up for a second when it ends, however many went by.
        for (away, second) in [(0, 0), (1, 1), (100, 1)] {
            let mut rtc = clock("95-12-22 5 12:00:30");
            set(&mut rtc, 0xD, &[HOLD | CALENDAR], NOW);
            assert_eq!(get(&mut rtc, 0, 2, NOW + away), [0, 3]);
            set(&mut rtc, 0xD, &[CALENDAR], NOW + away);
            assert_eq!(get(&mut rtc, 0, 2, NOW + away), [second, 3]);
        }
        let mut rtc = clock("95-12-22 5 12:00:30");
        set(&mut rtc, 0xF, &[HOURS_24 | STOP], NOW);
        shows(&mut rtc, 100, "95-12-22 5 12:00:30");
        set(&mut rtc, 0xF, &[HOURS_24], NOW + 100);
        shows(&mut rtc, 105, "95-12-22 5 12:00:35");
        // A hold that starts while the clock is stopped counts from there.
        let mut rtc = clock("95-12-22 5 12:00:30");
        set(&mut rtc, 0xF, &[HOURS_24 | STOP], NOW);
        set(&mut rtc, 0xD, &[HOLD | CALENDAR], NOW + 5);
        set(&mut rtc, 0xF, &[HOURS_24], NOW + 5);
        set(&mut rtc, 0xD, &[CALENDAR], NOW + 5);
        shows(&mut rtc, 5, "95-12-22 5 12:00:30");
        // RESET keeps the seconds at 0 till the chip is let go, and TEST is gone then too.
        let mut rtc = clock("95-12-22 5 12:00:30");
        rtc.select(true, NOW);
        [3, 0xF, HOURS_24 | RESET | TEST].iter().for_each(|&v| rtc.write(v, NOW));
        rtc.select(false, NOW + 10);
        assert_eq!(get(&mut rtc, 0xF, 1, NOW + 10), [HOURS_24]);
        shows(&mut rtc, 15, "95-12-22 5 12:00:05");
    }

    #[test]
    fn rtc4513_rounds_to_the_minute() {
        for (from, to) in [("29", "12:59:00"), ("30", "13:00:00")] {
            let mut rtc = clock(&format!("95-12-22 5 12:59:{from}"));
            set(&mut rtc, 0xD, &[ADJUST | CALENDAR], NOW);
            assert_eq!(get(&mut rtc, 0xD, 1, NOW), [CALENDAR]);
            shows(&mut rtc, 0, &format!("95-12-22 5 {to}"));
        }
    }

    #[test]
    fn rtc4513_without_a_calendar_has_ram() {
        let mut rtc = clock("95-12-22 5 23:59:59");
        set(&mut rtc, 0xD, &[0], NOW);
        set(&mut rtc, 6, &[0xF, 0xE, 0xD, 0xC, 0xB, 0xA], NOW);
        assert_eq!(get(&mut rtc, 4, 9, NOW + 1), [0, 0, 0xF, 0xE, 0xD, 0xC, 0xB, 0xA, 6]);
        // Back on, what they hold is the date, and WRAP's bits are WRAP's.
        set(&mut rtc, 6, &[1, 0xA, 2, 9, 6, 9], NOW + 1);
        set(&mut rtc, 0xD, &[CALENDAR], NOW + 1);
        assert_eq!(get(&mut rtc, 6, 7, NOW + 1), [1, 2, 2, 1, 6, 9, 6]);
        // With one, only the bits no date needs are.
        let mut rtc = clock("95-09-30 6 23:59:59");
        set(&mut rtc, 7, &[7], NOW);
        set(&mut rtc, 9, &[6], NOW);
        assert_eq!(get(&mut rtc, 6, 4, NOW + 1), [1, 4, 0, 7]);
    }

    #[test]
    fn rtc4513_tells_of_a_second_gone_by() {
        let mut rtc = clock("95-12-22 5 12:00:00");
        rtc.select(true, NOW);
        rtc.write(0xC, NOW);
        rtc.write(0, NOW);
        let read: Vec<u8> = (0..16).map(|_| rtc.read(NOW + 1)).collect();
        assert_eq!(read, [1, 0, 0, 8, 2, 9, 2, 10, 2, 9, 5, 9, 13, 2, 0, 4]);
        assert_eq!(rtc.read(NOW + 1), 1, "register 0 comes after F");
        rtc.index = 200;
        assert_eq!(rtc.read(NOW + 1), 2, "register 8, for a damaged state's index");
        rtc.select(false, NOW + 1);
        assert_eq!(get(&mut rtc, 3, 1, NOW + 1), [0]);
        // The bit can't be written.
        set(&mut rtc, 3, &[0xD], NOW);
        assert_eq!(get(&mut rtc, 3, 1, NOW), [5]);
    }

    #[test]
    fn rtc4513_keeps_the_lost_bit_and_ignores_what_it_does_not_know() {
        let mut rtc = clock("95-12-22 5 12:00:00");
        set(&mut rtc, 1, &[8], NOW);
        assert_eq!(get(&mut rtc, 0, 2, NOW + 61), [1, 8]);
        set(&mut rtc, 1, &[0], NOW + 61);
        assert_eq!(get(&mut rtc, 1, 1, NOW + 61), [0]);
        // Deselected, or after another command, it neither takes nor gives.
        rtc.write(3, NOW);
        assert_eq!(rtc.read(NOW), 0);
        rtc.select(true, NOW);
        [5, 0, 9, 9].iter().for_each(|&v| rtc.write(v, NOW));
        assert_eq!(rtc.read(NOW), 0);
        rtc.select(false, NOW);
        assert_eq!(get(&mut rtc, 0, 2, NOW), [0, 0]);
    }

    #[test]
    fn rtc4513_battery() {
        let mut rtc = clock("95-12-22 5 12:00:00");
        set(&mut rtc, 0xE, &[9], NOW);
        let bytes = rtc.kept.to_bytes();
        let mut back = Rtc4513 { kept: RtcKept::from_bytes(&bytes), ..Rtc4513::default() };
        assert_eq!(back.kept, rtc.kept);
        shows(&mut back, DAY, "95-12-23 6 12:00:00");
        assert_eq!(get(&mut back, 0xD, 3, NOW), [2, 9, 4]);
        // Reading leaves nothing to save.
        assert_eq!(back.kept, rtc.kept);
        // Nor does writing what is there already.
        let now = [regs("95-12-22 5 12:00:07"), vec![CALENDAR, 9, HOURS_24]].concat();
        set(&mut rtc, 0, &now, NOW + 7);
        assert_eq!(rtc.kept.to_bytes(), bytes);
        // The power goes in the middle of a RESET: the chip is let go of.
        rtc.select(true, NOW);
        [3, 0xF, HOURS_24 | RESET].iter().for_each(|&v| rtc.write(v, NOW));
        shows(&mut rtc.restarted(NOW + 5), 10, "95-12-22 5 12:00:05");
        let mut back = Rtc4513 { kept: RtcKept::from_bytes(&rtc.kept.to_bytes()), ..Rtc4513::default() };
        shows(&mut back, 10, "95-12-22 5 12:00:10");
        rtc.select(false, NOW);
        // Held, it stays so while the console is off.
        set(&mut rtc, 0xD, &[HOLD | CALENDAR], NOW);
        let kept = RtcKept::from_bytes(&rtc.kept.to_bytes());
        let mut rtc = Rtc4513 { kept, ..Rtc4513::default() }.restarted(NOW + DAY);
        shows(&mut rtc, DAY, "95-12-22 5 12:00:00");
        // Whatever a save says, it runs.
        let mut rtc = Rtc4513 { kept: RtcKept::from_bytes(&[0xFF; RtcKept::LEN]), ..Rtc4513::default() };
        assert_eq!(get(&mut rtc, 0xD, 3, i64::from(i32::MAX)), [HOLD | CALENDAR, 15, HOURS_24 | STOP]);
        let mut bytes = [0xFF; RtcKept::LEN];
        bytes[21..].fill(CALENDAR);
        bytes[7] = 0x80;
        let mut rtc = Rtc4513 { kept: RtcKept::from_bytes(&bytes), ..Rtc4513::default() };
        get(&mut rtc, 0, 16, NOW);
    }

    #[test]
    fn rtc4513_at_the_ends_of_the_times_taken() {
        for (since, now) in [(-FAR, FAR), (FAR, -FAR), (-2 * FAR, 2 * FAR), (2 * FAR, -2 * FAR)] {
            let mut rtc = Rtc4513::default();
            rtc.kept.since = since;
            assert!(rtc.kept.sane());
            get(&mut rtc, 0, 16, now);
            set(&mut rtc, 0xD, &[ADJUST | CALENDAR], now);
            get(&mut rtc, 0, 16, since);
        }
        for since in [i64::MIN, i64::MAX] {
            assert!(!RtcKept { since, ..RtcKept::default() }.sane());
        }
    }
}
