//! The parameters of every effect, as plain data.
//!
//! Each effect is its own struct with an `enabled` switch and defaults a
//! game could ship; [`PostSettings`] is one of each. Nothing here touches
//! the GPU: a settings value is compared, copied and interpolated freely
//! and handed to the stack once a frame.
//!
//! Conventions: colours are linear RGB; lengths "in pixels" are pixels of
//! a 1080-line picture and scale with the output height, so a look does
//! not change with resolution; distances are metres along the view.

/// Every effect of the chain, each switched and tuned on its own.
///
/// The default is the plain picture: filmic tone mapping and dithering
/// on, everything else off.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PostSettings {
    /// Scene brightness: a fixed exposure or one that adapts.
    pub exposure: Exposure,
    /// Glow around bright light.
    pub bloom: Bloom,
    /// Bright light drawn out along a screen direction.
    pub streaks: LightStreaks,
    /// The curve from scene light to display colour, and the authored LUT.
    pub tonemap: Tonemap,
    /// White balance and colour grading.
    pub grading: ColorGrading,
    /// Darkened picture edges.
    pub vignette: Vignette,
    /// Film grain.
    pub grain: FilmGrain,
    /// Noise that hides banding in the 8-bit output.
    pub dither: Dither,
    /// Colour fringes toward the picture edges.
    pub chromatic_aberration: ChromaticAberration,
    /// Barrel or pincushion bending of the picture.
    pub lens_distortion: LensDistortion,
    /// Fast approximate anti-aliasing.
    pub fxaa: Fxaa,
    /// Contrast-adaptive sharpening.
    pub sharpen: Sharpen,
    /// Ambient occlusion from depth.
    pub ambient_occlusion: AmbientOcclusion,
    /// Ink lines along depth and normal discontinuities.
    pub outline: Outline,
    /// Distance and height fog applied from depth.
    pub fog: Fog,
    /// Radial blur and speed lines.
    pub radial_blur: RadialBlur,
    /// Pixelation, colour quantisation and print-style patterns.
    pub stylise: Stylise,
    /// A full-screen fade toward a colour.
    pub fade: ScreenFade,
    /// A full-screen additive flash.
    pub flash: ScreenFlash,
    /// Colour-vision deficiency correction or simulation.
    pub color_blind: ColorBlind,
    /// Depth of field.
    pub depth_of_field: DepthOfField,
    /// Camera motion blur.
    pub motion_blur: MotionBlur,
    /// Show one of the chain's inputs or intermediates instead of the
    /// finished picture.
    pub debug_view: DebugView,
}

/// What the chain shows in place of the finished picture, for tuning an
/// effect or checking what the renderer hands over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugView {
    /// The finished picture.
    #[default]
    Off,
    /// Scene depth as distance: white at the camera, darkening with
    /// distance, sky black. Needs a bound depth image.
    Depth,
    /// The ambient occlusion term alone, white where nothing is
    /// occluded. Needs the effect on and a bound depth image.
    AmbientOcclusion,
    /// What bloom and light streaks add, without the scene under it.
    Glow,
}

/// How exposure is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExposureMode {
    /// A fixed exposure: [`Exposure::ev`] stops.
    #[default]
    Manual,
    /// Exposure follows the scene's average luminance over time.
    Automatic,
}

/// Which part of the picture automatic exposure measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Metering {
    /// The whole picture, evenly.
    #[default]
    Average,
    /// The whole picture, the centre counting most.
    CenterWeighted,
}

/// Scene brightness.
///
/// Exposure is a multiplier of `2^stops` applied to scene light before
/// bloom and tone mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exposure {
    /// Fixed or adaptive.
    pub mode: ExposureMode,
    /// Manual exposure in stops; `0` leaves the scene as rendered.
    pub ev: f32,
    /// Automatic: stops added to the metered exposure.
    pub compensation: f32,
    /// Automatic: the lowest exposure it may choose, in stops.
    pub min_ev: f32,
    /// Automatic: the highest exposure it may choose, in stops.
    pub max_ev: f32,
    /// Automatic: adaptation rate when the scene gets brighter, per second.
    pub speed_to_light: f32,
    /// Automatic: adaptation rate when the scene gets darker, per second.
    pub speed_to_dark: f32,
    /// Automatic: what is measured.
    pub metering: Metering,
}

