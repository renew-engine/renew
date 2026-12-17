//! A draw list pushed through the sprite renderer lands in computed
//! pixels. Skips, with a note, where there is no Vulkan runtime.

use renew_render2d::{AtlasDesc, Canvas, SpriteRenderer};
use renew_rhi::{Color, Device, DeviceDesc, DeviceError, Extent, Pass, RenderDesc, TargetFormat};
use renew_rhi::{Validation, color_attachment};
use renew_ui::kit::{
    Color as Ink, Corners, DrawCmd, DrawList, Fill, Fixed, Image, ImageMask, Rect, Shadow,
};
use renew_ui_render::{atlas, emit_draw_list, sprite_budget};

const SIZE: u32 = 64;

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(
        Fixed::from_int(x),
        Fixed::from_int(y),
        Fixed::from_int(w),
        Fixed::from_int(h),
    )
}

#[test]
fn a_draw_list_lands_in_computed_pixels() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-ui-render-sprite-list-test",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device creation failed: {error}"),
    };
    let mut list = DrawList::default();
    list.commands.push(DrawCmd::Plate {
        rect: rect(8, 8, 16, 16),
        radius: Corners::all(Fixed::ZERO),
        fill: Fill::Solid(Ink::rgb(255, 0, 0)),
        border: renew_ui::kit::Border::default(),
        shadow: Shadow::default(),
    });
    list.commands.push(DrawCmd::Image {
        rect: rect(32, 8, 16, 16),
        radius: Corners::all(Fixed::ZERO),
        image: Image::solid(Ink::rgb(0, 0, 255)).masked(ImageMask::Ring(Fixed::from_int(2))),
        scale: Fixed::ONE,
    });
    let budget = sprite_budget(&list);
    assert!(budget >= 5);
    let canvas = Canvas::new(SIZE, SIZE).expect("canvas");
    let mut sprites = SpriteRenderer::new(
        &device,
        &AtlasDesc::new(
            Extent {
                width: atlas::WIDTH,
                height: atlas::HEIGHT,
            },
            &atlas::pixels(),
        ),
        canvas,
        TargetFormat::Rgba8Srgb,
        core::num::NonZeroU32::new(budget).expect("a budget"),
    )
    .expect("sprite renderer");
    let mut target = device
        .create_offscreen_target(Extent {
            width: SIZE,
            height: SIZE,
        })
        .expect("target");
    sprites.begin();
    emit_draw_list(&list, &mut sprites);
    assert_eq!(sprites.sprites(), 5, "one plate and four ring strips");
    let color = [color_attachment(Color::new(0.0, 0.0, 0.0, 1.0))];
    let items = [sprites.item()];
    let passes = [Pass::new(&color, &items)];
    target.render(&RenderDesc::new(&passes)).expect("render");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let at = |x: u32, y: u32| {
        let i = ((y * SIZE + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    assert_eq!(at(16, 16), [255, 0, 0, 255], "the plate");
    assert_eq!(at(33, 9), [0, 0, 255, 255], "the ring's strip");
    assert_eq!(at(40, 16), [0, 0, 0, 255], "the ring's hole");
    assert_eq!(at(60, 60), [0, 0, 0, 255], "the rest");
    drop(target);
    drop(sprites);
    let report = device.validation_report();
    assert_eq!(report.errors, 0, "validation errors: {report:?}");
}
