//! The device half's bookkeeping, checked by what reaches the target:
//! image uploads, updates and removal, glyph and mask textures kept in
//! step with the canvas they mirror, buffers that grow, and draws that
//! fall outside the viewport. Text uses a font assembled in memory, so
//! nothing here depends on the fonts a machine has. Without a Vulkan
//! runtime the tests skip, loudly.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the scene helpers are test harness: a failed device call is a failed test"
)]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

#[path = "support/font.rs"]
mod font;

use renew_canvas::{
    Canvas, CanvasError, CanvasRenderer, FillRule, ImageId, ImageOptions, ImageSource, Path,
    TextEffects,
};
use renew_font::{FaceId, FontLibrary};
use renew_math::{Color, Rect, Vec2};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, DrawList, Extent, Filter, Frame, FramePass,
    OffscreenTarget, Target, Validation,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-canvas-renderer",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Some(device),
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            None
        }
        Err(error) => panic!("device bring-up: {error}"),
    }
}

fn fonts() -> (FontLibrary, FaceId) {
    let mut fonts = FontLibrary::new();
    let face = fonts.load(font::bytes()).expect("the test font parses");
    (fonts, face)
}

/// One offscreen target and the renderer that draws into it.
struct Scene<'d> {
    device: &'d Device,
    target: OffscreenTarget,
    renderer: CanvasRenderer,
    list: DrawList,
    pixels: Vec<u8>,
    width: u32,
}

impl<'d> Scene<'d> {
    fn new(device: &'d Device, width: u32, height: u32) -> Self {
        let target = device
            .create_offscreen_target(Extent { width, height })
            .expect("target");
        let renderer = CanvasRenderer::new(device, target.surface_format()).expect("renderer");
        let pixels = vec![0u8; target.byte_len()];
        Self {
            device,
            target,
            renderer,
            list: DrawList::new(),
            pixels,
            width,
        }
    }

    fn height(&self) -> u32 {
        (self.pixels.len() / 4) as u32 / self.width
    }

    /// Record `draw` on `canvas` over black, render it, read it back.
    fn draw(&mut self, canvas: &mut Canvas, draw: &mut dyn FnMut(&mut Canvas)) {
        let size = Vec2::new(self.width as f32, self.height() as f32);
        canvas.begin_frame(size, 1.0);
        draw(canvas);
        self.renderer.prepare(self.device, canvas).expect("prepare");
        self.list.clear();
        self.renderer.draws(canvas, &mut self.list);
        let writes = self.renderer.writes(canvas);
        let clear = renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0);
        self.target
            .render_frame(&Frame {
                writes: &writes,
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, clear)]).draws(&self.list),
                ],
            })
            .expect("render");
        self.target.read_back_into(&mut self.pixels);
    }

    /// Linear red, green and blue at a pixel.
    fn linear(&self, x: u32, y: u32) -> [f32; 3] {
        let at = ((y * self.width + x) * 4) as usize;
        core::array::from_fn(|i| renew_math::srgb_to_linear(f32::from(self.pixels[at + i]) / 255.0))
    }

    /// The summed linear red over a rectangle of pixels.
    fn ink(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> f32 {
        let mut sum = 0.0;
        for y in y0..y1 {
            for x in x0..x1 {
                sum += self.linear(x, y)[0];
            }
        }
        sum
    }
}

fn close(got: [f32; 3], want: [f32; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.03)
}

fn whole(scene: &Scene<'_>) -> Rect {
    Rect::from_xywh(0.0, 0.0, scene.width as f32, scene.height() as f32)
}

