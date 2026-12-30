//! Dates and times from Unix time and back, for the cartridges with a clock.

const SECONDS_A_DAY: i64 = 86_400;

/// The Gregorian calendar repeats every 400 years, which are a whole number of weeks too.
const SPAN_YEARS: i64 = 400;
const SPAN_DAYS: i64 = 400 * 365 + 97;

/// 1970-01-01 to 2000-01-01. Spans are counted from 2000, so that each one starts with its long leap century.
const DAYS_TO_2000: i64 = 30 * 365 + 7;

/// The days of a common year before each month.
const BEFORE_MONTH: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

/// A date and a time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

impl Moment {
    /// The moment `t` seconds after 1970 began.
    pub fn from_unix(t: i64) -> Self {
        let days = t.div_euclid(SECONDS_A_DAY);
        let seconds = t.rem_euclid(SECONDS_A_DAY) as u32;

        let from_2000 = days - DAYS_TO_2000;
        let day_of_span = from_2000.rem_euclid(SPAN_DAYS);
        // As if every year were a leap year: at most one too few.
        let mut year = day_of_span / 366;
        if days_before_year(year + 1) <= day_of_span {
            year += 1;
        }
        let day_of_year = day_of_span - days_before_year(year);
        let leap = is_leap(year);
        let month = (1..12)
            .rev()
            .find(|&month| days_before_month(month, leap) <= day_of_year)
            .unwrap_or(0);

        Self {
            year: 2000 + from_2000.div_euclid(SPAN_DAYS) * SPAN_YEARS + year,
            month: month as u32 + 1,
            day: (day_of_year - days_before_month(month, leap)) as u32 + 1,
            hour: seconds / 3600,
            minute: seconds / 60 % 60,
            second: seconds % 60,
            // 1970 began on a Thursday.
            weekday: (days + 4).rem_euclid(7) as u32,
        }
    }

    /// The seconds from the start of 1970, or the nearest an `i64` can hold.
    ///
    /// The weekday isn't looked at. Other fields out of their range count as the nearest in it. Every month takes days
    /// up to 31, and those past its end run on into the next.
    pub fn to_unix(self) -> i64 {
        let days = days_since_1970(self.year, self.month.clamp(1, 12), self.day.clamp(1, 31));
        let seconds = self.hour.min(23) * 3600 + self.minute.min(59) * 60 + self.second.min(59);
        let total = i128::from(days) * i128::from(SECONDS_A_DAY) + i128::from(seconds);
        saturate(total)
    }
}

/// The days from 1970-01-01 to a date, or the nearest an `i64` can hold.
///
/// Days and months out of range count on, or back: 32 January is 1 February, and month 13 the next January.
pub fn days_since_1970(year: i64, month: u32, day: u32) -> i64 {
    let months = i64::from(month) - 1;
    // Wide enough for any year.
    let from_2000 = i128::from(year) - 2000 + i128::from(months.div_euclid(12));
    let month = months.rem_euclid(12) as usize;
    let spans = from_2000.div_euclid(i128::from(SPAN_YEARS));
    let year = from_2000.rem_euclid(i128::from(SPAN_YEARS)) as i64;

    let in_span = days_before_year(year) + days_before_month(month, is_leap(year)) + i64::from(day) - 1;
    saturate(spans * i128::from(SPAN_DAYS) + i128::from(in_span + DAYS_TO_2000))
}

/// Days from the start of a span to that of one of its years, 0 to 400.
fn days_before_year(year: i64) -> i64 {
    // Of the years before this one, those that divide by 4, by 100 and by 400. Year 0 is the only one of the last.
    let leaps = (year + 3) / 4 - (year + 99) / 100 + (year + 399) / 400;
    year * 365 + leaps
}

/// `month` counts from 0 here.
fn days_before_month(month: usize, leap: bool) -> i64 {
    BEFORE_MONTH[month] + i64::from(leap && month >= 2)
}

