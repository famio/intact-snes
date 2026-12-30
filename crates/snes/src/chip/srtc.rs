//! Sharp's S-RTC, the clock of Daikaijuu Monogatari II.
//!
//! It talks in 4-bit values. How is known from what that game expects, and from fullsnes's note on the protocol. The
//! two differ in one thing: fullsnes has a single $F between two times read in a row, where the game's own driver
//! takes one after a time and another before the next, as here. That a pause makes the chip start the time over is a
//! guess: the driver, when it finds itself amid a time, waits and expects the start.

use super::calendar::Moment;
use intact_state::{snapshot, snapshot_enum};

/// Comes before and after the digits of a time that is read.
const FRAME: u8 = 0xF;
/// The next value written is a command.
const COMMAND: u8 = 0xE;
/// Ends a command, and makes the chip ready to be read.
const END: u8 = 0xD;
/// The command that sets the time.
const SET_TIME: u8 = 0x0;

/// The digits of a time that is set. One that is read has the weekday too.
const SET_DIGITS: usize = 12;
const READ_DIGITS: usize = SET_DIGITS + 1;

/// What the chip is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Doing {
    /// Giving the time, or ready to.
    #[default]
    Reading,
    /// The next value is a command.
    AwaitingCommand,
    /// Taking the digits of a new time.
    Setting,
    /// After a command it doesn't know.
    Nothing,
}
snapshot_enum!(Doing {
    Reading,
    AwaitingCommand,
    Setting,
    Nothing
});

/// The clock. It holds no time of its own, only how far it is from the real one.
#[derive(Clone, Debug, Default)]
pub struct Srtc {
    /// Seconds the game's clock is ahead of the real one.
    pub offset: i64,
    doing: Doing,
    /// How many values of a time have been read, or how many digits of one written.
    place: u8,
    /// The time being read or written, in the chip's order.
    digits: [u8; READ_DIGITS],
    /// When a value was last read, by the caller's counter.
    last_read: u64,
}
snapshot!(Srtc {
    offset: i64,
    doing: Doing,
    place: u8,
    digits: [u8; READ_DIGITS],
    last_read: u64
});

impl Srtc {
    /// Reads the next value. `now` is the real time in Unix seconds, and `clock` a counter that goes up by `hz` a
    /// second.
    pub fn read(&mut self, now: i64, clock: u64, hz: u64) -> u8 {
        if self.doing != Doing::Reading {
            return 0;
        }
        // After a pause of over an eighth of a second it starts again.
        if clock.wrapping_sub(self.last_read) > hz / 8 {
            self.place = 0;
        }
        self.last_read = clock;

        let place = usize::from(self.place);
        if place == 0 {
            self.digits = to_digits(Moment::from_unix(now.saturating_add(self.offset)));
            self.place = 1;
            return FRAME;
        }
        // Past the digits is the closing frame. A damaged state's place ends up there too.
        let Some(&digit) = self.digits.get(place - 1) else {
            self.place = 0;
            return FRAME;
        };
        self.place += 1;
        digit
    }

    /// Writes a value, of which the low 4 bits count. `now` is the real time in Unix seconds.
    pub fn write(&mut self, v: u8, now: i64) {
        match (v & 0xF, self.doing) {
            (COMMAND, _) => self.doing = Doing::AwaitingCommand,
            (END, doing) => {
                if doing == Doing::Setting && usize::from(self.place) == SET_DIGITS {
                    self.offset = from_digits(&self.digits).to_unix().saturating_sub(now);
                }
                self.doing = Doing::Reading;
                self.place = 0;
            }
            (SET_TIME, Doing::AwaitingCommand) => {
                self.doing = Doing::Setting;
                self.place = 0;
            }
            (_, Doing::AwaitingCommand) => self.doing = Doing::Nothing,
            (digit, Doing::Setting) => {
                let place = usize::from(self.place);
                if place < SET_DIGITS {
                    self.digits[place] = digit;
                    self.place += 1;
                }
            }
            (_, Doing::Reading | Doing::Nothing) => {}
        }
    }
}

