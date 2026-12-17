//! Linear RGBA colour and the conversions to and from the encodings
//! colours are authored in.

use crate::Vec4;

/// A colour as **linear** red, green, blue and **straight**
/// (un-premultiplied) alpha — the form lighting and blending arithmetic
/// is correct in.
///
/// Components are not clamped: values above one are meaningful (HDR
/// light), and the conversions to 8-bit clamp on the way out. Authored
/// colours — hex codes, 8-bit pixels, HSV pickers — are sRGB-encoded;
/// the `srgb`, `hex` and `hsv` constructors decode them with the exact
/// piecewise sRGB transfer function. Alpha is never gamma-encoded.
///
/// Layout: `[r, g, b, a]`, 16 bytes, align 4 (`#[repr(C)]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    /// Linear red.
    pub r: f32,
    /// Linear green.
    pub g: f32,
    /// Linear blue.
    pub b: f32,
    /// Straight alpha: 0 transparent, 1 opaque.
    pub a: f32,
}

/// Decode one sRGB-encoded channel in `[0, 1]` to linear light (the
/// exact IEC 61966-2-1 piecewise curve, not a 2.2 power).
#[must_use]
pub fn srgb_to_linear(encoded: f32) -> f32 {
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// Encode one linear channel to sRGB (the exact inverse of
/// [`srgb_to_linear`]). One encodes to exactly one, so linear white is
/// sRGB white.
#[must_use]
pub fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        // 1.055 p - 0.055 written as p + 0.055 (p - 1): the same curve,
        // without rounding the two terms apart near one.
        let p = linear.powf(1.0 / 2.4);
        p + 0.055 * (p - 1.0)
    }
}

/// A unit-range value as the nearest byte, clamped; NaN is zero.
fn to_unorm8(value: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the operand is clamped to 0..=255 first, and the cast maps NaN to zero"
    )]
    let byte = (crate::clamp01(value) * 255.0 + 0.5) as u8;
    byte
}

/// A byte as a unit-range value.
fn from_unorm8(byte: u8) -> f32 {
    f32::from(byte) / 255.0
}

impl Color {
    /// Opaque white.
    pub const WHITE: Self = Self::rgb(1.0, 1.0, 1.0);
    /// Opaque black.
    pub const BLACK: Self = Self::rgb(0.0, 0.0, 0.0);
    /// Fully transparent black.
    pub const TRANSPARENT: Self = Self::rgba(0.0, 0.0, 0.0, 0.0);
    /// Opaque pure red.
    pub const RED: Self = Self::rgb(1.0, 0.0, 0.0);
    /// Opaque pure green.
    pub const GREEN: Self = Self::rgb(0.0, 1.0, 0.0);
    /// Opaque pure blue.
    pub const BLUE: Self = Self::rgb(0.0, 0.0, 1.0);
    /// Opaque yellow (red plus green).
    pub const YELLOW: Self = Self::rgb(1.0, 1.0, 0.0);
    /// Opaque cyan (green plus blue).
    pub const CYAN: Self = Self::rgb(0.0, 1.0, 1.0);
    /// Opaque magenta (red plus blue).
    pub const MAGENTA: Self = Self::rgb(1.0, 0.0, 1.0);
    /// Opaque middle grey as displayed: sRGB 50%, linear ~0.214.
    pub const GRAY: Self = Self::rgb(0.214_041_14, 0.214_041_14, 0.214_041_14);

    /// An opaque colour from linear components.
    #[must_use]
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// A colour from linear components and straight alpha.
    #[must_use]
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// An opaque grey of the given linear intensity.
    #[must_use]
    pub const fn gray(value: f32) -> Self {
        Self::rgb(value, value, value)
    }

