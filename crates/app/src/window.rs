//! The window as a game sees it: a few facts and a few requests.

use renew_event::CursorShape;

/// The window's current facts, and the requests a game may make of it.
/// Reached as `ctx.window`.
///
/// A headless or capture run has no operating-system window; the same
/// value then describes a virtual one of the configured size, so layout
/// code runs unchanged in every mode. Requests made of a window that does
/// not exist are remembered and otherwise do nothing.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about a window, not states of one machine"
)]
pub struct Window {
    pub(crate) size: [u32; 2],
    pub(crate) scale: f32,
    pub(crate) focused: bool,
    pub(crate) suspended: bool,
    pub(crate) exists: bool,
    pub(crate) fullscreen: bool,
    pub(crate) cursor_held: bool,
    pub(crate) fullscreen_request: Option<bool>,
    pub(crate) cursor_request: Option<bool>,
    pub(crate) title_request: Option<String>,
    pub(crate) occluded: bool,
    pub(crate) cursor_visible: bool,
    pub(crate) cursor_visible_request: Option<bool>,
    pub(crate) cursor_shape_request: Option<CursorShape>,
}

/// A display scale factor as the platform reported it, if it is usable:
/// finite and above zero. Anything else is ignored where it arrives.
pub(crate) fn sane_scale(scale: f64) -> Option<f32> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a display scale factor is a small number"
    )]
    let scale = scale as f32;
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

impl Window {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            size: [width, height],
            scale: 1.0,
            focused: true,
            suspended: false,
            exists: false,
            fullscreen: false,
            cursor_held: false,
            fullscreen_request: None,
            cursor_request: None,
            title_request: None,
            occluded: false,
            cursor_visible: true,
            cursor_visible_request: None,
            cursor_shape_request: None,
        }
    }

    /// The drawable's size in physical pixels. `[0, 0]` while minimised.
    #[must_use]
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// The size in logical pixels: physical divided by the scale factor.
    /// (The scale factor is always finite and above zero: the framework
    /// refuses any other value at the boundary.)
    #[must_use]
    pub fn logical_size(&self) -> [f32; 2] {
        #[expect(
            clippy::cast_precision_loss,
            reason = "window dimensions are far below 2^24"
        )]
        let size = [
            self.size[0] as f32 / self.scale,
            self.size[1] as f32 / self.scale,
        ];
        size
    }

    /// The display scale factor: physical pixels per logical pixel.
    /// `1.0` without a window.
    #[must_use]
    pub fn scale_factor(&self) -> f32 {
        self.scale
    }

    /// Width over height; `1.0` while there is no area.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        aspect(self.size[0], self.size[1])
    }

    /// Whether the window has keyboard focus (true without a window).
    #[must_use]
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Whether the window has no drawable area right now.
    #[must_use]
    pub fn minimised(&self) -> bool {
        self.size[0] == 0 || self.size[1] == 0
    }

    /// Whether the platform has put the application in the background.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Whether a real operating-system window exists.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.exists
    }

    /// Whether the window fills the screen, as last requested.
    #[must_use]
    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Fill the screen (borderless, on the window's monitor) or go back
    /// to a window. Applied at the end of the frame.
    pub fn set_fullscreen(&mut self, yes: bool) {
        self.fullscreen = yes;
        self.fullscreen_request = Some(yes);
    }

    /// Whether the cursor is held and hidden, as last requested.
    #[must_use]
    pub fn cursor_held(&self) -> bool {
        self.cursor_held
    }

    /// Hold the cursor inside the window and hide it (mouse look), or
    /// let it go. Applied at the end of the frame; focus loss releases
    /// the hold and focus return restores it. A platform may refuse, in
    /// which case pointer motion still arrives while the cursor is over
    /// the window.
    pub fn hold_cursor(&mut self, yes: bool) {
        self.cursor_held = yes;
        self.cursor_request = Some(yes);
    }

    /// Whether the window is completely covered or otherwise not being
    /// shown, where the platform reports it. The framework throttles
    /// such a window like a minimised one.
    #[must_use]
    pub fn occluded(&self) -> bool {
        self.occluded
    }

    /// Whether the cursor is shown over the window, as last requested.
    #[must_use]
    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Show or hide the cursor over the window without holding it — for
    /// a game that draws its own. Applied at the end of the frame.
    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
        self.cursor_visible_request = Some(visible);
    }

    /// Change the cursor's shape. Applied at the end of the frame.
    pub fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.cursor_shape_request = Some(shape);
    }

    /// Relabel the title bar. One operating-system call; do it when the
    /// text changes, not every frame.
    pub fn set_title(&mut self, title: &str) {
        self.title_request = Some(title.to_string());
    }
}

/// Width over height, `1.0` for an empty area.
pub(crate) fn aspect(width: u32, height: u32) -> f32 {
    if width == 0 || height == 0 {
        return 1.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "window dimensions are far below 2^24"
    )]
    let ratio = width as f32 / height as f32;
    ratio
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_virtual_window_describes_the_configured_size() {
        let mut window = Window::new(1280, 720);
        assert_eq!(window.size(), [1280, 720]);
        assert!((window.aspect() - 16.0 / 9.0).abs() < 1e-6);
        assert!(window.focused() && !window.suspended() && !window.exists());
        assert!(!window.occluded() && !window.minimised());
        window.scale = 2.0;
        assert!((window.scale_factor() - 2.0).abs() < f32::EPSILON);
        assert_eq!(window.logical_size(), [640.0, 360.0]);
    }

    #[test]
    fn a_window_without_area_is_minimised_and_square() {
        let mut window = Window::new(0, 480);
        assert!(window.minimised());
        assert!((window.aspect() - 1.0).abs() < f32::EPSILON);
        window.size = [640, 0];
        assert!(window.minimised());
        assert!((aspect(640, 0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn requests_are_remembered_for_the_end_of_the_frame() {
        let mut window = Window::new(100, 100);
        assert!(!window.fullscreen() && !window.cursor_held() && window.cursor_visible());
        window.set_fullscreen(true);
        window.hold_cursor(true);
        window.set_cursor_visible(false);
        window.set_cursor_shape(CursorShape::Text);
        window.set_title("renamed");
        assert!(window.fullscreen() && window.cursor_held() && !window.cursor_visible());
        assert_eq!(window.fullscreen_request, Some(true));
        assert_eq!(window.cursor_request, Some(true));
        assert_eq!(window.cursor_visible_request, Some(false));
        assert_eq!(window.cursor_shape_request, Some(CursorShape::Text));
        assert_eq!(window.title_request.as_deref(), Some("renamed"));
    }

    #[test]
    fn only_a_finite_positive_scale_factor_is_believed() {
        assert_eq!(sane_scale(1.5), Some(1.5));
        assert_eq!(sane_scale(0.0), None);
        assert_eq!(sane_scale(-1.0), None);
        assert_eq!(sane_scale(f64::NAN), None);
        assert_eq!(sane_scale(f64::INFINITY), None);
    }
}
