//! Driver refusals in the pictures this sample draws, failed for real.
//!
//! The fault layer (`tools/vk-fault-layer`) sits between the sample and
//! the driver and fails the ordinal-th occurrence of one named call. It
//! is armed when the instance is created, so every scenario below draws
//! through a fresh device with the fault already in the environment.
//!
//! **What each scenario holds.** A refusal by the device is the one
//! thing a picture of this world can meet on a working machine that
//! the sample did not cause, and the caller is owed the right answer
//! about it: a missing device is `NoDevice` (the caller may carry on,
//! the simulation does not need one), anything the renderer refused is
//! `Refused` carrying what the layer below said, and in neither case is
//! a file left behind. Each scenario fails a different step of the
//! draw, in the order the draw takes them, so a step whose refusal was
//! dropped or mistranslated fails here by name.
//!
//! The ordinals count the calls the draw makes, which are the engine's
//! own and the same on every driver: the offscreen target allocates one
//! readback buffer and two images (colour, depth); the block atlas
//! costs one staging buffer, one image and one submission, and the
//! dust's tile one more submission; the shadowed renderer builds two
//! pipelines (the lit pass and the caster) and one buffer of its own;
//! every scene upload is one buffer.
//!
//! Without the layer the suite skips loudly; under `RENEW_FAULT_STRICT`
//! (the coverage lane, which loads the layer for the whole workspace)
//! a skip is a failure, so it can never pass by not running.

// Arming a fault is an environment write, `unsafe` since the 2024
// edition. Sound here: this file is a single `#[test]`, so nothing in
// the process reads or writes the environment concurrently — the one
// reader is the layer, on this thread, inside the calls below.
#![cfg(feature = "render")]
#![allow(unsafe_code)]

use renew_sample_cube::render::{self, ClipSurface, RenderError};

/// The coverage lane sets this: a skip becomes a failure.
fn strict() -> bool {
    std::env::var_os("RENEW_FAULT_STRICT").is_some_and(|value| value == "1")
}

/// Fail the `ordinal`-th call named `call` with an allocation refusal —
/// the answer a driver out of memory gives, and one every call here can
/// legally return.
fn arm(call: &str, ordinal: u32) {
    let directive = format!("{call}=ERROR_OUT_OF_HOST_MEMORY@{ordinal}");
    // SAFETY: single-test binary; no concurrent environment access —
    // see the file-top note.
    unsafe { std::env::set_var("RENEW_FAULT", directive) };
}

fn disarm() {
    // SAFETY: as `arm`.
    unsafe { std::env::remove_var("RENEW_FAULT") };
}

/// A refusal by the renderer, whose message carries `needle`. A draw
/// that succeeded means the armed call was not made, or its refusal was
/// swallowed; it is reported by the length of what it drew.
fn assert_refused(outcome: Result<Vec<u8>, RenderError>, needle: &str, step: &str) {
    let refused = matches!(&outcome, Err(RenderError::Refused(why)) if why.contains(needle));
    assert!(
        refused,
        "{step}: expected the renderer's refusal carrying what the layer said ({needle}),          got {:?}",
        outcome.map(|pixels| pixels.len())
    );
}

/// The frame's own submission refused: the bare call, with no
/// constructor's context in front of it — which is what tells it from
/// the submissions that upload the textures before the frame.
fn assert_the_frame_is_refused(outcome: Result<Vec<u8>, RenderError>, step: &str) {
    let refused =
        matches!(&outcome, Err(RenderError::Refused(why)) if why.starts_with("vkQueueSubmit2"));
    assert!(
        refused,
        "{step}: expected the frame's own submission refused, got {:?}",
        outcome.map(|pixels| pixels.len())
    );
}

/// The perspective still, drawn to `path`: the world, the crosshair
/// over it and a living dust burst, so every optional part of the draw
/// is built and each can be refused.
fn draw_the_still(path: &std::path::Path) -> Result<Vec<u8>, RenderError> {
    let grid = renew_sample_cube::arena();
    let camera = renew_sample_cube::camera::free_view([-8.0, 6.0, -10.0], [4.0, 1.5, 0.0], 1.0);
    let overlay = renew_sample_cube::crosshair::scene(1.0);
    let mut dust = renew_sample_cube::burst::pool();
    dust.burst([-2.0, 3.75, -5.0], renew_sample_cube::burst::BURST);
    dust.step(renew_sample_cube::burst::DT);
    assert!(
        dust.live() > 0,
        "premise: the burst must be alive to be drawn"
    );
    render::to_png_through(&grid, &camera, path, None, Some(&overlay), Some(&dust))
        .map(|()| Vec::new())
}

/// A perspective-still scenario: refused as `needle` says, and no file.
fn assert_the_still_is_refused(path: &std::path::Path, needle: &str, step: &str) {
    assert_refused(draw_the_still(path), needle, step);
    assert!(
        !path.exists(),
        "{step}: a refused picture must leave no file behind"
    );
}

