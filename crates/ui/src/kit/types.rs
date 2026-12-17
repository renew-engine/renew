//! The kit's value vocabulary: colours, lengths, corner radii, fills,
//! borders, shadows, transforms and images. Plain data, all integer or
//! fixed-point, so a style is something a digest could fold.

use renew_fixed::{Angle, Fixed};

use super::fx::{self, f};
use crate::{Edges, Rect};

/// An authored colour: sRGB bytes with straight (not premultiplied)
/// alpha. Presentation decodes to linear light and premultiplies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
    /// Red, sRGB encoded.
    pub r: u8,
    /// Green, sRGB encoded.
    pub g: u8,
    /// Blue, sRGB encoded.
    pub b: u8,
    /// Coverage, 255 opaque.
    pub a: u8,
}

impl Color {
    /// Fully transparent black: draws nothing.
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    /// Opaque white.
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    /// Opaque black.
    pub const BLACK: Self = Self::rgb(0, 0, 0);

    /// An opaque colour from sRGB bytes.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// A colour from sRGB bytes and straight alpha.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// A colour from `0xRRGGBB`, opaque.
    #[must_use]
    pub const fn hex(value: u32) -> Self {
        Self::rgb(
            ((value >> 16) & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            (value & 0xff) as u8,
        )
    }

    /// The same colour with a different alpha.
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// This colour moved `t` of the way to `other`, per channel.
    #[must_use]
    pub fn lerp(self, other: Self, t: Fixed) -> Self {
        // Fading to or from nothing keeps the visible end's hue, so a
        // plate appearing from transparent does not pass through grey.
        let (from, to) = if self.a == 0 {
            (other.with_alpha(0), other)
        } else if other.a == 0 {
            (self, self.with_alpha(0))
        } else {
            (self, other)
        };
        Self {
            r: fx::lerp_u8(from.r, to.r, t),
            g: fx::lerp_u8(from.g, to.g, t),
            b: fx::lerp_u8(from.b, to.b, t),
            a: fx::lerp_u8(from.a, to.a, t),
        }
    }

    /// This colour with its alpha scaled by `opacity` in `[0, 1]`.
    #[must_use]
    pub fn faded(self, opacity: Fixed) -> Self {
        Self {
            a: fx::lerp_u8(0, self.a, opacity),
            ..self
        }
    }

    /// Relative luminance in `[0, 1]`: each channel decoded through
    /// the sRGB transfer curve, weighted 0.2126 / 0.7152 / 0.0722.
    /// Alpha is ignored. Used for contrast checks.
    #[must_use]
    pub fn luminance(self) -> Fixed {
        let channel = |byte: u8| {
            let value = fx::ratio(i32::from(byte), 255);
            if value <= fx::ratio(4045, 100_000) {
                value * fx::ratio(100, 1292)
            } else {
                // ((v + 0.055) / 1.055) ^ 2.4, as two to the power of
                // 2.4 times the base-two logarithm.
                let base = (value + fx::ratio(55, 1000)) * fx::ratio(1000, 1055);
                fx::exp2(fx::log2(base) * fx::ratio(24, 10))
            }
        };
        channel(self.r) * fx::ratio(2126, 10_000)
            + channel(self.g) * fx::ratio(7152, 10_000)
            + channel(self.b) * fx::ratio(722, 10_000)
    }

    /// The contrast ratio between two opaque colours, from 1 (none) to
    /// 21: the lighter luminance plus 0.05 over the darker plus 0.05.
    #[must_use]
    pub fn contrast(self, other: Self) -> Fixed {
        let a = self.luminance() + fx::ratio(5, 100);
        let b = other.luminance() + fx::ratio(5, 100);
        fx::div(a.max(b), a.min(b))
    }
}

/// One dimension of a box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Length {
    /// From content, or from the container's stretching.
    #[default]
    Auto,
    /// Logical pixels.
    Px(Fixed),
    /// Hundredths of the parent's content box on the same axis; `Auto`
    /// when that size is not known yet.
    Percent(Fixed),
}

