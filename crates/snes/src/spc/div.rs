//! The SPC700's DIV YA,X, after fullsnes's "SPC700 Division Overflow/Result".

/// What DIV leaves in A, Y and the flags V and H.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Division {
    /// The quotient's low 8 bits.
    pub a: u8,
    /// The remainder.
    pub y: u8,
    /// The quotient's ninth bit: it didn't fit in A.
    pub v: bool,
    /// The low digit of Y was at least that of X before the division.
    pub h: bool,
}

/// Divides YA by X a bit at a time, as the chip does. Its answers for a quotient that doesn't fit, or for an X of 0,
/// come from that.
pub fn div(ya: u16, x: u8) -> Division {
    const BITS: u32 = 17;
    const MASK: u32 = (1 << BITS) - 1;

    // The remainder is in the high 8 bits and the quotient grows into the low 9.
    let mut work = u32::from(ya);
    let divisor = u32::from(x) << 9;
    for _ in 0..9 {
        work = (work << 1 | work >> (BITS - 1)) & MASK;
        work ^= u32::from(work >= divisor);
        if work & 1 != 0 {
            work = work.wrapping_sub(divisor) & MASK;
        }
    }
    let [_, y] = ya.to_le_bytes();
    Division {
        a: work as u8,
        y: (work >> 9) as u8,
        v: work & 0x100 != 0,
        h: y & 0xF >= x & 0xF,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_plain_division_while_the_quotient_fits_nine_bits() {
        for x in 1..=255_u8 {
            for ya in 0..=u16::MAX {
                let (quotient, rest) = (ya / u16::from(x), ya % u16::from(x));
                if quotient < 512 {
                    let got = div(ya, x);
                    assert_eq!(
                        (got.a, got.y, got.v),
                        (quotient as u8, rest as u8, quotient > 255),
                        "{ya} / {x}"
                    );
                }
            }
        }
    }

    /// Worked out by hand: with a divisor of 0, each turn flips the bottom bit and takes nothing away.
    #[test]
    fn by_zero() {
        for ya in [0, 0x1234, 0x80FF, 0xFFFF_u16] {
            let got = div(ya, 0);
            let [low, high] = ya.to_le_bytes();
            assert_eq!((got.a, got.y), (!high, low), "{ya:04X}");
            assert!(got.v, "the top bit of 17 is always 0 at first");
            assert!(got.h);
        }
    }

    #[test]
    fn half_carry_compares_the_low_digits() {
        assert!(div(0x1500, 0x25).h);
        assert!(!div(0x1400, 0x25).h);
        assert!(div(0x0600, 0xF5).h);
    }
}