impl Default for Exposure {
    fn default() -> Self {
        Self {
            mode: ExposureMode::Manual,
            ev: 0.0,
            compensation: 0.0,
            min_ev: -6.0,
            max_ev: 6.0,
            speed_to_light: 3.0,
            speed_to_dark: 1.0,
            metering: Metering::Average,
        }
    }
}

/// Glow around bright light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bloom {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Exposed scene brightness above which light blooms.
    pub threshold: f32,
    /// Softness of the threshold, `0` (hard) to `1`.
    pub knee: f32,
    /// How much of the glow is added to the picture.
    pub intensity: f32,
    /// How far the glow spreads, `0` (tight) to `1` (wide).
    pub scatter: f32,
    /// Colour of the glow.
    pub tint: [f32; 3],
    /// Brightness ceiling applied before blurring; tames single-pixel sparkles.
    pub clamp: f32,
    /// Levels of the blur pyramid, `2..=7`, for a 1080-line picture.
    /// More levels spread wider. The scene gets one level more for each
    /// doubling of its height (up to nine) and one fewer for each
    /// halving, so the glow reaches the same share of the picture at any
    /// resolution; between doublings the coarsest level fades in, so a
    /// height that changes (dynamic resolution) never pops the glow.
    pub levels: u32,
    /// Strength of the lens-dirt mask, when one is set on the stack.
    pub dirt_intensity: f32,
}

impl Default for Bloom {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: 1.0,
            knee: 0.5,
            intensity: 0.35,
            scatter: 0.7,
            tint: [1.0; 3],
            clamp: 64.0,
            levels: 6,
            dirt_intensity: 0.0,
        }
    }
}

/// Bright light drawn out along one screen direction: the horizontal
/// flare of an anamorphic lens, or lamps smeared down a wet road.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightStreaks {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Exposed scene brightness above which light streaks.
    pub threshold: f32,
    /// How much of the streaks is added to the picture.
    pub intensity: f32,
    /// Streak length in pixels.
    pub length: f32,
    /// Screen direction the light is drawn out along: `x` right, `y`
    /// down. Need not be unit length.
    pub direction: [f32; 2],
    /// `true` streaks both ways along the direction, as a lens does;
    /// `false` only forward, as a reflection stretching toward the viewer
    /// does.
    pub both_ways: bool,
    /// Colour of the streaks.
    pub tint: [f32; 3],
}

impl Default for LightStreaks {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: 1.5,
            intensity: 0.5,
            length: 240.0,
            direction: [1.0, 0.0],
            both_ways: true,
            tint: [0.7, 0.85, 1.0],
        }
    }
}

/// The curve that maps scene light to display colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TonemapOperator {
    /// No curve: values are clamped.
    None,
    /// Reinhard with a white point.
    Reinhard,
    /// The filmic curve with a long shoulder and a toe.
    Hable,
    /// The fitted filmic reference curve: contrasty, highlights desaturate.
    #[default]
    Aces,
    /// A soft sigmoid in desaturating primaries: bright colours go to
    /// white without shifting hue.
    AgX,
    /// Leaves colours below the shoulder exactly as authored.
    Neutral,
}

/// What an authored LUT is indexed by.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum LutSpace {
    /// Display-encoded colour after tone mapping: a look applied on top
    /// of the operator.
    #[default]
    Display,
    /// Scene light as stops around middle grey (`0.18`), `min_ev` at the
    /// LUT's first entry and `max_ev` at its last. Such a LUT holds its
    /// own tone curve and replaces the operator.
    SceneLog2 {
        /// Stops below middle grey at the LUT's first entry (negative).
        min_ev: f32,
        /// Stops above middle grey at the LUT's last entry.
        max_ev: f32,
    },
}