/// `Length::Px` from a whole number of logical pixels.
#[must_use]
pub const fn px(value: i32) -> Length {
    Length::Px(f(value))
}

/// `Length::Percent` from a whole percentage.
#[must_use]
pub const fn pct(value: i32) -> Length {
    Length::Percent(f(value))
}

impl Length {
    /// The pixel value against `parent`, when it can be known.
    #[must_use]
    pub fn resolve(self, parent: Option<Fixed>) -> Option<Fixed> {
        match self {
            Self::Auto => None,
            Self::Px(value) => Some(value),
            Self::Percent(percent) => parent.map(|size| size * percent / f(100)),
        }
    }
}

/// Corner radii in logical pixels, clockwise from the top-left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Corners {
    /// Top-left radius.
    pub top_left: Fixed,
    /// Top-right radius.
    pub top_right: Fixed,
    /// Bottom-right radius.
    pub bottom_right: Fixed,
    /// Bottom-left radius.
    pub bottom_left: Fixed,
}

impl Corners {
    /// Square corners.
    pub const ZERO: Self = Self::all(Fixed::ZERO);
    /// A radius large enough that any box becomes a pill or a circle.
    pub const FULL: Self = Self::all(f(10_000));

    /// The same radius on every corner.
    #[must_use]
    pub const fn all(radius: Fixed) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// Rounded top corners over a square bottom: a head band.
    #[must_use]
    pub const fn top(radius: Fixed) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: Fixed::ZERO,
            bottom_left: Fixed::ZERO,
        }
    }

    /// Whether every corner is square.
    #[must_use]
    pub fn is_zero(self) -> bool {
        self == Self::ZERO
    }

    /// Each radius scaled by `factor`.
    #[must_use]
    pub fn scaled(self, factor: Fixed) -> Self {
        Self {
            top_left: self.top_left * factor,
            top_right: self.top_right * factor,
            bottom_right: self.bottom_right * factor,
            bottom_left: self.bottom_left * factor,
        }
    }

    pub(crate) fn lerp(self, to: Self, t: Fixed) -> Self {
        Self {
            top_left: fx::lerp(self.top_left, to.top_left, t),
            top_right: fx::lerp(self.top_right, to.top_right, t),
            bottom_right: fx::lerp(self.bottom_right, to.bottom_right, t),
            bottom_left: fx::lerp(self.bottom_left, to.bottom_left, t),
        }
    }
}

/// What fills a plate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fill {
    /// Nothing is drawn.
    #[default]
    None,
    /// One colour.
    Solid(Color),
    /// A two-stop linear gradient. `angle` zero runs top to bottom,
    /// a quarter turn runs left to right.
    Linear {
        /// Colour at the start of the axis.
        from: Color,
        /// Colour at the end of the axis.
        to: Color,
        /// Direction of the axis.
        angle: Angle,
    },
}

impl Fill {
    /// A top-to-bottom gradient.
    #[must_use]
    pub const fn vertical(top: Color, bottom: Color) -> Self {
        Self::Linear {
            from: top,
            to: bottom,
            angle: Angle::ZERO,
        }
    }

    /// A left-to-right gradient.
    #[must_use]
    pub const fn horizontal(left: Color, right: Color) -> Self {
        Self::Linear {
            from: left,
            to: right,
            angle: Angle::QUARTER,
        }
    }

    /// Whether anything would be drawn.
    #[must_use]
    pub fn is_visible(self) -> bool {
        match self {
            Self::None => false,
            Self::Solid(color) => color.a != 0,
            Self::Linear { from, to, .. } => from.a != 0 || to.a != 0,
        }
    }

