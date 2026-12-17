//! Decimal text: printing a [`Fixed`] and reading one back.
//!
//! Tuning tables arrive as text, and a simulation that read `9.81` through a
//! float parser would have put a float — and that parser's rounding — into
//! its state. Reading here is integer arithmetic from the digits to the raw
//! pattern, correctly rounded, so the same text gives the same bits on every
//! target.

use core::fmt;
use core::str::FromStr;

use crate::Fixed;

/// Why a string was not a [`Fixed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParseFixedError {
    /// The string was empty, or had a sign and nothing else.
    Empty,
    /// A character that is not part of a decimal number, or a number with no
    /// digits.
    Invalid,
    /// A number outside the representable range of ±2⁴⁷.
    OutOfRange,
}

impl fmt::Display for ParseFixedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "cannot read a number from an empty string",
            Self::Invalid => "not a decimal number",
            Self::OutOfRange => "number is outside the fixed-point range",
        })
    }
}

impl core::error::Error for ParseFixedError {}

/// How many digits after the point are read. A rounding boundary of this
/// format has at most seventeen, so nothing past twenty-four can change the
/// result.
const FRACTION_DIGITS: usize = 24;

impl Fixed {
    /// From decimal text: an optional sign, digits with an optional point,
    /// and an optional exponent — `"9.81"`, `"-0.5"`, `".25"`, `"1e-3"`.
    ///
    /// **Correctly rounded** to the nearest representable value, ties away
    /// from zero, by integer arithmetic alone: the same text is the same
    /// bits everywhere. No whitespace, no digit separators, no infinities.
    ///
    /// ```
    /// use renew_fixed::Fixed;
    ///
    /// let gravity: Fixed = "9.81".parse().unwrap();
    /// assert_eq!(gravity, Fixed::from_ratio(981, 100));
    /// assert_eq!(gravity.to_string(), "9.81");
    /// assert_eq!(format!("{gravity:.1}"), "9.8");
    /// assert!("nine".parse::<Fixed>().is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// [`ParseFixedError`] when the text is empty, is not a decimal number,
    /// or names a value outside the representable range.
    pub fn parse_decimal(text: &str) -> Result<Self, ParseFixedError> {
        let bytes = text.as_bytes();
        let (negative, rest) = match bytes.split_first() {
            None => return Err(ParseFixedError::Empty),
            Some((b'-', rest)) => (true, rest),
            Some((b'+', rest)) => (false, rest),
            Some(_) => (false, bytes),
        };
        if rest.is_empty() {
            return Err(ParseFixedError::Empty);
        }
        let digits_end = |from: &[u8]| from.iter().take_while(|b| b.is_ascii_digit()).count();

        let whole_len = digits_end(rest);
        let (whole, rest) = rest.split_at(whole_len);
        let (fraction, rest) = match rest.split_first() {
            Some((b'.', after)) => after.split_at(digits_end(after)),
            _ => (&rest[..0], rest),
        };
        if whole.is_empty() && fraction.is_empty() {
            return Err(ParseFixedError::Invalid);
        }
        let exponent = match rest.split_first() {
            None => 0i64,
            Some((b'e' | b'E', after)) => {
                let (down, power) = match after.split_first() {
                    Some((b'-', power)) => (true, power),
                    Some((b'+', power)) => (false, power),
                    _ => (false, after),
                };
                if power.is_empty() || digits_end(power) != power.len() {
                    return Err(ParseFixedError::Invalid);
                }
                // Past a few hundred the answer is zero or out of range
                // whatever the digits say; the cap keeps the arithmetic small.
                let size = power.iter().fold(0i64, |total, digit| {
                    (total * 10 + i64::from(digit - b'0')).min(10_000)
                });
                if down { -size } else { size }
            }
            Some(_) => return Err(ParseFixedError::Invalid),
        };

        // The digits as one run, with the point `exponent` places to the
        // right of where it was written.
        let total = i64::try_from(whole.len() + fraction.len()).unwrap_or(i64::MAX);
        let point = i64::try_from(whole.len())
            .unwrap_or(i64::MAX)
            .saturating_add(exponent);
        let digit_at = |position: i64| -> u128 {
            if position < 0 || position >= total {
                return 0;
            }
            let index = usize::try_from(position).unwrap_or(usize::MAX);
            let byte = if index < whole.len() {
                whole[index]
            } else {
                fraction[index - whole.len()]
            };
            u128::from(byte - b'0')
        };

        // The whole part; one digit past the range is already too many.
        let limit = 1u128 << 48;
        let mut integer: u128 = 0;
        let mut position = 0;
        while position < point {
            integer = integer * 10 + digit_at(position);
            if integer > limit {
                // Only an all-zero tail could still fit, and it cannot bring
                // a value this size back.
                return Err(ParseFixedError::OutOfRange);
            }
            position += 1;
        }
        // The fraction, as an integer count of 10⁻²⁴.
        let mut numerator: u128 = 0;
        let mut scale: u128 = 1;
        for offset in 0..FRACTION_DIGITS {
            let place = point.saturating_add(i64::try_from(offset).unwrap_or(i64::MAX));
            numerator = numerator * 10 + digit_at(place);
            scale *= 10;
        }
        let magnitude = (integer << 16) + ((numerator << 16) + scale / 2) / scale;
        let raw = if negative {
            -i128::try_from(magnitude).unwrap_or(i128::MAX)
        } else {
            i128::try_from(magnitude).unwrap_or(i128::MAX)
        };
        i64::try_from(raw)
            .map(Self::from_bits)
            .map_err(|_| ParseFixedError::OutOfRange)
    }
}