/// Tone mapping and the authored look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tonemap {
    /// The curve.
    pub operator: TonemapOperator,
    /// Scene brightness mapped to display white, for the operators that
    /// take one (Reinhard, Hable).
    pub white_point: f32,
    /// How an authored LUT set on the stack is indexed.
    pub lut_space: LutSpace,
    /// Blend toward the LUT's result, `0..=1`. Ignored without a LUT.
    pub lut_contribution: f32,
}

impl Default for Tonemap {
    fn default() -> Self {
        Self {
            operator: TonemapOperator::Aces,
            white_point: 4.0,
            lut_space: LutSpace::Display,
            lut_contribution: 1.0,
        }
    }
}

/// White balance and colour grading, applied to scene light before tone
/// mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorGrading {
    /// Whether grading runs.
    pub enabled: bool,
    /// Extra exposure in stops, applied after bloom.
    pub post_exposure: f32,
    /// White balance, cool (`-1`) to warm (`1`): corrects for a light 110
    /// mireds per unit bluer (warming) or redder (cooling) than 6504 K on
    /// the black-body locus. NaN is neutral.
    pub temperature: f32,
    /// White balance, green (`-1`) to magenta (`1`): corrects for a light
    /// greener or more magenta than the locus by 0.05 in `y` per unit.
    pub tint: f32,
    /// A colour multiplied into the picture.
    pub color_filter: [f32; 3],
    /// Contrast around middle grey; `1` is neutral.
    pub contrast: f32,
    /// Saturation; `1` is neutral, `0` is monochrome.
    pub saturation: f32,
    /// Hue rotation in radians.
    pub hue_shift: f32,
    /// Offset added per channel; lifts or tints the shadows.
    pub lift: [f32; 3],
    /// Power per channel; bends the midtones. `1` is neutral.
    pub gamma: [f32; 3],
    /// Multiplier per channel; scales the highlights. `1` is neutral.
    pub gain: [f32; 3],
    /// Colour pushed into the shadows; mid grey (`0.5`) is neutral.
    pub split_shadows: [f32; 3],
    /// Colour pushed into the highlights; mid grey (`0.5`) is neutral.
    pub split_highlights: [f32; 3],
    /// Where shadows end and highlights begin, `-1..=1`.
    pub split_balance: f32,
    /// How much of each input channel makes the output red.
    pub mixer_red: [f32; 3],
    /// How much of each input channel makes the output green.
    pub mixer_green: [f32; 3],
    /// How much of each input channel makes the output blue.
    pub mixer_blue: [f32; 3],
    /// Colour isolation: how far every hue but the accent is drained to
    /// grey, `0` (off) to `1` (only the accent keeps its colour).
    pub accent_isolation: f32,
    /// The hue kept, as a fraction of a turn: `0` red, `1/3` green,
    /// `2/3` blue.
    pub accent_hue: f32,
    /// Half-width of the kept band of hues, as a fraction of a turn.
    pub accent_range: f32,
}

impl Default for ColorGrading {
    fn default() -> Self {
        Self {
            enabled: false,
            post_exposure: 0.0,
            temperature: 0.0,
            tint: 0.0,
            color_filter: [1.0; 3],
            contrast: 1.0,
            saturation: 1.0,
            hue_shift: 0.0,
            lift: [0.0; 3],
            gamma: [1.0; 3],
            gain: [1.0; 3],
            split_shadows: [0.5; 3],
            split_highlights: [0.5; 3],
            split_balance: 0.0,
            mixer_red: [1.0, 0.0, 0.0],
            mixer_green: [0.0, 1.0, 0.0],
            mixer_blue: [0.0, 0.0, 1.0],
            accent_isolation: 0.0,
            accent_hue: 0.0,
            accent_range: 0.06,
        }
    }
}

