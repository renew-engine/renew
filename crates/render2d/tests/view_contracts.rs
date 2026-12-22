//! Camera and sprite animation behaviour near the limits of a view.
use renew_math::{Rect, Vec2};
use renew_render2d::{
    Camera2d, CameraFollow, CameraShake, FitMode, FlipFrame, Flipbook, FlipbookPlayer, NineSlice,
    Playback, Region, fit_screen, subpixel_camera,
};

#[test]
fn a_collapsed_window_has_no_pickable_pixels_and_expands_again() {
    let source = Vec2::new(320.0, 180.0);
    for window in [Vec2::ZERO, Vec2::new(320.0, -1.0)] {
        let fit = fit_screen(source, window, FitMode::Expand);
        assert_eq!(fit.visible_virtual(window), Rect::ZERO);
        assert!(fit.window_to_virtual(Vec2::ZERO).is_none());
    }
    let fit = fit_screen(source, Vec2::new(800.0, 360.0), FitMode::Expand);
    assert_eq!(fit.virtual_size, Vec2::new(400.0, 180.0));
    let camera = Camera2d::new(Vec2::ONE).with_offset(Vec2::X).with_zoom(0.0);
    assert_eq!(camera.visible_rect(source), Rect::ZERO);
    let (unchanged, correction) = subpixel_camera(&camera, source);
    assert_eq!((unchanged.offset, correction), (Vec2::X, Vec2::ZERO));
}

#[test]
fn a_lost_target_holds_the_anchor_and_invalid_zoom_recovers() {
    let view = Vec2::splat(100.0);
    let mut camera = Camera2d::new(Vec2::ZERO).with_zoom(0.0);
    let mut follow = CameraFollow::default()
        .with_limits(Rect::from_center_size(Vec2::ZERO, Vec2::splat(200.0)))
        .with_smoothing_axes(Vec2::new(1.0, 0.0))
        .with_drag_margins([f32::NAN, 0.0, 0.5, 0.0]);
    follow.snap_to(&mut camera, Vec2::splat(f32::NAN), view);
    assert_eq!(camera.position, Vec2::ZERO);
    assert_eq!(follow.dead_zone(&camera, view).size(), Vec2::ZERO);
    follow = follow.with_target_zoom(2.0);
    follow.update(&mut camera, Vec2::splat(40.0), Vec2::ZERO, view, 0.0);
    assert_eq!(camera.zoom, 2.0);
    assert_eq!(follow.look_ahead(), Vec2::ZERO);
    assert_eq!(follow.dead_zone(&camera, view).size(), Vec2::new(12.5, 0.0));
    assert_eq!(camera.position, Vec2::new(0.0, 40.0));
    let before = follow.dead_zone(&camera, view);
    follow.update(&mut camera, Vec2::splat(f32::NAN), Vec2::ZERO, view, 1.0);
    assert_eq!(follow.dead_zone(&camera, view), before);
}

#[test]
fn camera_shake_decays_in_seconds_and_never_runs_backward() {
    let mut shake = CameraShake::new(42)
        .with_decay(0.5)
        .with_exponent(2.0)
        .with_max_offset(Vec2::splat(4.0))
        .with_max_rotation(0.25)
        .with_frequency(30.0);
    shake.set_trauma(2.0);
    let initial = shake.sample();
    shake.set_trauma(f32::NAN);
    shake.add_trauma(f32::NAN);
    shake.update(-1.0);
    assert_eq!(shake.sample(), initial);
    shake.update(1.0);
    assert_eq!(shake.intensity(), 0.25);
    let (offset, rotation) = shake.sample();
    shake = shake.with_frequency(0.0).with_decay(0.0);
    shake.update(1.0);
    assert_eq!(shake.sample(), (offset, rotation));
    assert!(offset.abs().max_element() <= 1.0 && rotation.abs() <= 0.0625);
}

const CELL: Region = Region {
    x: 0,
    y: 0,
    width: 16,
    height: 8,
};

#[test]
fn playback_respects_pauses_reverse_seeks_and_frame_offsets() {
    let a = FlipFrame::new(CELL, 1.0).with_offset(Vec2::X);
    let b = FlipFrame::new(CELL, 2.0);
    let mut book = Flipbook::new(&[a, b], Playback::Loop).unwrap();
    assert_eq!(book.frames().len(), 2);
    let mut player = FlipbookPlayer::default();
    player.seek_frame(&book, 0);
    assert_eq!(player.offset(&book), Vec2::X);
    player.pause();
    assert!(!player.advance(&book, 1.0).entered(1));
    player.play();
    player.set_speed(f32::NAN);
    assert_eq!(player.speed(), 0.0);
    assert!(!player.advance(&book, 2.0).entered(0));
    player.set_speed(2.0);
    assert!(player.advance(&book, 0.5).entered(1));
    book.set_playback(Playback::LoopReverse);
    player.seek_frame(&book, 0);
    assert_eq!(player.time(), 2.0);
    assert!(!player.advance(&book, f32::MAX).entered(2));
    assert_eq!(player.time(), 0.0);
    assert!(Flipbook::new(&[FlipFrame::new(CELL, f32::MAX), b], Playback::Once).is_none());
}

#[test]
fn margins_define_the_minimum_size_even_for_collapsed_sources() {
    let slice = NineSlice::new(CELL, [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(slice.min_size(), Vec2::new(4.0, 6.0));
    assert_eq!(slice.with_margin_scale(-2.0).min_size(), Vec2::ZERO);
    let empty = NineSlice::new(
        Region {
            width: 0,
            height: 0,
            ..CELL
        },
        [0.0; 4],
    );
    assert_eq!(empty.min_size(), Vec2::ZERO);
}

#[test]
fn malformed_content_reports_the_bad_value_without_a_driver_cause() {
    use renew_render2d::Render2dError;
    use std::error::Error;
    for (error, details) in [
        (
            Render2dError::TextureBytes {
                expected: 32,
                actual: 5,
            },
            "5 were supplied",
        ),
        (Render2dError::StaleTexture, "removed"),
        (Render2dError::NotAnArray, "texture array"),
        (
            Render2dError::TooMany { what: "textures" },
            "too many textures",
        ),
        (
            Render2dError::InvalidAnimation {
                reason: "invalid time",
            },
            "invalid time",
        ),
        (
            Render2dError::ChunkSize {
                expected: 64,
                actual: 3,
            },
            "64 cells",
        ),
    ] {
        assert!(error.to_string().contains(details), "{error}");
        assert!(error.source().is_none());
    }
}
