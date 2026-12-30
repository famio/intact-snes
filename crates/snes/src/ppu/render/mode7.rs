//! How far mode 7's scroll is from its centre, after fullsnes's "SNES PPU Rotation/Scaling" chapter.

/// `scroll - centre` as the console keeps it: the low 10 bits of the difference, and its sign.
///
/// Both are 13-bit signed numbers. The answer is in 0..=1023 for a difference of 0 or more, else in -1024..=-1.
#[inline]
pub fn from_centre(scroll: i32, centre: i32) -> i32 {
    let difference = scroll - centre;
    // Every bit above the tenth becomes a copy of the sign.
    let sign = difference >> 31;
    (difference & 0x3FF) | (sign << 10)
}

#[cfg(test)]
mod tests {
    use super::from_centre;

    #[test]
    fn keeps_ten_bits_and_the_sign() {
        for scroll in (-4096..=4095).step_by(7).chain([4095]) {
            for centre in (-4096..=4095).step_by(5).chain([4095]) {
                let difference = scroll - centre;
                let got = from_centre(scroll, centre);
                assert_eq!((got - difference) % 1024, 0, "{scroll} - {centre}");
                let range = if difference >= 0 { 0..=1023 } else { -1024..=-1 };
                assert!(range.contains(&got), "{scroll} - {centre} = {got}");
            }
        }
    }

    #[test]
    fn edges() {
        assert_eq!(from_centre(0, 0), 0);
        assert_eq!(from_centre(1023, 0), 1023);
        assert_eq!(from_centre(1024, 0), 0);
        assert_eq!(from_centre(0, 1), -1);
        assert_eq!(from_centre(0, 1024), -1024);
        assert_eq!(from_centre(0, 1025), -1);
        assert_eq!(from_centre(4095, -4096), 1023);
        assert_eq!(from_centre(-4096, 4095), -1023);
    }
}