/// Darkened picture edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vignette {
    /// Whether the effect runs.
    pub enabled: bool,
    /// How far the darkening reaches in, `0..=1`.
    pub intensity: f32,
    /// Softness of the falloff, `0.01..=1`.
    pub smoothness: f32,
    /// `1` is a circle, `0` follows the picture's shape.
    pub roundness: f32,
    /// Colour the edges fade to.
    pub color: [f32; 3],
    /// Centre in picture coordinates, `(0.5, 0.5)` being the middle.
    pub center: [f32; 2],
}

impl Default for Vignette {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.25,
            smoothness: 0.4,
            roundness: 1.0,
            color: [0.0; 3],
            center: [0.5; 2],
        }
    }
}

/// Film grain, laid over the finished picture after anti-aliasing and
/// sharpening (and before stylise quantises, when stylise is on).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilmGrain {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Strength, `0..=1`.
    pub intensity: f32,
    /// Grain size in pixels.
    pub size: f32,
    /// How much bright areas are spared, `0` (even) to `1`.
    pub luminance_response: f32,
}

impl Default for FilmGrain {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.2,
            size: 1.5,
            luminance_response: 0.8,
        }
    }
}

/// Noise of one output step (of an 8- or 10-bit target) that hides
/// banding in smooth gradients. Added once, by the last pass, to a
/// picture nothing quantised before; it fades out within a step of black
/// and of white, so black stays black.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dither {
    /// Whether the output is dithered.
    pub enabled: bool,
}

impl Default for Dither {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Colour fringes that grow toward the picture edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaticAberration {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Strength, `0..=1`.
    pub intensity: f32,
}

impl Default for ChromaticAberration {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.25,
        }
    }
}

/// Bending of the picture as a wide or long lens bends it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensDistortion {
    /// Whether the effect runs.
    pub enabled: bool,
    /// `0..=1` bulges the picture outward (barrel), `-1..=0` pinches it
    /// (pincushion). The picture is scaled so it always fills the frame.
    pub intensity: f32,
}

impl Default for LensDistortion {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.3,
        }
    }
}

/// Fast approximate anti-aliasing (the 3.11 quality algorithm).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fxaa {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Sub-pixel softening, `0` (off) to `1` (soft).
    pub subpixel: f32,
    /// Local contrast needed to treat a pixel as an edge; lower is more
    /// thorough and slower.
    pub edge_threshold: f32,
    /// Darkness below which edges are ignored.
    pub edge_threshold_min: f32,
}

impl Default for Fxaa {
    fn default() -> Self {
        Self {
            enabled: false,
            subpixel: 0.75,
            edge_threshold: 0.166,
            edge_threshold_min: 0.0833,
        }
    }
}

/// Contrast-adaptive sharpening: sharpens soft detail, leaves hard edges
/// alone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sharpen {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Strength, `0..=1`.
    pub strength: f32,
}

impl Default for Sharpen {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 0.5,
        }
    }
}

/// Ambient occlusion computed from depth at half resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmbientOcclusion {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Reach of the occlusion in metres.
    pub radius: f32,
    /// Strength of the darkening.
    pub intensity: f32,
    /// Distance in metres below which nearby geometry is ignored;
    /// prevents self-shadowing on flat surfaces.
    pub bias: f32,
    /// Contrast of the result; higher darkens creases more sharply.
    pub power: f32,
    /// Depth taps per pixel, `4..=32`.
    pub samples: u32,
    /// How strictly the blur stops at depth edges.
    pub blur_sharpness: f32,
    /// Distance in metres at which the effect starts to fade out.
    pub fade_start: f32,
    /// Distance in metres at which the effect is gone.
    pub fade_end: f32,
    /// Colour of fully occluded areas.
    pub color: [f32; 3],
}

impl Default for AmbientOcclusion {
    fn default() -> Self {
        Self {
            enabled: false,
            radius: 0.6,
            intensity: 1.0,
            bias: 0.03,
            power: 1.5,
            samples: 12,
            blur_sharpness: 8.0,
            fade_start: 60.0,
            fade_end: 100.0,
            color: [0.0; 3],
        }
    }
}