/// Seconds, minutes, hours and day, each as two decimal digits with the low one first; then the month as one digit, the
/// year's last two digits, the century from 1000 on, and the weekday.
fn to_digits(time: Moment) -> [u8; READ_DIGITS] {
    let low = |number: u32| (number % 10) as u8;
    let high = |number: u32| (number / 10) as u8;
    let year = time.year.rem_euclid(100) as u32;
    let century = (time.year.div_euclid(100) - 10).clamp(0, 15) as u8;
    [
        low(time.second),
        high(time.second),
        low(time.minute),
        high(time.minute),
        low(time.hour),
        high(time.hour),
        low(time.day),
        high(time.day),
        time.month as u8,
        low(year),
        high(year),
        century,
        time.weekday as u8,
    ]
}

fn from_digits(digits: &[u8; READ_DIGITS]) -> Moment {
    let two = |at: usize| u32::from(digits[at]) + u32::from(digits[at + 1]) * 10;
    Moment {
        year: (i64::from(digits[11]) + 10) * 100 + i64::from(two(9)),
        month: u32::from(digits[8]),
        day: two(6),
        hour: two(4),
        minute: two(2),
        second: two(0),
        weekday: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intact_state::{Format, Header};

    const HZ: u64 = 8000;
    /// 2001-09-09 01:46:40, a Sunday.
    const NOW: i64 = 1_000_000_000;
    const NOW_DIGITS: [u8; 13] = [0, 4, 6, 4, 1, 0, 9, 0, 9, 1, 0, 10, 0];

    fn read_many<const N: usize>(chip: &mut Srtc, now: i64) -> [u8; N] {
        std::array::from_fn(|_| chip.read(now, 0, HZ))
    }

    fn write_all(chip: &mut Srtc, values: &[u8]) {
        for &value in values {
            chip.write(value, NOW);
        }
    }

    #[test]
    fn gives_the_time_between_frames_over_and_over() {
        let mut chip = Srtc::default();
        for _ in 0..3 {
            let got: [u8; 15] = read_many(&mut chip, NOW);
            assert_eq!(got[0], 0xF);
            assert_eq!(got[1..14], NOW_DIGITS);
            assert_eq!(got[14], 0xF);
        }
    }

    #[test]
    fn holds_the_time_from_the_leading_frame_on() {
        let mut chip = Srtc::default();
        chip.read(NOW, 0, HZ);
        assert_eq!(read_many::<13>(&mut chip, NOW + 5), NOW_DIGITS);
        chip.read(NOW + 5, 0, HZ);
        chip.read(NOW + 5, 0, HZ);
        assert_eq!(chip.read(NOW + 9, 0, HZ), 5);
    }

    #[test]
    fn a_pause_starts_over() {
        let mut chip = Srtc::default();
        // The counter may wrap.
        let start = u64::MAX - 500;
        chip.read(NOW, start, HZ);
        assert_eq!(chip.read(NOW, start.wrapping_add(1000), HZ), 0);
        assert_eq!(chip.read(NOW, start.wrapping_add(2000), HZ), 4);
        assert_eq!(chip.read(NOW, start.wrapping_add(3001), HZ), 0xF);
        assert_eq!(chip.read(NOW, start.wrapping_add(3001), HZ), 0);
    }

    #[test]
    fn sets_the_time() {
        let mut chip = Srtc::default();
        // 1999-12-31 23:59:58, then digits too many.
        write_all(&mut chip, &[0xE, 0, 8, 5, 9, 5, 3, 2, 1, 3, 12, 9, 9, 9, 1, 2, 3]);
        assert_eq!(chip.offset, 0);
        assert_eq!(chip.read(NOW, 0, HZ), 0, "not readable before the end");
        write_all(&mut chip, &[0xD]);
        assert_eq!(chip.offset, 946_684_798 - NOW);
        assert_eq!(
            read_many::<14>(&mut chip, NOW),
            [0xF, 8, 5, 9, 5, 3, 2, 1, 3, 12, 9, 9, 9, 5]
        );
        chip.read(NOW, 0, HZ);
        assert_eq!(
            read_many::<14>(&mut chip, NOW + 2),
            [0xF, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 10, 6]
        );
    }

    #[test]
    fn drops_a_time_cut_short() {
        let mut chip = Srtc {
            offset: 77,
            ..Srtc::default()
        };
        write_all(&mut chip, &[0xE, 0, 8, 5, 9, 5, 3, 2, 1, 3, 12, 9, 9, 0xD]);
        assert_eq!(chip.offset, 77);
        write_all(&mut chip, &[0xE, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0xE, 0xD]);
        assert_eq!(chip.offset, 77);
        assert_eq!(chip.read(NOW, 0, HZ), 0xF);
    }

    #[test]
    fn other_commands_silence_it_until_the_end() {
        let mut chip = Srtc::default();
        write_all(&mut chip, &[0xE, 4, 0, 1, 2]);
        assert_eq!(read_many::<3>(&mut chip, NOW), [0; 3]);
        write_all(&mut chip, &[0xD]);
        assert_eq!(chip.read(NOW, 0, HZ), 0xF);
        assert_eq!(chip.offset, 0);
    }

    #[test]
    fn stray_values_do_nothing_and_an_end_rewinds() {
        let mut chip = Srtc::default();
        chip.read(NOW, 0, HZ);
        write_all(&mut chip, &[0, 5, 0xF]);
        assert_eq!(read_many::<2>(&mut chip, NOW), [0, 4]);
        write_all(&mut chip, &[0xD]);
        assert_eq!(chip.read(NOW, 0, HZ), 0xF);
    }

    #[test]
    fn digits_that_make_no_date_are_brought_into_range() {
        let mut chip = Srtc::default();
        write_all(&mut chip, &[0xE, 0, 9, 9, 9, 9, 0, 3, 0, 0, 0, 1, 0, 10, 0xD]);
        assert_eq!(
            read_many::<13>(&mut chip, NOW),
            [0xF, 9, 5, 9, 5, 3, 2, 1, 0, 1, 1, 0, 10]
        );
    }

    #[test]
    fn far_times_and_odd_clocks_dont_panic() {
        for (now, offset) in [(i64::MAX, i64::MAX), (i64::MIN, i64::MIN), (i64::MIN, 0)] {
            let mut chip = Srtc {
                offset,
                ..Srtc::default()
            };
            let got: [u8; 15] = read_many(&mut chip, now);
            assert!(got.iter().all(|&value| value < 16));
            for value in [0xE, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xD] {
                chip.write(value, now);
            }
            chip.read(now, u64::MAX, 0);
        }
    }

    #[test]
    fn a_state_goes_on_in_the_middle_and_a_damaged_one_is_harmless() {
        const FORMAT: Format = Format::new(*b"SRTCTEST", 1);
        let mut chip = Srtc {
            offset: 5,
            ..Srtc::default()
        };
        read_many::<6>(&mut chip, NOW);
        let mut state = Vec::new();
        FORMAT.save(&mut state, Header { model: 0, game: 0 }, true, &chip);
        let mut copy = Srtc::default();
        FORMAT.open(&state, true).unwrap().load(&mut copy).unwrap();
        assert_eq!(read_many::<20>(&mut copy, NOW + 1), read_many::<20>(&mut chip, NOW + 1));

        chip.place = 255;
        assert_eq!(read_many::<2>(&mut chip, NOW), [0xF; 2]);
        chip.place = 255;
        chip.doing = Doing::Setting;
        write_all(&mut chip, &[1, 0xD]);
        assert_eq!(chip.offset, 5);
    }
}