#[test]
fn image_uploads_are_checked_premultiplied_and_replaceable() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 32, 16);
    assert_eq!(scene.renderer.format(), scene.target.surface_format());
    assert!(format!("{:?}", scene.renderer).starts_with("CanvasRenderer"));

    // A byte count that does not match is refused, and says so.
    let short = scene
        .renderer
        .create_image(&device, &ImageSource::new(2, 2, &[0; 15]));
    let Err(error @ CanvasError::ImageSize { bytes: 15, .. }) = short else {
        panic!("{short:?}");
    };
    assert!(error.to_string().contains("16 bytes"), "{error}");
    assert!(matches!(
        scene
            .renderer
            .create_image(&device, &ImageSource::new(0, 4, &[])),
        Err(CanvasError::ImageSize { .. })
    ));

    // Linear values with straight alpha: half-transparent red is stored
    // multiplied, and over black reads as red times alpha (stored as
    // given, the premultiplied blend would read it as full red).
    let half = 128.0 / 255.0;
    let pixels = [255, 0, 0, 128, 0, 255, 0, 255];
    let straight = ImageSource::new(2, 1, &pixels)
        .linear_data()
        .filter(Filter::Nearest);
    let id = scene
        .renderer
        .create_image(&device, &straight)
        .expect("image");
    assert_eq!(scene.renderer.image_size(id), Some(Vec2::new(2.0, 1.0)));
    let dest = whole(&scene);
    let mut canvas = Canvas::new();
    scene.draw(&mut canvas, &mut |c| {
        c.image(id, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(8, 8), [half, 0.0, 0.0]),
        "{:?}",
        scene.linear(8, 8)
    );
    assert!(close(scene.linear(24, 8), [0.0, 1.0, 0.0]));

    // An update is read the way the image was: multiplied again.
    scene
        .renderer
        .update_image(id, 1, 0, 1, 1, &[0, 0, 255, 128])
        .expect("update");
    scene.draw(&mut canvas, &mut |c| {
        c.image(id, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(24, 8), [0.0, 0.0, half]),
        "{:?}",
        scene.linear(24, 8)
    );

    // Pixels said to be premultiplied are stored as given.
    let given = ImageSource::new(1, 1, &[64, 0, 0, 128])
        .linear_data()
        .premultiplied(true)
        .filter(Filter::Nearest);
    let given = scene.renderer.create_image(&device, &given).expect("image");
    scene
        .renderer
        .update_image(given, 0, 0, 1, 1, &[0, 64, 0, 255])
        .expect("update");
    scene.draw(&mut canvas, &mut |c| {
        c.image(given, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(4, 4), [0.0, 64.0 / 255.0, 0.0]),
        "{:?}",
        scene.linear(4, 4)
    );

    // Updates that do not fit are refused before anything is written.
    for (x, y, w, h, bytes) in [(1, 0, 2, 1, 8), (0, 0, 1, 1, 3), (0, 0, 0, 1, 0)] {
        let result = scene.renderer.update_image(id, x, y, w, h, &vec![0; bytes]);
        assert!(
            matches!(result, Err(CanvasError::ImageSize { .. })),
            "{x},{y} {w}x{h}: {result:?}"
        );
    }
}

#[test]
fn a_mipmapped_image_rebuilds_its_chain_on_update() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 4, 4);
    // Linearly filtered and drawn at a quarter of its size, the image
    // is read from its smallest level, which the update must rebuild.
    let red = [255u8, 0, 0, 255].repeat(16 * 16);
    let id = scene
        .renderer
        .create_image(&device, &ImageSource::new(16, 16, &red))
        .expect("image");
    let dest = whole(&scene);
    let mut canvas = Canvas::new();
    scene.draw(&mut canvas, &mut |c| {
        c.image(id, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(2, 2), [1.0, 0.0, 0.0]),
        "{:?}",
        scene.linear(2, 2)
    );
    let blue = [0u8, 0, 255, 255].repeat(16 * 16);
    scene
        .renderer
        .update_image(id, 0, 0, 16, 16, &blue)
        .expect("update");
    scene.draw(&mut canvas, &mut |c| {
        c.image(id, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(2, 2), [0.0, 0.0, 1.0]),
        "{:?}",
        scene.linear(2, 2)
    );
}

#[test]
fn a_removed_image_draws_nothing_and_its_slot_is_reused_under_a_new_handle() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 16, 16);
    let white = [255u8; 4];
    let source = ImageSource::new(1, 1, &white).filter(Filter::Nearest);
    let first: ImageId = scene
        .renderer
        .create_image(&device, &source)
        .expect("image");
    scene.renderer.remove_image(first);
    // Removing twice is harmless.
    scene.renderer.remove_image(first);
    assert_eq!(scene.renderer.image_size(first), None);
    assert!(matches!(
        scene.renderer.update_image(first, 0, 0, 1, 1, &white),
        Err(CanvasError::StaleImage)
    ));
    let dest = whole(&scene);
    let mut canvas = Canvas::new();
    scene.draw(&mut canvas, &mut |c| {
        c.image(first, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(8, 8), [0.0; 3]),
        "a stale image draws nothing"
    );

    let second = scene
        .renderer
        .create_image(&device, &source)
        .expect("image");
    assert_ne!(first, second, "the reused slot has a new generation");
    assert_eq!(scene.renderer.image_size(first), None);
    assert_eq!(scene.renderer.image_size(second), Some(Vec2::new(1.0, 1.0)));
    scene.draw(&mut canvas, &mut |c| {
        c.image(first, dest, &ImageOptions::default());
        c.image(second, dest, &ImageOptions::default());
    });
    assert!(
        close(scene.linear(8, 8), [1.0; 3]),
        "{:?}",
        scene.linear(8, 8)
    );
}

#[test]
fn glyph_and_mask_textures_follow_the_canvas_they_mirror() {
    let Some(device) = device() else { return };
    let (fonts, face) = fonts();
    let mut scene = Scene::new(&device, 128, 64);
    // A ring with curved edges: rasterised into the path-mask atlas.
    let mut star = Path::new();
    star.circle(Vec2::new(70.0, 32.0), 26.0);
    star.circle(Vec2::new(70.0, 32.0), 12.0);

    // First frame: both glyph atlases and a mask page are created.
    let mut first = Canvas::new();
    scene.draw(&mut first, &mut |c| {
        c.text(&fonts, face, 20.0, "AB", Vec2::new(4.0, 4.0), Color::WHITE);
        c.text_with(
            &fonts,
            &renew_font::TextStyle::new(face, 20.0),
            "AB",
            Vec2::new(4.0, 34.0),
            &TextEffects::none().outline(1.0, Color::WHITE),
        );
        c.fill_path(&star, FillRule::EvenOdd, Color::WHITE);
    });
    let top = scene.ink(4, 4, 30, 30);
    let bottom = scene.ink(4, 34, 30, 60);
    let star_ink = scene.ink(40, 4, 100, 60);
    assert!(top > 100.0, "coverage glyphs drawn: {top}");
    assert!(bottom > 100.0, "field glyphs drawn: {bottom}");
    assert!(star_ink > 1000.0, "mask drawn: {star_ink}");
    assert!(first.stats().masks > 0, "{:?}", first.stats());

    // Second frame, same canvas: new glyph sizes are sent as changes, on
    // top of what the textures already hold.
    scene.draw(&mut first, &mut |c| {
        c.text(&fonts, face, 20.0, "AB", Vec2::new(4.0, 4.0), Color::WHITE);
        c.text(&fonts, face, 13.0, "AB", Vec2::new(4.0, 40.0), Color::WHITE);
        c.fill_path(&star, FillRule::EvenOdd, Color::WHITE);
    });
    assert!((scene.ink(4, 4, 30, 30) - top).abs() < 0.05 * top);
    assert!(scene.ink(4, 40, 30, 60) > 50.0);
    assert!((scene.ink(40, 4, 100, 60) - star_ink).abs() < 0.05 * star_ink);

    // Another canvas through the same renderer: its atlases hold other
    // glyphs at other places, so the textures are replaced whole.
    let mut second = Canvas::new();
    scene.draw(&mut second, &mut |c| {
        c.text(&fonts, face, 30.0, "BA", Vec2::new(4.0, 4.0), Color::WHITE);
        c.fill_path(&star, FillRule::EvenOdd, Color::WHITE);
    });
    assert!(scene.ink(4, 4, 40, 40) > 150.0);
    assert!((scene.ink(40, 4, 100, 60) - star_ink).abs() < 0.05 * star_ink);
    // And back: the first canvas is again uploaded whole.
    scene.draw(&mut first, &mut |c| {
        c.text(&fonts, face, 20.0, "AB", Vec2::new(4.0, 4.0), Color::WHITE);
    });
    assert!((scene.ink(4, 4, 30, 30) - top).abs() < 0.05 * top);
}

#[test]
fn a_frame_larger_than_the_buffers_grows_them() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 64, 64);
    let mut canvas = Canvas::new();
    // Four thousand one-pixel squares: four times the first instance
    // buffer. The last one drawn must still land.
    scene.draw(&mut canvas, &mut |c| {
        for i in 0..4096u32 {
            let (x, y) = ((i % 64) as f32, (i / 64) as f32);
            c.fill_rect(Rect::from_xywh(x, y, 1.0, 1.0), Color::WHITE);
        }
    });
    assert_eq!(canvas.stats().primitives, 4096);
    assert!(close(scene.linear(0, 0), [1.0; 3]));
    assert!(
        close(scene.linear(63, 63), [1.0; 3]),
        "{:?}",
        scene.linear(63, 63)
    );
}

#[test]
fn an_empty_frame_or_a_viewport_outside_the_canvas_makes_no_draws() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 32, 32);
    let mut canvas = Canvas::new();
    scene.draw(&mut canvas, &mut |_| {});
    assert_eq!(scene.renderer.draw_calls(), 0);
    scene.renderer.set_viewport(Some([0, 0, 0, 0]));
    let dest = whole(&scene);
    scene.draw(&mut canvas, &mut |c| c.fill_rect(dest, Color::WHITE));
    assert_eq!(canvas.stats().primitives, 1);
    assert_eq!(scene.renderer.draw_calls(), 0);
    assert!(close(scene.linear(16, 16), [0.0; 3]));
    scene.renderer.set_viewport(None);
    scene.draw(&mut canvas, &mut |c| c.fill_rect(dest, Color::WHITE));
    assert_eq!(scene.renderer.draw_calls(), 1);
    assert!(close(scene.linear(16, 16), [1.0; 3]));
}