/// Ink lines along depth and normal discontinuities.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Line colour.
    pub color: [f32; 3],
    /// Line opacity, `0..=1`.
    pub opacity: f32,
    /// Line thickness in pixels. A line is never thinner than two pixels
    /// of the scene image.
    pub thickness: f32,
    /// Relative depth discontinuity that draws a line; lower finds more.
    pub depth_threshold: f32,
    /// Change of surface direction that draws a line, `0..=1`; lower
    /// finds more creases.
    pub normal_threshold: f32,
    /// Softness of both thresholds, `0` (hard) to `1`.
    pub softness: f32,
    /// Distance in metres at which lines start to fade out.
    pub fade_start: f32,
    /// Distance in metres at which lines are gone.
    pub fade_end: f32,
}

impl Default for Outline {
    fn default() -> Self {
        Self {
            enabled: false,
            color: [0.02, 0.02, 0.03],
            opacity: 1.0,
            thickness: 1.5,
            depth_threshold: 0.08,
            normal_threshold: 0.4,
            softness: 0.5,
            fade_start: 40.0,
            fade_end: 120.0,
        }
    }
}

/// How fog thickens with distance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FogMode {
    /// From nothing at `start` to full at `end`.
    Linear,
    /// `1 - exp(-density * distance)`.
    #[default]
    Exponential,
    /// `1 - exp(-(density * distance)^2)`: clear nearby, a wall far off.
    ExponentialSquared,
}

/// Fog applied from depth: by distance, and optionally pooling below a
/// height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fog {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Fog colour.
    pub color: [f32; 3],
    /// Distance falloff.
    pub mode: FogMode,
    /// Density per metre for the exponential modes.
    pub density: f32,
    /// Distance in metres where linear fog begins; the exponential modes
    /// measure from here too.
    pub start: f32,
    /// Distance in metres where linear fog is complete.
    pub end: f32,
    /// The most the fog may cover, `0..=1`.
    pub max_opacity: f32,
    /// Density per metre of the height layer at `height_base`; `0`
    /// switches the layer off.
    pub height_density: f32,
    /// World height (Y) at which the height layer has `height_density`.
    pub height_base: f32,
    /// How fast the height layer thins with altitude, per metre.
    pub height_falloff: f32,
    /// How much of the fog the sky receives, `0` (none) to `1`.
    pub sky_amount: f32,
    /// How far the fog takes on `scatter_color` when looking toward the
    /// light, `0` (off) to `1`.
    pub scatter_amount: f32,
    /// Fog colour looking straight toward the light: a low sun glowing
    /// through mist.
    pub scatter_color: [f32; 3],
    /// World direction the light travels (a noon sun is `(0, -1, 0)`).
    pub scatter_direction: [f32; 3],
    /// Tightness of the glow around the light's direction; higher is
    /// narrower.
    pub scatter_exponent: f32,
}

impl Default for Fog {
    fn default() -> Self {
        Self {
            enabled: false,
            color: [0.5, 0.6, 0.7],
            mode: FogMode::Exponential,
            density: 0.02,
            start: 0.0,
            end: 300.0,
            max_opacity: 1.0,
            height_density: 0.0,
            height_base: 0.0,
            height_falloff: 0.2,
            sky_amount: 0.0,
            scatter_amount: 0.0,
            scatter_color: [1.0, 0.85, 0.6],
            scatter_direction: [0.0, -1.0, 0.0],
            scatter_exponent: 8.0,
        }
    }
}