#[test]
fn every_refusal_a_draw_can_meet_reaches_the_caller_by_name() {
    let grid = renew_sample_cube::arena();

    // The canary, and the first scenario: the device itself refused.
    // A refusal that does not name the armed call means the layer is not
    // in the loader's path (or there is no Vulkan runtime at all), and
    // every scenario below would "pass" by drawing successfully.
    arm("vkCreateDevice", 1);
    match render::draw(&grid) {
        Err(RenderError::NoDevice(why)) if why.contains("vkCreateDevice") => {
            assert_eq!(
                RenderError::NoDevice(why.clone()).to_string(),
                format!("no graphics device: {why}"),
                "a refused device is reported as an absent one, which the caller may skip"
            );
        }
        outcome => {
            disarm();
            let why = match outcome {
                Ok(_) => "the armed device was created anyway".to_string(),
                Err(error) => error.to_string(),
            };
            assert!(
                !strict(),
                "RENEW_FAULT_STRICT=1 but fault injection is not active: {why}"
            );
            eprintln!("SKIP: fault injection not active: {why}");
            return;
        }
    }

    // --- The isometric plan: the textured clip-space draw. ---

    // The colour image of the offscreen target, the first image made.
    arm("vkCreateImage", 1);
    assert_refused(render::draw(&grid), "vkCreateImage", "the target");
    // The textured pipeline, the only pipeline this draw builds.
    arm("vkCreateGraphicsPipelines", 1);
    assert_refused(
        render::draw(&grid),
        "building the mesh pipeline",
        "the textured pipeline",
    );
    // The world's geometry: after the readback buffer and the atlas's
    // staging buffer.
    arm("vkCreateBuffer", 3);
    assert_refused(
        render::draw(&grid),
        "uploading the geometry",
        "the textured upload",
    );
    // The frame itself: the second submission, after the atlas's.
    arm("vkQueueSubmit2", 2);
    assert_the_frame_is_refused(render::draw(&grid), "the plan's frame");

    // --- The flat clip-space draw an overlay takes. ---

    let crosshair = renew_sample_cube::crosshair::scene(1.0);
    arm("vkCreateGraphicsPipelines", 1);
    assert_refused(
        render::draw_clip_space(&crosshair, ClipSurface::Flat),
        "building the mesh pipeline",
        "the flat pipeline",
    );
    // The flat renderer owns no buffer, so the upload is the second
    // buffer, after the readback.
    arm("vkCreateBuffer", 2);
    assert_refused(
        render::draw_clip_space(&crosshair, ClipSurface::Flat),
        "uploading the geometry",
        "the flat upload",
    );

    // --- The perspective still: every part of the shadowed draw. ---

    let path = std::env::temp_dir().join("renew-cube-fault-still.png");
    drop(std::fs::remove_file(&path));
    arm("vkCreateDevice", 1);
    match draw_the_still(&path) {
        Err(RenderError::NoDevice(why)) => assert!(why.contains("vkCreateDevice"), "{why}"),
        other => panic!("the still's device: expected NoDevice, got {other:?}"),
    }
    assert!(!path.exists(), "no device, no file");
    arm("vkCreateImage", 1);
    assert_the_still_is_refused(&path, "vkCreateImage", "the still's target");
    arm("vkCreateGraphicsPipelines", 1);
    assert_the_still_is_refused(&path, "vkCreateGraphicsPipelines", "the shadowed pipeline");
    // Readback, atlas staging and the renderer's own buffer come first;
    // then the world, the caster and the overlay, in that order.
    arm("vkCreateBuffer", 4);
    assert_the_still_is_refused(&path, "uploading the geometry", "the world's upload");
    arm("vkCreateBuffer", 5);
    assert_the_still_is_refused(&path, "uploading the geometry", "the caster's upload");
    // The overlay's pipeline follows the shadowed renderer's two.
    arm("vkCreateGraphicsPipelines", 3);
    assert_the_still_is_refused(&path, "building the mesh pipeline", "the overlay pipeline");
    arm("vkCreateBuffer", 6);
    assert_the_still_is_refused(&path, "uploading the geometry", "the overlay's upload");
    // The dust's pipeline is the last one built.
    arm("vkCreateGraphicsPipelines", 4);
    assert_the_still_is_refused(&path, "vkCreateGraphicsPipelines", "the dust pipeline");
    // The frame: the third submission, after the atlas's and the dust
    // tile's uploads.
    arm("vkQueueSubmit2", 3);
    assert_the_frame_is_refused(draw_the_still(&path), "the still's frame");
    assert!(!path.exists(), "a refused frame leaves no file behind");

    // Disarmed, the same still draws and is written: the refusals above
    // were the layer's, not the scene's.
    disarm();
    draw_the_still(&path).expect("the still draws with nothing armed");
    assert!(path.exists(), "and the picture is written");
    drop(std::fs::remove_file(&path));
}