impl FromStr for Fixed {
    type Err = ParseFixedError;

    /// [`Fixed::parse_decimal`].
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse_decimal(text)
    }
}

impl fmt::Display for Fixed {
    /// As a decimal number.
    ///
    /// With no precision given, the shortest form that reads back as the
    /// same value: up to five digits after the point, trailing zeros
    /// dropped (`3`, `0.5`, `-1.25`, `0.33333`). With a precision
    /// (`{:.3}`), exactly that many digits, rounded to nearest with ties
    /// away from zero. Sixteen digits print any value exactly. Width, fill
    /// and sign flags behave as for integers.
    ///
    /// The derived `Debug` shows the raw pattern, which is what a failing
    /// bit-exact comparison needs to see.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = u128::from(self.to_bits().unsigned_abs());
        let requested = f.precision();
        // Sixteen digits are exact (2⁻¹⁶ has sixteen); more are zeros.
        let digits = requested.unwrap_or(5).min(16);
        let scale = 10u128.pow(u32::try_from(digits).unwrap_or(16));
        let scaled = (magnitude * scale + (1 << 15)) >> 16;
        let (whole, mut fraction) = (scaled / scale, scaled % scale);

        // 15 whole digits, a point, and up to 16 fraction digits.
        let mut buffer = [0u8; 40];
        let mut length = 0;
        let mut push = |byte: u8| {
            buffer[length] = byte;
            length += 1;
        };
        let mut shown = digits;
        if requested.is_none() {
            while shown > 0 && fraction % 10 == 0 {
                fraction /= 10;
                shown -= 1;
            }
        }
        // Digits come out least significant first, so the text is built
        // backwards and reversed.
        for _ in 0..shown {
            push(b'0' + u8::try_from(fraction % 10).unwrap_or(0));
            fraction /= 10;
        }
        if shown > 0 {
            push(b'.');
        }
        let mut rest = whole;
        loop {
            push(b'0' + u8::try_from(rest % 10).unwrap_or(0));
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        buffer[..length].reverse();
        let text = core::str::from_utf8(&buffer[..length]).map_err(|_| fmt::Error)?;
        // A precision past sixteen is honoured with zeros, written directly:
        // the padding helper below takes one string.
        let extra = requested.map_or(0, |precision| precision.saturating_sub(16));
        if extra == 0 {
            return f.pad_integral(self.to_bits() >= 0, "", text);
        }
        if self.to_bits() < 0 {
            f.write_str("-")?;
        }
        f.write_str(text)?;
        for _ in 0..extra {
            f.write_str("0")?;
        }
        Ok(())
    }
}

impl fmt::Display for crate::Vec2 {
    /// As `(x, y)`, each component printed as a [`Fixed`] with the same
    /// precision and flags.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        fmt::Display::fmt(&self.x, f)?;
        f.write_str(", ")?;
        fmt::Display::fmt(&self.y, f)?;
        f.write_str(")")
    }
}

impl fmt::Display for crate::Vec3 {
    /// As `(x, y, z)`, each component printed as a [`Fixed`] with the same
    /// precision and flags.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        fmt::Display::fmt(&self.x, f)?;
        f.write_str(", ")?;
        fmt::Display::fmt(&self.y, f)?;
        f.write_str(", ")?;
        fmt::Display::fmt(&self.z, f)?;
        f.write_str(")")
    }
}

impl fmt::Display for crate::Quat {
    /// As `(x, y, z; w)`, each component printed as a [`Fixed`] with the
    /// same precision and flags.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        fmt::Display::fmt(&self.x, f)?;
        f.write_str(", ")?;
        fmt::Display::fmt(&self.y, f)?;
        f.write_str(", ")?;
        fmt::Display::fmt(&self.z, f)?;
        f.write_str("; ")?;
        fmt::Display::fmt(&self.w, f)?;
        f.write_str(")")
    }
}

impl fmt::Display for crate::Angle {
    /// In degrees in `(−180, 180]`, with a degree sign: `90°`, `-45.5°`.
    /// The derived `Debug` shows the raw units.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_degrees(), f)?;
        f.write_str("°")
    }
}

#[cfg(test)]
mod tests {
    use super::ParseFixedError;
    use crate::Fixed;