/// Blur streaming away from a point, and the speed lines drawn over it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadialBlur {
    /// Whether the effect runs.
    pub enabled: bool,
    /// The point the blur streams from, in picture coordinates.
    pub center: [f32; 2],
    /// Blur length as a fraction of the distance to the centre.
    pub strength: f32,
    /// Taps along the blur, `2..=32`.
    pub samples: u32,
    /// Radius around the centre left sharp, in picture heights.
    pub inner_radius: f32,
    /// Opacity of the speed lines; `0` draws none.
    pub line_intensity: f32,
    /// How many line slots ring the centre.
    pub line_density: f32,
    /// Line colour, as seen on screen.
    pub line_color: [f32; 3],
    /// Radius in picture heights at which lines begin.
    pub line_start: f32,
    /// How many times a second the lines reshuffle.
    pub line_rate: f32,
}

impl Default for RadialBlur {
    fn default() -> Self {
        Self {
            enabled: false,
            center: [0.5; 2],
            strength: 0.15,
            samples: 12,
            inner_radius: 0.1,
            line_intensity: 0.0,
            line_density: 90.0,
            line_color: [1.0; 3],
            line_start: 0.35,
            line_rate: 24.0,
        }
    }
}

/// The most colours a [`Palette`] holds.
pub const MAX_PALETTE_COLORS: usize = 32;

/// A fixed list of colours the picture is reduced to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub(crate) colors: [[f32; 3]; MAX_PALETTE_COLORS],
    len: usize,
}

impl Palette {
    /// A palette with no colours, which switches palette mapping off.
    pub const EMPTY: Self = Self {
        colors: [[0.0; 3]; MAX_PALETTE_COLORS],
        len: 0,
    };

    /// A palette of `colors` (linear RGB). Entries past
    /// [`MAX_PALETTE_COLORS`] are ignored.
    #[must_use]
    pub fn new(colors: &[[f32; 3]]) -> Self {
        let mut palette = Self::EMPTY;
        for (slot, color) in palette.colors.iter_mut().zip(colors) {
            *slot = *color;
        }
        palette.len = colors.len().min(MAX_PALETTE_COLORS);
        palette
    }

    /// The colours, in order.
    #[must_use]
    pub fn colors(&self) -> &[[f32; 3]] {
        &self.colors[..self.len]
    }

    /// Whether the palette has no colours.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// How a [`Palette`] is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteMode {
    /// Each pixel becomes the palette colour nearest to it.
    #[default]
    Nearest,
    /// Brightness indexes the palette as a smooth gradient, first entry
    /// darkest.
    LuminanceRamp,
    /// Brightness picks one palette entry, with no blending.
    LuminanceSteps,
}

/// Pixelation, colour quantisation and print-style patterns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stylise {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Size of one picture block in pixels; `1` keeps full resolution.
    /// Rounded to whole output pixels, so every block is the same size.
    /// A block of up to 8 pixels shows a mean over every pixel under it
    /// (each counted equally when the size is even); a larger one the
    /// mean of a 4x4 grid of filtered taps spread over it, an estimate.
    pub pixel_size: f32,
    /// Ordered-dither strength applied before quantisation, `0..=1`.
    pub dither: f32,
    /// Colour levels per channel, `2..`; `0` leaves channels continuous.
    pub levels: u32,
    /// Colours the picture is reduced to; empty for none.
    pub palette: Palette,
    /// How the palette is applied.
    pub palette_mode: PaletteMode,
    /// Darkening of alternate lines, `0..=1`.
    pub scanlines: f32,
    /// Strength of the halftone dot screen, `0..=1`.
    pub halftone: f32,
    /// Halftone cell size in pixels.
    pub halftone_size: f32,
}

impl Default for Stylise {
    fn default() -> Self {
        Self {
            enabled: false,
            pixel_size: 4.0,
            dither: 0.5,
            levels: 0,
            palette: Palette::EMPTY,
            palette_mode: PaletteMode::Nearest,
            scanlines: 0.0,
            halftone: 0.0,
            halftone_size: 6.0,
        }
    }
}

/// A fade of the whole picture toward a colour. An `amount` of `0` costs
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenFade {
    /// The colour faded to.
    pub color: [f32; 3],
    /// `0` shows the picture, `1` shows only the colour.
    pub amount: f32,
}