/// `year` is that of a span.
fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn saturate(wide: i128) -> i64 {
    wide.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Moment {
        Moment {
            year,
            month,
            day,
            hour,
            minute,
            second,
            weekday: 0,
        }
    }

    /// Walks the calendar a day at a time, with nothing but the lengths of the months.
    #[test]
    fn every_day_of_1600_to_2400() {
        // 1600-01-01 was a Saturday.
        let mut weekday = 6;
        let mut days = days_since_1970(1600, 1, 1);
        assert_eq!(days, -135_140);
        for year in 1600..=2400 {
            let leap = year % 400 == 0 || year % 4 == 0 && year % 100 != 0;
            let lengths = [31, 28 + u32::from(leap), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            for (month, length) in (1..).zip(lengths) {
                for day in 1..=length {
                    assert_eq!(days_since_1970(year, month, day), days);
                    let noon = Moment {
                        weekday,
                        ..at(year, month, day, 12, 34, 56)
                    };
                    let t = days * SECONDS_A_DAY + 45_296;
                    assert_eq!(Moment::from_unix(t), noon);
                    assert_eq!(noon.to_unix(), t);
                    // The day's first and last seconds.
                    let first = Moment::from_unix(days * SECONDS_A_DAY);
                    assert_eq!(
                        first,
                        Moment {
                            weekday,
                            ..at(year, month, day, 0, 0, 0)
                        }
                    );
                    let last = Moment::from_unix(days * SECONDS_A_DAY + 86_399);
                    assert_eq!(
                        last,
                        Moment {
                            weekday,
                            ..at(year, month, day, 23, 59, 59)
                        }
                    );
                    weekday = (weekday + 1) % 7;
                    days += 1;
                }
            }
        }
    }

    #[test]
    fn known_moments() {
        assert_eq!(
            Moment::from_unix(0),
            Moment {
                weekday: 4,
                ..at(1970, 1, 1, 0, 0, 0)
            }
        );
        assert_eq!(
            Moment::from_unix(-1),
            Moment {
                weekday: 3,
                ..at(1969, 12, 31, 23, 59, 59)
            }
        );
        assert_eq!(
            Moment::from_unix(1_000_000_000),
            Moment {
                weekday: 0,
                ..at(2001, 9, 9, 1, 46, 40)
            }
        );
        assert_eq!(
            Moment::from_unix(951_782_400),
            Moment {
                weekday: 2,
                ..at(2000, 2, 29, 0, 0, 0)
            }
        );
    }

    #[test]
    fn the_far_ends() {
        for t in [i64::MIN, i64::MIN + 1, -1 << 60, 1 << 60, i64::MAX - 1, i64::MAX] {
            assert_eq!(Moment::from_unix(t).to_unix(), t);
        }
        for (year, end) in [(i64::MIN, i64::MIN), (-300_000_000_000, i64::MIN), (i64::MAX, i64::MAX)] {
            assert_eq!(at(year, 1, 1, 0, 0, 0).to_unix(), end);
            assert_eq!(
                at(year, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX).to_unix(),
                end
            );
        }
        assert_eq!(days_since_1970(i64::MAX, u32::MAX, u32::MAX), i64::MAX);
        assert_eq!(days_since_1970(i64::MIN, 0, 0), i64::MIN);
    }

    #[test]
    fn fields_out_of_range() {
        assert_eq!(at(2001, 2, 31, 0, 0, 0).to_unix(), at(2001, 3, 3, 0, 0, 0).to_unix());
        assert_eq!(
            at(2001, 0, 0, 30, 70, 99).to_unix(),
            at(2001, 1, 1, 23, 59, 59).to_unix()
        );
        assert_eq!(at(2001, 13, 99, 0, 0, 0).to_unix(), at(2001, 12, 31, 0, 0, 0).to_unix());
        assert_eq!(days_since_1970(2001, 1, 366), days_since_1970(2002, 1, 1));
        assert_eq!(days_since_1970(2001, 1, 0), days_since_1970(2000, 12, 31));
        assert_eq!(days_since_1970(2001, 14, 1), days_since_1970(2002, 2, 1));
        assert_eq!(days_since_1970(2001, 0, 1), days_since_1970(2000, 12, 1));
    }
}