    #[test]
    fn vectors_rotations_and_angles_print_their_components() {
        use crate::{Angle, Quat, Vec2, Vec3};
        let v = Vec3::new(Fixed::from_ratio(3, 2), Fixed::ZERO, Fixed::from_int(-2));
        assert_eq!(v.to_string(), "(1.5, 0, -2)");
        assert_eq!(format!("{v:.2}"), "(1.50, 0.00, -2.00)");
        assert_eq!(Vec2::from_ints(4, -1).to_string(), "(4, -1)");
        assert_eq!(Quat::IDENTITY.to_string(), "(0, 0, 0; 1)");
        assert_eq!(Angle::QUARTER.to_string(), "90°");
        assert_eq!(Angle::THREE_QUARTERS.to_string(), "-90°");
        assert_eq!(format!("{:.1}", Angle::from_turn_ratio(1, 16)), "22.5°");
    }

    #[test]
    fn decimal_text_reads_to_the_nearest_value() {
        let read = |text: &str| text.parse::<Fixed>();
        assert_eq!(read("9.81"), Ok(Fixed::from_ratio(981, 100)));
        assert_eq!(read("-0.5"), Ok(Fixed::from_ratio(-1, 2)));
        assert_eq!(read("+3"), Ok(Fixed::from_int(3)));
        assert_eq!(read(".25"), Ok(Fixed::from_ratio(1, 4)));
        assert_eq!(read("7."), Ok(Fixed::from_int(7)));
        assert_eq!(read("1e-3"), Ok(Fixed::from_milli(1)));
        assert_eq!(read("12.5E2"), Ok(Fixed::from_int(1250)));
        assert_eq!(read("0.00125e3"), Ok(Fixed::from_ratio(5, 4)));
        assert_eq!(read("000.000"), Ok(Fixed::ZERO));
        assert_eq!(read("-0"), Ok(Fixed::ZERO));
        // Half a unit rounds away from zero, in both directions, and a hair
        // either side of it goes the way it leans.
        assert_eq!(read("0.00000762939453125"), Ok(Fixed::EPSILON));
        assert_eq!(read("-0.00000762939453125"), Ok(-Fixed::EPSILON));
        assert_eq!(read("0.00000762939453124999"), Ok(Fixed::ZERO));
        assert_eq!(
            read("0.000007629394531250000000000000000001"),
            Ok(Fixed::EPSILON)
        );
        assert_eq!(read("1e-400"), Ok(Fixed::ZERO));
        // The ends of the range, exactly.
        assert_eq!(read("-140737488355328"), Ok(Fixed::MIN));
        assert_eq!(read("140737488355327.9999847412109375"), Ok(Fixed::MAX));
        assert_eq!(read("140737488355328"), Err(ParseFixedError::OutOfRange));
        assert_eq!(read("1e40"), Err(ParseFixedError::OutOfRange));
        assert_eq!(
            read("99999999999999999999999999999999999999999999"),
            Err(ParseFixedError::OutOfRange)
        );

        assert_eq!(read(""), Err(ParseFixedError::Empty));
        assert_eq!(read("-"), Err(ParseFixedError::Empty));
        for bad in [
            ".", "e5", "1e", "1e+", "1.2.3", " 1", "1 ", "0x10", "1_000", "nan", "1e5x", "--1",
        ] {
            assert_eq!(read(bad), Err(ParseFixedError::Invalid), "{bad:?}");
        }
    }

    #[test]
    fn printing_is_the_shortest_text_that_reads_back() {
        let show = |value: Fixed| value.to_string();
        assert_eq!(show(Fixed::from_int(3)), "3");
        assert_eq!(show(Fixed::ZERO), "0");
        assert_eq!(show(Fixed::from_ratio(1, 2)), "0.5");
        assert_eq!(show(Fixed::from_ratio(-5, 4)), "-1.25");
        assert_eq!(show(Fixed::from_ratio(1, 3)), "0.33333");
        assert_eq!(show(Fixed::EPSILON), "0.00002");
        assert_eq!(show(Fixed::MIN), "-140737488355328");
        assert_eq!(format!("{:.2}", Fixed::from_ratio(981, 100)), "9.81");
        assert_eq!(format!("{:.0}", Fixed::from_ratio(5, 2)), "3");
        assert_eq!(format!("{:.0}", Fixed::from_ratio(-5, 2)), "-3");
        assert_eq!(format!("{:.3}", Fixed::from_int(2)), "2.000");
        assert_eq!(format!("{:.16}", Fixed::EPSILON), "0.0000152587890625");
        assert_eq!(format!("{:.18}", Fixed::EPSILON), "0.000015258789062500");
        assert_eq!(
            format!("{:>8.2}|{:<6}|{:+}", Fixed::ONE, Fixed::TWO, Fixed::HALF),
            "    1.00|2     |+0.5"
        );
        assert_eq!(format!("{:06.1}", Fixed::from_ratio(-3, 2)), "-001.5");

        // Every value survives a trip through its default text.
        let mut raw = -200_003i64;
        while raw < 200_000 {
            let value = Fixed::from_bits(raw);
            assert_eq!(show(value).parse::<Fixed>(), Ok(value), "{raw}");
            raw += 7;
        }
        for raw in [
            i64::MIN,
            i64::MIN + 1,
            i64::MAX,
            i64::MAX - 1,
            1 << 40,
            -(1 << 40) + 1,
        ] {
            let value = Fixed::from_bits(raw);
            assert_eq!(show(value).parse::<Fixed>(), Ok(value), "{raw}");
        }
    }
}