impl Default for ScreenFade {
    fn default() -> Self {
        Self {
            color: [0.0; 3],
            amount: 0.0,
        }
    }
}

/// Light added over the whole picture: a hit flash, a lightning strike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenFlash {
    /// The colour of the light.
    pub color: [f32; 3],
    /// How much is added; `0` is none.
    pub amount: f32,
}

impl Default for ScreenFlash {
    fn default() -> Self {
        Self {
            color: [1.0; 3],
            amount: 0.0,
        }
    }
}

/// A colour-vision deficiency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorBlindMode {
    /// No filter.
    #[default]
    Off,
    /// Missing long-wavelength (red) cones.
    Protanopia,
    /// Missing medium-wavelength (green) cones.
    Deuteranopia,
    /// Missing short-wavelength (blue) cones.
    Tritanopia,
}

/// Colour-vision assistance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorBlind {
    /// The deficiency addressed.
    pub mode: ColorBlindMode,
    /// Strength of the filter, `0..=1`.
    pub strength: f32,
    /// `false` shifts indistinguishable colours apart for a player with
    /// the deficiency; `true` shows what such a player sees, for checking
    /// a design.
    pub simulate: bool,
}

impl Default for ColorBlind {
    fn default() -> Self {
        Self {
            mode: ColorBlindMode::Off,
            strength: 1.0,
            simulate: false,
        }
    }
}

/// What decides how blurred a pixel is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FocusMode {
    /// A thin-lens camera focused at a distance.
    #[default]
    Lens,
    /// A sharp horizontal band across the picture, blurring above and
    /// below it regardless of depth: the miniature look.
    TiltShift {
        /// Vertical position of the sharp band, `0` (top) to `1`.
        center: f32,
        /// Half the height of the sharp band, in picture heights.
        half_width: f32,
    },
}

/// Depth of field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthOfField {
    /// Whether the effect runs.
    pub enabled: bool,
    /// What is in focus.
    pub mode: FocusMode,
    /// Distance in metres to the plane in focus.
    pub focus_distance: f32,
    /// Lens focal length in millimetres; longer blurs more.
    pub focal_length: f32,
    /// Aperture as an f-number; smaller blurs more.
    pub aperture: f32,
    /// Sensor height in millimetres.
    pub sensor_height: f32,
    /// Largest blur radius in pixels.
    pub max_blur: f32,
}

impl Default for DepthOfField {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: FocusMode::Lens,
            focus_distance: 10.0,
            focal_length: 50.0,
            aperture: 2.8,
            sensor_height: 24.0,
            max_blur: 12.0,
        }
    }
}

/// Blur from the camera's own movement between two frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionBlur {
    /// Whether the effect runs.
    pub enabled: bool,
    /// Fraction of the frame the shutter is open, `0..=1`.
    pub shutter: f32,
    /// Taps along the motion, `2..=32`.
    pub samples: u32,
    /// Longest blur in pixels.
    pub max_length: f32,
}

impl Default for MotionBlur {
    fn default() -> Self {
        Self {
            enabled: false,
            shutter: 0.5,
            samples: 10,
            max_length: 48.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_palette_holds_up_to_its_limit_and_the_default_is_empty() {
        let none = Palette::default();
        assert!(none.is_empty());
        assert_eq!(none, Palette::EMPTY);
        let two = Palette::new(&[[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(!two.is_empty());
        assert_eq!(two.colors(), &[[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
        // Colours past the limit are dropped, not wrapped over the first.
        let many: Vec<[f32; 3]> = std::iter::successors(Some(0.0), |red| Some(red + 1.0))
            .take(MAX_PALETTE_COLORS + 5)
            .map(|red| [red, 0.0, 0.0])
            .collect();
        let full = Palette::new(&many);
        assert_eq!(full.colors().len(), MAX_PALETTE_COLORS);
        assert_eq!(full.colors()[0], [0.0, 0.0, 0.0]);
        assert_eq!(full.colors(), &many[..MAX_PALETTE_COLORS]);
    }
}