    /// A colour from sRGB-encoded components in `[0, 1]` and straight
    /// alpha.
    #[must_use]
    pub fn from_srgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: srgb_to_linear(r),
            g: srgb_to_linear(g),
            b: srgb_to_linear(b),
            a,
        }
    }

    /// The sRGB-encoded components and straight alpha, unclamped.
    #[must_use]
    pub fn to_srgba(self) -> [f32; 4] {
        [
            linear_to_srgb(self.r),
            linear_to_srgb(self.g),
            linear_to_srgb(self.b),
            self.a,
        ]
    }

    /// An opaque colour from 8-bit sRGB.
    #[must_use]
    pub fn from_srgb8(rgb: [u8; 3]) -> Self {
        Self::from_srgba8([rgb[0], rgb[1], rgb[2], 255])
    }

    /// A colour from 8-bit sRGB with 8-bit straight alpha — the pixel
    /// format of authored images.
    #[must_use]
    pub fn from_srgba8(rgba: [u8; 4]) -> Self {
        Self::from_srgba(
            from_unorm8(rgba[0]),
            from_unorm8(rgba[1]),
            from_unorm8(rgba[2]),
            from_unorm8(rgba[3]),
        )
    }

    /// 8-bit sRGB with 8-bit straight alpha, rounded to nearest and
    /// clamped. Round-trips every [`from_srgba8`](Self::from_srgba8)
    /// input exactly.
    #[must_use]
    pub fn to_srgba8(self) -> [u8; 4] {
        [
            to_unorm8(linear_to_srgb(self.r)),
            to_unorm8(linear_to_srgb(self.g)),
            to_unorm8(linear_to_srgb(self.b)),
            to_unorm8(self.a),
        ]
    }

    /// 8-bit **linear** components (no transfer function), rounded and
    /// clamped — for data textures and vertex colours stored linearly.
    #[must_use]
    pub fn to_linear_rgba8(self) -> [u8; 4] {
        [
            to_unorm8(self.r),
            to_unorm8(self.g),
            to_unorm8(self.b),
            to_unorm8(self.a),
        ]
    }

    /// A colour from 8-bit **linear** components (no transfer
    /// function).
    #[must_use]
    pub fn from_linear_rgba8(rgba: [u8; 4]) -> Self {
        Self::rgba(
            from_unorm8(rgba[0]),
            from_unorm8(rgba[1]),
            from_unorm8(rgba[2]),
            from_unorm8(rgba[3]),
        )
    }

    /// An opaque colour from a `0xRRGGBB` sRGB hex code. Bits above the
    /// low 24 are ignored.
    #[must_use]
    pub fn from_hex(rgb: u32) -> Self {
        let [_, r, g, b] = rgb.to_be_bytes();
        Self::from_srgb8([r, g, b])
    }

    /// A colour from a `0xRRGGBBAA` sRGB hex code with straight alpha.
    #[must_use]
    pub fn from_hex_rgba(rgba: u32) -> Self {
        Self::from_srgba8(rgba.to_be_bytes())
    }

    /// The `0xRRGGBBAA` sRGB hex code of this colour (rounded and
    /// clamped).
    #[must_use]
    pub fn to_hex_rgba(self) -> u32 {
        u32::from_be_bytes(self.to_srgba8())
    }

    /// Parse a CSS-style sRGB hex colour: `rgb`, `rgba`, `rrggbb` or
    /// `rrggbbaa`, with or without a leading `#`, in either case.
    /// `None` for anything else.
    #[must_use]
    pub fn parse_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#').unwrap_or(text).as_bytes();
        let nibble = |byte: u8| -> Option<u8> {
            match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            }
        };
        let mut rgba = [0_u8, 0, 0, 255];
        match digits.len() {
            // Short form: each digit stands for a doubled pair.
            3 | 4 => {
                for (channel, &digit) in rgba.iter_mut().zip(digits) {
                    *channel = nibble(digit)? * 17;
                }
            }
            6 | 8 => {
                for (channel, pair) in rgba.iter_mut().zip(digits.as_chunks::<2>().0) {
                    *channel = nibble(pair[0])? * 16 + nibble(pair[1])?;
                }
            }
            _ => return None,
        }
        Some(Self::from_srgba8(rgba))
    }

    /// An opaque colour from hue, saturation and value, as a colour
    /// picker presents them.
    ///
    /// `hue` is in **degrees** and wraps (0 red, 120 green, 240 blue);
    /// `saturation` and `value` are in `[0, 1]`. HSV describes the
    /// sRGB-encoded colour, so the result is decoded to linear.
    #[must_use]
    pub fn from_hsv(hue: f32, saturation: f32, value: f32) -> Self {
        let sector = hue.rem_euclid(360.0) / 60.0;
        let chroma = value * saturation;
        let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
        let (r, g, b) = if sector < 1.0 {
            (chroma, x, 0.0)
        } else if sector < 2.0 {
            (x, chroma, 0.0)
        } else if sector < 3.0 {
            (0.0, chroma, x)
        } else if sector < 4.0 {
            (0.0, x, chroma)
        } else if sector < 5.0 {
            (x, 0.0, chroma)
        } else {
            (chroma, 0.0, x)
        };
        let lift = value - chroma;
        Self::from_srgba(r + lift, g + lift, b + lift, 1.0)
    }

    /// [`from_hsv`](Self::from_hsv) with straight alpha.
    #[must_use]
    pub fn from_hsva(hue: f32, saturation: f32, value: f32, alpha: f32) -> Self {
        Self::from_hsv(hue, saturation, value).with_alpha(alpha)
    }

    /// The `(hue, saturation, value)` of this colour's sRGB encoding:
    /// hue in degrees `[0, 360)`, the others in `[0, 1]` for colours
    /// inside the sRGB gamut. Greys have no hue and report zero.
    #[must_use]
    pub fn to_hsv(self) -> (f32, f32, f32) {
        let [r, g, b, _] = self.to_srgba();
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let chroma = max - min;
        if chroma <= 0.0 {
            return (0.0, 0.0, max);
        }
        // Which channel is largest picks the sextant pair; exact
        // comparison against a value copied from one of the three.
        let hue = if max <= r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max <= g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        let degrees = hue * 60.0;
        (
            if degrees >= 360.0 { 0.0 } else { degrees },
            if max > 0.0 { chroma / max } else { 0.0 },
            max,
        )
    }

    /// Blend toward `other` in linear space, alpha included. `t` is not
    /// clamped.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }

    /// The same colour with a different alpha.
    #[must_use]
    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// This colour with its red, green and blue multiplied by its alpha
    /// — the form the "one, one-minus-source-alpha" blend expects. The
    /// alpha itself is unchanged.
    #[must_use]
    pub fn premultiplied(self) -> Self {
        Self {
            r: self.r * self.a,
            g: self.g * self.a,
            b: self.b * self.a,
            a: self.a,
        }
    }

    /// The straight-alpha colour of a premultiplied one. Fully
    /// transparent input answers transparent black.
    #[must_use]
    pub fn unpremultiplied(self) -> Self {
        if self.a > 0.0 {
            Self {
                r: self.r / self.a,
                g: self.g / self.a,
                b: self.b / self.a,
                a: self.a,
            }
        } else {
            Self::TRANSPARENT
        }
    }

    /// `[r, g, b, a]`, linear.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// A colour from linear `[r, g, b, a]`.
    #[must_use]
    pub const fn from_array(rgba: [f32; 4]) -> Self {
        Self::rgba(rgba[0], rgba[1], rgba[2], rgba[3])
    }

    /// `(r, g, b, a)` as a vector, linear.
    #[must_use]
    pub const fn to_vec4(self) -> Vec4 {
        Vec4::new(self.r, self.g, self.b, self.a)
    }

    /// A colour from a linear `(r, g, b, a)` vector.
    #[must_use]
    pub const fn from_vec4(rgba: Vec4) -> Self {
        Self::rgba(rgba.x, rgba.y, rgba.z, rgba.w)
    }

    /// Relative luminance: the Rec. 709 weighted sum of the linear
    /// components — how bright the colour looks, alpha ignored.
    #[must_use]
    pub fn luminance(self) -> f32 {
        0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b
    }

    /// This colour in the Oklab perceptual space, as `[L, a, b]`:
    /// lightness in `[0, 1]` for colours inside the sRGB gamut, and two
    /// opponent axes (green–red, blue–yellow) around zero. Equal steps
    /// in Oklab look like equal steps, which linear RGB and HSV do not
    /// offer. Alpha is not part of it.
    #[must_use]
    pub fn to_oklab(self) -> [f32; 3] {
        let l = 0.412_221_46 * self.r + 0.536_332_55 * self.g + 0.051_445_995 * self.b;
        let m = 0.211_903_5 * self.r + 0.680_699_5 * self.g + 0.107_396_96 * self.b;
        let s = 0.088_302_46 * self.r + 0.281_718_85 * self.g + 0.629_978_7 * self.b;
        let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
        [
            0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
            0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        ]
    }

    /// The opaque colour of an Oklab `[L, a, b]` triple — the inverse
    /// of [`to_oklab`](Self::to_oklab). Triples outside the sRGB gamut
    /// yield components outside `[0, 1]`.
    #[must_use]
    pub fn from_oklab(lab: [f32; 3]) -> Self {
        let l = lab[0] + 0.396_337_78 * lab[1] + 0.215_803_76 * lab[2];
        let m = lab[0] - 0.105_561_346 * lab[1] - 0.063_854_17 * lab[2];
        let s = lab[0] - 0.089_484_18 * lab[1] - 1.291_485_5 * lab[2];
        let (l, m, s) = (l * l * l, m * m * m, s * s * s);
        Self::rgb(
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        )
    }

    /// Blend toward `other` through Oklab: the perceptually even
    /// gradient between two colours, without the dark or grey band a
    /// linear blend puts between saturated hues. Alpha blends linearly.
    #[must_use]
    pub fn mix_oklab(self, other: Self, t: f32) -> Self {
        let from = self.to_oklab();
        let to = other.to_oklab();
        Self::from_oklab([
            from[0] + (to[0] - from[0]) * t,
            from[1] + (to[1] - from[1]) * t,
            from[2] + (to[2] - from[2]) * t,
        ])
        .with_alpha(self.a + (other.a - self.a) * t)
    }

    /// Every component clamped to `[0, 1]`.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            r: crate::clamp01(self.r),
            g: crate::clamp01(self.g),
            b: crate::clamp01(self.b),
            a: crate::clamp01(self.a),
        }
    }
}