    /// The two stops and angle this fill amounts to.
    fn stops(self) -> (Color, Color, Angle) {
        match self {
            Self::None => (Color::TRANSPARENT, Color::TRANSPARENT, Angle::ZERO),
            Self::Solid(color) => (color, color, Angle::ZERO),
            Self::Linear { from, to, angle } => (from, to, angle),
        }
    }

    pub(crate) fn lerp(self, to: Self, t: Fixed) -> Self {
        if self == to {
            return to;
        }
        if let (Self::Solid(a), Self::Solid(b)) = (self, to) {
            return Self::Solid(a.lerp(b, t));
        }
        let (a_from, a_to, a_angle) = self.stops();
        let (b_from, b_to, b_angle) = to.stops();
        // A solid or absent side borrows the gradient side's axis so the
        // blend does not spin.
        let angle = match (self, to) {
            (Self::Linear { .. }, Self::Linear { .. }) => {
                if t < fx::ratio(1, 2) {
                    a_angle
                } else {
                    b_angle
                }
            }
            (Self::Linear { .. }, _) => a_angle,
            _ => b_angle,
        };
        Self::Linear {
            from: a_from.lerp(b_from, t),
            to: a_to.lerp(b_to, t),
            angle,
        }
    }
}

/// A plate's outline, drawn inside its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Border {
    /// Stroke width in logical pixels; zero draws nothing.
    pub width: Fixed,
    /// Stroke colour.
    pub color: Color,
}

/// A soft shadow behind a plate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shadow {
    /// Horizontal offset, logical pixels.
    pub dx: Fixed,
    /// Vertical offset, logical pixels (positive is down).
    pub dy: Fixed,
    /// Blur radius: how far the edge falls off.
    pub blur: Fixed,
    /// How far the shadow's box grows past the plate before blurring.
    pub spread: Fixed,
    /// Shadow colour; transparent draws nothing.
    pub color: Color,
}

impl Shadow {
    /// A downward drop shadow.
    #[must_use]
    pub const fn drop(dy: i32, blur: i32, color: Color) -> Self {
        Self {
            dx: Fixed::ZERO,
            dy: f(dy),
            blur: f(blur),
            spread: Fixed::ZERO,
            color,
        }
    }

    /// A glow: no offset, spread and blur outward.
    #[must_use]
    pub const fn glow(blur: i32, color: Color) -> Self {
        Self {
            dx: Fixed::ZERO,
            dy: Fixed::ZERO,
            blur: f(blur),
            spread: Fixed::ZERO,
            color,
        }
    }

    pub(crate) fn lerp(self, to: Self, t: Fixed) -> Self {
        Self {
            dx: fx::lerp(self.dx, to.dx, t),
            dy: fx::lerp(self.dy, to.dy, t),
            blur: fx::lerp(self.blur, to.blur, t),
            spread: fx::lerp(self.spread, to.spread, t),
            color: self.color.lerp(to.color, t),
        }
    }
}

/// A two-dimensional transform applied about an element's pivot at
/// draw time. It moves the picture, never the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transform2 {
    /// Translation in logical pixels.
    pub translate: (Fixed, Fixed),
    /// Scale factors on x and y.
    pub scale: (Fixed, Fixed),
    /// Rotation, clockwise on screen.
    pub rotate: Angle,
    /// The point the scale and rotation hold still, as fractions of
    /// the element's box.
    pub origin: (Fixed, Fixed),
}

impl Default for Transform2 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2 {
    /// No movement at all.
    pub const IDENTITY: Self = Self {
        translate: (Fixed::ZERO, Fixed::ZERO),
        scale: (Fixed::ONE, Fixed::ONE),
        rotate: Angle::ZERO,
        origin: (Fixed::from_ratio(1, 2), Fixed::from_ratio(1, 2)),
    };

