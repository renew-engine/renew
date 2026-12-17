//! Turning a field's text into a typed value.

/// A type one field of a table can be read as.
///
/// Parsing never depends on the machine's regional settings: the decimal
/// separator is always `.`, and there are no grouping separators.
/// Surrounding ASCII whitespace is ignored for everything except
/// `String`.
pub trait FromField: Sized {
    /// What this type is, in words, for the error message ("a whole
    /// number", "true or false").
    const EXPECTED: &'static str;

    /// The value `text` spells, or `None` if it spells none.
    fn from_field(text: &str) -> Option<Self>;
}

macro_rules! integer_fields {
    ($($kind:ty),*) => {$(
        impl FromField for $kind {
            const EXPECTED: &'static str = concat!("a whole number that fits ", stringify!($kind));

            fn from_field(text: &str) -> Option<Self> {
                text.trim().parse().ok()
            }
        }
    )*};
}

integer_fields!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);

impl FromField for f64 {
    const EXPECTED: &'static str = "a finite number";

    fn from_field(text: &str) -> Option<Self> {
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
    }
}

impl FromField for f32 {
    const EXPECTED: &'static str = "a finite number";

    fn from_field(text: &str) -> Option<Self> {
        text.trim()
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
    }
}

impl FromField for bool {
    const EXPECTED: &'static str = "true or false";

    fn from_field(text: &str) -> Option<Self> {
        let text = text.trim();
        let is = |word: &str| text.eq_ignore_ascii_case(word);
        if is("true") || is("1") || is("yes") || is("on") {
            Some(true)
        } else if is("false") || is("0") || is("no") || is("off") {
            Some(false)
        } else {
            None
        }
    }
}

impl FromField for char {
    const EXPECTED: &'static str = "a single character";

    fn from_field(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        let first = chars.next()?;
        chars.next().is_none().then_some(first)
    }
}

impl FromField for String {
    const EXPECTED: &'static str = "text";

    fn from_field(text: &str) -> Option<Self> {
        Some(text.to_owned())
    }
}

/// An empty (or all-whitespace) field is `None`; anything else must be a
/// valid `T`.
impl<T: FromField> FromField for Option<T> {
    const EXPECTED: &'static str = T::EXPECTED;

    fn from_field(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            Some(None)
        } else {
            T::from_field(text).map(Some)
        }
    }
}