impl Default for Color {
    /// Opaque white: the colour that leaves a texture or a tint
    /// unchanged.
    fn default() -> Self {
        Self::WHITE
    }
}

impl core::ops::Mul<f32> for Color {
    type Output = Self;

    /// Scale all four components — on a premultiplied colour this is a
    /// uniform fade.
    fn mul(self, scalar: f32) -> Self {
        Self::rgba(
            self.r * scalar,
            self.g * scalar,
            self.b * scalar,
            self.a * scalar,
        )
    }
}

impl core::ops::Mul for Color {
    type Output = Self;

    /// Component-wise product, alpha included: tinting.
    fn mul(self, other: Self) -> Self {
        Self::rgba(
            self.r * other.r,
            self.g * other.g,
            self.b * other.b,
            self.a * other.a,
        )
    }
}

impl core::ops::Add for Color {
    type Output = Self;

    /// Component-wise sum, alpha included: accumulating light.
    fn add(self, other: Self) -> Self {
        Self::rgba(
            self.r + other.r,
            self.g + other.g,
            self.b + other.b,
            self.a + other.a,
        )
    }
}

impl From<[f32; 4]> for Color {
    fn from(rgba: [f32; 4]) -> Self {
        Self::from_array(rgba)
    }
}

impl From<Color> for [f32; 4] {
    fn from(color: Color) -> Self {
        color.to_array()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_white_encodes_to_srgb_white() {
        assert_eq!(linear_to_srgb(1.0), 1.0);
        assert_eq!(Color::WHITE.to_srgba(), [1.0; 4]);
        assert_eq!(Color::WHITE.to_srgba8(), [255; 4]);
    }

    /// Every 8-bit sRGB value survives the trip to linear and back, and
    /// the curve passes through the published anchor points.
    #[test]
    fn srgb_bytes_round_trip_exactly() {
        for byte in 0..=255_u8 {
            let colour = Color::from_srgba8([byte, 255 - byte, byte / 2, byte]);
            assert_eq!(colour.to_srgba8(), [byte, 255 - byte, byte / 2, byte]);
        }
        assert!((srgb_to_linear(0.5) - 0.214_041_14).abs() < 1e-6);
        assert!((linear_to_srgb(0.214_041_14) - 0.5).abs() < 1e-6);
        // The two branches meet at the knee.
        assert!((srgb_to_linear(0.040_45) - 0.003_130_8).abs() < 1e-6);
        assert!((Color::from_srgb8([188, 188, 188]).r - 0.502_886_5).abs() < 1e-5);
    }

    #[test]
    fn hex_codes_parse_in_every_spelling() {
        let orange = Color::from_hex(0xFF_80_00);
        assert_eq!(orange.to_srgba8(), [255, 128, 0, 255]);
        assert_eq!(
            Color::from_hex_rgba(0xFF_80_00_40).to_srgba8(),
            [255, 128, 0, 64]
        );
        assert_eq!(
            Color::from_hex_rgba(0xFF_80_00_40).to_hex_rgba(),
            0xFF_80_00_40
        );
        assert_eq!(Color::parse_hex("#ff8000"), Some(orange));
        assert_eq!(Color::parse_hex("FF8000"), Some(orange));
        assert_eq!(
            Color::parse_hex("#ff800040"),
            Some(Color::from_hex_rgba(0xFF_80_00_40))
        );
        assert_eq!(Color::parse_hex("#f80"), Some(Color::from_hex(0xFF_88_00)));
        assert_eq!(
            Color::parse_hex("#f808"),
            Some(Color::from_hex_rgba(0xFF_88_00_88))
        );
        assert_eq!(
            Color::parse_hex("#ff80"),
            Some(Color::from_hex_rgba(0xFF_FF_88_00))
        );
        for bad in ["", "#", "#ff80000", "#gg8000", "ff 800", "#ff80é"] {
            assert_eq!(Color::parse_hex(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hsv_round_trips_and_hits_the_primaries() {
        assert_eq!(Color::from_hsv(0.0, 1.0, 1.0), Color::RED);
        assert_eq!(Color::from_hsv(120.0, 1.0, 1.0), Color::GREEN);
        assert_eq!(Color::from_hsv(-120.0, 1.0, 1.0), Color::BLUE);
        assert_eq!(Color::from_hsv(60.0, 1.0, 1.0), Color::YELLOW);
        for (h, s, v) in [
            (17.0, 0.3, 0.9),
            (200.0, 0.75, 0.5),
            (301.5, 1.0, 0.25),
            (359.0, 0.5, 1.0),
        ] {
            let (h2, s2, v2) = Color::from_hsv(h, s, v).to_hsv();
            assert!((h - h2).abs() < 0.05, "hue {h} came back {h2}");
            assert!((s - s2).abs() < 1e-3 && (v - v2).abs() < 1e-3);
        }
        assert_eq!(Color::gray(0.2).to_hsv().0.to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn oklab_round_trips_and_orders_lightness() {
        let white = Color::WHITE.to_oklab();
        assert!((white[0] - 1.0).abs() < 1e-4 && white[1].abs() < 1e-4 && white[2].abs() < 1e-4);
        assert!(Color::BLACK.to_oklab()[0].abs() < 1e-6);
        for colour in [
            Color::RED,
            Color::GREEN,
            Color::BLUE,
            Color::rgb(0.2, 0.5, 0.8),
        ] {
            let back = Color::from_oklab(colour.to_oklab());
            assert!(
                (back.r - colour.r).abs() < 1e-3
                    && (back.g - colour.g).abs() < 1e-3
                    && (back.b - colour.b).abs() < 1e-3,
                "{colour:?} came back {back:?}"
            );
        }
        // Published reference values: sRGB red is L 0.628, a 0.225, b 0.126.
        let red = Color::RED.to_oklab();
        assert!((red[0] - 0.628).abs() < 2e-3 && (red[1] - 0.225).abs() < 2e-3);
        assert!((red[2] - 0.126).abs() < 2e-3);
        // Yellow looks lighter than blue, and the midpoint of a
        // perceptual blend sits between them in lightness.
        let (yellow, blue) = (Color::YELLOW.to_oklab()[0], Color::BLUE.to_oklab()[0]);
        let middle = Color::YELLOW.mix_oklab(Color::BLUE.with_alpha(0.0), 0.5);
        assert!(yellow > blue);
        assert!((middle.to_oklab()[0] - f32::midpoint(yellow, blue)).abs() < 1e-3);
        assert!((middle.a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn arithmetic_blends_in_linear_space() {
        let half = Color::BLACK.lerp(Color::WHITE, 0.5);
        assert_eq!(half, Color::rgba(0.5, 0.5, 0.5, 1.0));
        assert_eq!(half.to_srgba8()[0], 188, "linear half is sRGB 188, not 128");
        assert!((Color::WHITE.luminance() - 1.0).abs() < 1e-6);
        let glass = Color::rgba(1.0, 0.5, 0.25, 0.5);
        assert_eq!(glass.premultiplied(), Color::rgba(0.5, 0.25, 0.125, 0.5));
        assert_eq!(glass.premultiplied().unpremultiplied(), glass);
        assert_eq!(
            glass * Color::rgba(0.5, 2.0, 4.0, 1.0),
            Color::rgba(0.5, 1.0, 1.0, 0.5)
        );
        assert_eq!(glass * 2.0, Color::rgba(2.0, 1.0, 0.5, 1.0));
        assert_eq!(Color::from_array(glass.to_array()), glass.with_alpha(0.5));
        assert_eq!(
            Color::rgba(2.0, -1.0, 0.5, f32::NAN).to_linear_rgba8(),
            [255, 0, 128, 0]
        );
    }
}