    /// Whether this is the identity.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.translate == (Fixed::ZERO, Fixed::ZERO)
            && self.scale == (Fixed::ONE, Fixed::ONE)
            && self.rotate == Angle::ZERO
    }

    pub(crate) fn lerp(self, to: Self, t: Fixed) -> Self {
        // The rotation takes the short way round: the signed difference
        // of the two turn fractions, scaled.
        let delta = i64::from((to.rotate - self.rotate).to_bits().cast_signed());
        let step = (delta * t.to_bits()) >> 16;
        let rotate = self.rotate
            + Angle::from_bits(u32::try_from(step.rem_euclid(1 << 32)).unwrap_or_default());
        Self {
            translate: (
                fx::lerp(self.translate.0, to.translate.0, t),
                fx::lerp(self.translate.1, to.translate.1, t),
            ),
            scale: (
                fx::lerp(self.scale.0, to.scale.0, t),
                fx::lerp(self.scale.1, to.scale.1, t),
            ),
            rotate,
            origin: to.origin,
        }
    }

    /// The affine matrix `[a, b, c, d, tx, ty]` mapping a point `(x, y)`
    /// to `(a*x + c*y + tx, b*x + d*y + ty)`, for a box at `rect`.
    #[must_use]
    pub fn matrix(&self, rect: Rect) -> [Fixed; 6] {
        let (sin, cos) = self.rotate.sin_cos();
        let a = cos * self.scale.0;
        let b = sin * self.scale.0;
        let c = -sin * self.scale.1;
        let d = cos * self.scale.1;
        let ox = rect.x + rect.width * self.origin.0;
        let oy = rect.y + rect.height * self.origin.1;
        let tx = ox + self.translate.0 - (a * ox + c * oy);
        let ty = oy + self.translate.1 - (b * ox + d * oy);
        [a, b, c, d, tx, ty]
    }
}

/// A texture the renderer knows by number. Zero is the built-in white
/// texel, so a tinted image with no texture is a flat shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageId(pub u32);

impl ImageId {
    /// The built-in white texel.
    pub const WHITE: Self = Self(0);
}

/// How much of an image is drawn: the fill used by bars and cooldowns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFill {
    /// All of it.
    #[default]
    Full,
    /// A horizontal fraction, growing from the left or the right.
    Horizontal {
        /// Fraction shown, `[0, 1]`.
        amount: Fixed,
        /// Whether the shown part hugs the right edge.
        from_right: bool,
    },
    /// A vertical fraction, growing from the bottom or the top.
    Vertical {
        /// Fraction shown, `[0, 1]`.
        amount: Fixed,
        /// Whether the shown part hugs the top edge.
        from_top: bool,
    },
    /// An angular sweep about the centre: a cooldown clock.
    Radial {
        /// Fraction of the full turn shown, `[0, 1]`.
        amount: Fixed,
        /// Where the sweep starts; zero is straight up.
        start: Angle,
        /// Whether the sweep runs clockwise.
        clockwise: bool,
    },
}

/// The outline an image is cut to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageMask {
    /// The element's own rounded box.
    #[default]
    Box,
    /// The largest ellipse inside the box: portraits and discs.
    Ellipse,
    /// A ring of the given thickness inside that ellipse: radial bars.
    Ring(Fixed),
}

/// An image shown by an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    /// Which texture.
    pub id: ImageId,
    /// The texture's natural size in logical pixels: the element's
    /// content size when its lengths are `Auto`.
    pub size: (Fixed, Fixed),
    /// The sub-rectangle sampled, in texels: x, y, width, height. All
    /// zero samples the whole texture.
    pub source: [Fixed; 4],
    /// Nine-slice borders in texels; when set, corners keep their size
    /// and the edges and centre stretch.
    pub slice: Option<Edges>,
    /// Multiplied into every sampled texel.
    pub tint: Color,
    /// How much of the image is drawn.
    pub fill: ImageFill,
    /// The outline the image is cut to.
    pub mask: ImageMask,
}

