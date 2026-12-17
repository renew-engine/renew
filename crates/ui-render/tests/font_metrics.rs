//! Layout's measurement questions answered by a parsed face: advances,
//! kerning and line metrics in `Fixed`, scaled from the font's own units.

#![allow(clippy::expect_used, reason = "a helper of tests")]

mod support;

use renew_ui::kit::{BakedMetrics, Fixed, FontId, TextMetrics};
use renew_ui_render::Fonts;

fn px(value: i32) -> Fixed {
    Fixed::from_int(value)
}

/// At 500 pixels per em every scale is exact (a half), so each answer
/// is the font's own number of units halved, to the raw unit.
#[test]
fn a_face_answers_in_its_own_units_scaled_to_the_size() {
    let mut fonts = Fonts::new();
    let font = fonts
        .load(support::kerned_test_font())
        .expect("the test font parses");
    assert_eq!(font, FontId(0));
    let size = px(500);
    // 'A' advances 600 units, the space 300, and a character the font
    // lacks advances by its missing glyph's 600.
    assert_eq!(fonts.advance(font, size, 'A'), px(300));
    assert_eq!(fonts.advance(font, size, ' '), px(150));
    assert_eq!(fonts.advance(font, size, 'Z'), px(300));
    // The one kerned pair pulls 'B' 100 units towards 'A'; the reverse
    // order and other pairs are not kerned.
    assert_eq!(fonts.kerning(font, size, 'A', 'B'), px(-50));
    assert_eq!(fonts.kerning(font, size, 'B', 'A'), Fixed::ZERO);
    assert_eq!(fonts.kerning(font, size, 'A', 'A'), Fixed::ZERO);
    // Ascent 800 above the baseline, descent 200 below it, no gap.
    assert_eq!(fonts.ascent(font, size), px(400));
    assert_eq!(fonts.descent(font, size), px(100));
    assert_eq!(fonts.line_height(font, size), px(500));
    // The face's answers, not the baked face's.
    assert_ne!(
        fonts.advance(font, size, 'A'),
        BakedMetrics.advance(font, size, 'A')
    );
}

/// A fractional size is measured at its exact value, and the answer is
/// rounded to the nearest raw unit rather than cut to a whole pixel.
#[test]
fn a_fractional_size_scales_by_its_exact_value() {
    let mut fonts = Fonts::new();
    let font = fonts
        .load(support::test_font())
        .expect("the test font parses");
    let size = Fixed::from_ratio(21, 2);
    // 600 units at 10.5 pixels per 1000 units is 6.3 pixels; 6.3 is
    // 412 876.8 raw units, so 412 877 within the f32 scale's rounding.
    let advance = fonts.advance(font, size, 'A').to_bits();
    assert!((advance - 412_877).abs() <= 1, "{advance}");
    // 800 units: 8.4 pixels, 550 502.4 raw units.
    let ascent = fonts.ascent(font, size).to_bits();
    assert!((ascent - 550_502).abs() <= 1, "{ascent}");
    // 200 units: 2.1 pixels, 137 625.6 raw units.
    let descent = fonts.descent(font, size).to_bits();
    assert!((descent - 137_626).abs() <= 1, "{descent}");
    // Ascent plus descent: 10.5 pixels exactly, 688 128 raw units.
    let line = fonts.line_height(font, size).to_bits();
    assert!((line - 688_128).abs() <= 1, "{line}");
    // This font has no kerning table, so nothing is ever kerned.
    assert_eq!(fonts.kerning(font, size, 'A', 'B'), Fixed::ZERO);
}