impl Image {
    /// The whole of texture `id` at its natural `width` by `height`.
    #[must_use]
    pub const fn new(id: ImageId, width: i32, height: i32) -> Self {
        Self {
            id,
            size: (f(width), f(height)),
            source: [Fixed::ZERO; 4],
            slice: None,
            tint: Color::WHITE,
            fill: ImageFill::Full,
            mask: ImageMask::Box,
        }
    }

    /// A flat shape: the white texel tinted `color`.
    #[must_use]
    pub const fn solid(color: Color) -> Self {
        Self {
            tint: color,
            ..Self::new(ImageId::WHITE, 0, 0)
        }
    }

    /// The same image, nine-sliced by `borders` texels.
    #[must_use]
    pub const fn sliced(mut self, borders: Edges) -> Self {
        self.slice = Some(borders);
        self
    }

    /// The same image with a tint.
    #[must_use]
    pub const fn tinted(mut self, tint: Color) -> Self {
        self.tint = tint;
        self
    }

    /// The same image with a fill amount.
    #[must_use]
    pub const fn filled(mut self, fill: ImageFill) -> Self {
        self.fill = fill;
        self
    }

    /// The same image with a mask.
    #[must_use]
    pub const fn masked(mut self, mask: ImageMask) -> Self {
        self.mask = mask;
        self
    }
}

impl Edges {
    /// No space on any side.
    pub const ZERO: Self = Self {
        left: Fixed::ZERO,
        right: Fixed::ZERO,
        top: Fixed::ZERO,
        bottom: Fixed::ZERO,
    };

    /// `horizontal` on the left and right, `vertical` on the top and
    /// bottom.
    #[must_use]
    pub const fn symmetric(horizontal: Fixed, vertical: Fixed) -> Self {
        Self {
            left: horizontal,
            right: horizontal,
            top: vertical,
            bottom: vertical,
        }
    }

    /// Whole pixels: left, top, right, bottom.
    #[must_use]
    pub const fn px(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left: f(left),
            right: f(right),
            top: f(top),
            bottom: f(bottom),
        }
    }

    /// Left plus right.
    #[must_use]
    pub fn horizontal(&self) -> Fixed {
        self.left + self.right
    }

    /// Top plus bottom.
    #[must_use]
    pub fn vertical(&self) -> Fixed {
        self.top + self.bottom
    }
}

impl Rect {
    /// A rectangle from its corner and size.
    #[must_use]
    pub const fn new(x: Fixed, y: Fixed, width: Fixed, height: Fixed) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The right edge.
    #[must_use]
    pub fn right(&self) -> Fixed {
        self.x + self.width
    }

    /// The bottom edge.
    #[must_use]
    pub fn bottom(&self) -> Fixed {
        self.y + self.height
    }

    /// The centre point.
    #[must_use]
    pub fn center(&self) -> (Fixed, Fixed) {
        (self.x + self.width / f(2), self.y + self.height / f(2))
    }

    /// Whether the point is inside; the right and bottom edges are
    /// outside, so neighbours never share a point.
    #[must_use]
    pub fn contains_point(&self, x: Fixed, y: Fixed) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// The overlap of two rectangles; zero-sized when they miss.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Self {
            x,
            y,
            width: (right - x).max(Fixed::ZERO),
            height: (bottom - y).max(Fixed::ZERO),
        }
    }

    /// This rectangle shrunk by `edges` on each side.
    #[must_use]
    pub fn inset(&self, edges: Edges) -> Self {
        Self {
            x: self.x + edges.left,
            y: self.y + edges.top,
            width: (self.width - edges.left - edges.right).max(Fixed::ZERO),
            height: (self.height - edges.top - edges.bottom).max(Fixed::ZERO),
        }
    }

    /// This rectangle moved by an offset.
    #[must_use]
    pub fn translated(&self, dx: Fixed, dy: Fixed) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..*self
        }
    }

    /// Position and size multiplied by `factor`.
    #[must_use]
    pub fn scaled(&self, factor: Fixed) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            width: self.width * factor,
            height: self.height * factor,
        }
    }
}
