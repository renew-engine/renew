//! Renders a synthetic HDR scene through the chain, one effect at a
//! time, and writes the pictures as PNG sheets under the build directory
//! (`<target>/post-gallery/`) for a person to look at. The assertions are
//! the ones a machine can make: every frame renders without a validation
//! error, the default chain reproduces the scene, and an effect that is
//! on changes the picture.
//!
//! Skips, loudly, where no Vulkan runtime is present.

// A test harness: it stops at the first thing that fails, writes files,
// and converts small counts freely.
#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::too_many_lines
)]

use std::path::PathBuf;

use renew_math::{Mat4, Vec3};
use renew_post::{
    ColorBlindMode, DebugView, ExposureMode, FocusMode, FogMode, Lut3d, LutSpace, Metering,
    NormalSpace, Palette, PaletteMode, PostCamera, PostDesc, PostInputs, PostSettings, PostStack,
    TonemapOperator,
};
use renew_rhi::{
    Color, ColorTarget, ColorTargetState, DepthStencilState, DepthTarget, Device, DeviceDesc,
    DeviceError, Draw, DrawList, Extent, Format, Frame, FramePass, GraphicsPipeline,
    GraphicsPipelineDesc, Image, ImageDesc, Mesh, MeshDesc, OffscreenTarget, StepMode, Target,
    Validation, VertexAttr, VertexFormat, VertexLayout, bytes,
};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;

static SCENE_VS: &[u8] = include_bytes!("shaders/scene.vert.spv");
static SCENE_FS: &[u8] = include_bytes!("shaders/scene.frag.spv");

/// Position, normal, colour with emissive strength in alpha.
const VERTEX_FLOATS: usize = 10;

#[derive(Default)]
struct Geometry {
    vertices: Vec<f32>,
    indices: Vec<u32>,
}

impl Geometry {
    fn vertex(&mut self, p: Vec3, n: Vec3, color: [f32; 4]) -> u32 {
        let index = (self.vertices.len() / VERTEX_FLOATS) as u32;
        self.vertices
            .extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z]);
        self.vertices.extend_from_slice(&color);
        index
    }

    fn quad(&mut self, corners: [Vec3; 4], normal: Vec3, colors: [[f32; 4]; 4]) {
        let base = self.vertex(corners[0], normal, colors[0]);
        for (corner, color) in corners.iter().zip(colors).skip(1) {
            self.vertex(*corner, normal, color);
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// A box of `size` centred at `center`, turned `yaw` about the vertical.
    fn cuboid(&mut self, center: Vec3, size: Vec3, yaw: f32, color: [f32; 4]) {
        let turn = Mat4::from_rotation_y(yaw);
        let h = size * 0.5;
        let faces: [(Vec3, Vec3, Vec3); 6] = [
            (Vec3::X, Vec3::Y, Vec3::Z),
            (-Vec3::X, Vec3::Y, -Vec3::Z),
            (Vec3::Y, Vec3::Z, Vec3::X),
            (-Vec3::Y, Vec3::Z, -Vec3::X),
            (Vec3::Z, Vec3::Y, -Vec3::X),
            (-Vec3::Z, Vec3::Y, Vec3::X),
        ];
        for (normal, up, right) in faces {
            let scale = |axis: Vec3| axis.x.abs() * h.x + axis.y.abs() * h.y + axis.z.abs() * h.z;
            let n = normal * scale(normal);
            let u = up * scale(up);
            let r = right * scale(right);
            let corners = [n - u - r, n - u + r, n + u + r, n + u - r]
                .map(|corner| center + turn.transform_vector(corner));
            self.quad(corners, turn.transform_vector(normal), [color; 4]);
        }
    }

    fn sphere(&mut self, center: Vec3, radius: f32, color: [f32; 4]) {
        const RINGS: u32 = 20;
        const SEGMENTS: u32 = 32;
        let base = (self.vertices.len() / VERTEX_FLOATS) as u32;
        for ring in 0..=RINGS {
            let polar = std::f32::consts::PI * ring as f32 / RINGS as f32;
            for segment in 0..=SEGMENTS {
                let around = std::f32::consts::TAU * segment as f32 / SEGMENTS as f32;
                let n = Vec3::new(
                    polar.sin() * around.cos(),
                    polar.cos(),
                    polar.sin() * around.sin(),
                );
                self.vertex(center + n * radius, n, color);
            }
        }
        for ring in 0..RINGS {
            for segment in 0..SEGMENTS {
                let a = base + ring * (SEGMENTS + 1) + segment;
                let b = a + SEGMENTS + 1;
                self.indices
                    .extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
            }
        }
    }
}

/// Very bright spots, smooth gradients, hard edges and a long depth ramp.
fn scene() -> Geometry {
    let mut g = Geometry::default();
    let lit = |r: f32, gr: f32, b: f32| [r, gr, b, 0.0];

    // A chequered floor running into the distance: hard edges on a depth ramp.
    for z in -26..6 {
        for x in -10..10 {
            let shade = if (x + z) & 1 == 0 { 0.5 } else { 0.1 };
            let (x0, z0) = (x as f32, z as f32);
            g.quad(
                [
                    Vec3::new(x0, 0.0, z0 + 1.0),
                    Vec3::new(x0 + 1.0, 0.0, z0 + 1.0),
                    Vec3::new(x0 + 1.0, 0.0, z0),
                    Vec3::new(x0, 0.0, z0),
                ],
                Vec3::Y,
                [lit(shade, shade, shade * 1.05); 4],
            );
        }
    }
    // A far wall holding a smooth ramp from black to display white.
    let dark = [0.0, 0.0, 0.0, 1.0];
    let bright = [1.0, 1.0, 1.0, 1.0];
    g.quad(
        [
            Vec3::new(-10.0, 0.0, -26.0),
            Vec3::new(10.0, 0.0, -26.0),
            Vec3::new(10.0, 9.0, -26.0),
            Vec3::new(-10.0, 9.0, -26.0),
        ],
        Vec3::Z,
        [dark, bright, bright, dark],
    );

    g.cuboid(
        Vec3::new(-3.0, 0.75, -1.0),
        Vec3::splat(1.5),
        0.5,
        lit(0.8, 0.08, 0.06),
    );
    g.cuboid(
        Vec3::new(2.6, 0.5, 0.8),
        Vec3::splat(1.0),
        0.25,
        lit(0.1, 0.6, 0.12),
    );
    g.cuboid(
        Vec3::new(4.2, 1.5, -6.0),
        Vec3::new(1.2, 3.0, 1.2),
        0.1,
        lit(0.08, 0.15, 0.8),
    );
    g.cuboid(
        Vec3::new(-5.0, 1.0, -8.0),
        Vec3::splat(2.0),
        0.9,
        lit(0.85, 0.7, 0.08),
    );
    g.sphere(Vec3::new(0.0, 1.0, -1.5), 1.0, lit(0.8, 0.8, 0.8));
    g.sphere(Vec3::new(1.3, 0.4, 3.4), 0.4, lit(0.5, 0.5, 0.55));
    for row in 0..6 {
        let z = -2.0 - 4.0 * row as f32;
        for x in [-7.5_f32, 7.5] {
            g.cuboid(
                Vec3::new(x, 2.0, z),
                Vec3::new(0.6, 4.0, 0.6),
                0.0,
                lit(0.45, 0.42, 0.4),
            );
            // A lamp on each column: small and far above display white.
            g.sphere(Vec3::new(x * 0.93, 3.6, z), 0.14, [1.0, 0.62, 0.25, 30.0]);
        }
    }
    g.sphere(Vec3::new(-1.5, 2.7, -3.0), 0.25, [1.0, 0.4, 0.08, 40.0]);
    g.sphere(Vec3::new(2.0, 2.3, -5.0), 0.18, [0.15, 0.85, 1.0, 25.0]);
    // Smaller than a pixel and blinding: what a firefly is made of.
    g.sphere(Vec3::new(0.6, 3.4, -6.0), 0.012, [1.0, 1.0, 1.0, 3000.0]);
    g.cuboid(
        Vec3::new(-4.0, 3.6, -10.0),
        Vec3::new(3.0, 0.08, 0.08),
        0.0,
        [1.0, 0.1, 0.8, 15.0],
    );
    g
}

struct Rig {
    device: Device,
    target: OffscreenTarget,
    color: Image,
    normals: Image,
    depth: Image,
    pipeline: GraphicsPipeline,
    mesh: Mesh,
    scene_draws: DrawList,
    post: PostStack,
    camera: PostCamera,
    pixels: Vec<u8>,
    out_dir: PathBuf,
}

fn extent() -> Extent {
    Extent {
        width: WIDTH,
        height: HEIGHT,
    }
}

fn camera_at(eye: Vec3, target: Vec3) -> (Mat4, Mat4) {
    let view = Mat4::look_at(eye, target, Vec3::Y);
    let projection = Mat4::perspective_infinite(0.95, WIDTH as f32 / HEIGHT as f32, 0.1);
    (view, projection)
}

impl Rig {
    fn new() -> Option<Self> {
        let device = match Device::new(&DeviceDesc {
            app_name: "renew-post-gallery",
            validation: Validation::IfAvailable,
        }) {
            Ok(device) => device,
            Err(DeviceError::LoaderUnavailable { message }) => {
                eprintln!("SKIP: no Vulkan runtime: {message}");
                return None;
            }
            Err(error) => panic!("device: {error}"),
        };
        let target = device.create_offscreen_target(extent()).unwrap();
        let color = device
            .create_image(&ImageDesc::render_target(Format::Rgba16Float, extent()))
            .unwrap();
        let normals = device
            .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, extent()))
            .unwrap();
        let depth = device
            .create_image(&ImageDesc::render_target(Format::Depth32Float, extent()))
            .unwrap();

        let attributes = [
            VertexAttr {
                location: 0,
                format: VertexFormat::Float32x3,
                offset: 0,
            },
            VertexAttr {
                location: 1,
                format: VertexFormat::Float32x3,
                offset: 12,
            },
            VertexAttr {
                location: 2,
                format: VertexFormat::Float32x4,
                offset: 24,
            },
        ];
        let layouts = [VertexLayout {
            stride: (VERTEX_FLOATS * 4) as u32,
            step: StepMode::Vertex,
            attributes: &attributes,
        }];
        let targets = [
            ColorTargetState::opaque(Format::Rgba16Float),
            ColorTargetState::opaque(Format::Rgba8Unorm),
        ];
        let pipeline = device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SCENE_VS, SCENE_FS)
                    .vertex_layouts(&layouts)
                    .push_constants(128)
                    .color_targets(&targets)
                    .depth(DepthStencilState::new(Format::Depth32Float)),
            )
            .unwrap();
        let geometry = scene();
        let mesh = device
            .create_mesh(&MeshDesc::new(
                bytes::of_f32(&geometry.vertices),
                (VERTEX_FLOATS * 4) as u32,
                &geometry.indices,
            ))
            .unwrap();

        let (view, projection) = camera_at(Vec3::new(0.4, 1.9, 7.5), Vec3::new(0.0, 1.3, -4.0));
        let mut push = Vec::new();
        push.extend_from_slice(&(projection * view).to_cols_array());
        push.extend_from_slice(&view.to_cols_array());
        let mut scene_draws = DrawList::new();
        scene_draws.push_with(Draw::new(&pipeline).mesh(&mesh), bytes::of_f32(&push));

        // The camera a moment earlier, for motion blur: a small pan.
        let (earlier_view, _) = camera_at(Vec3::new(0.1, 1.9, 7.5), Vec3::new(-0.9, 1.3, -4.0));
        let camera = PostCamera {
            projection,
            view,
            previous_view_projection: Some(projection * earlier_view),
        };

        let post = PostStack::new(&device, &PostDesc::new(target.surface_format())).unwrap();
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from);
        let out_dir = root.join("post-gallery");
        std::fs::create_dir_all(&out_dir).unwrap();
        let pixels = vec![0; target.byte_len()];
        Some(Self {
            device,
            target,
            color,
            normals,
            depth,
            pipeline,
            mesh,
            scene_draws,
            post,
            camera,
            pixels,
            out_dir,
        })
    }

    /// Look at the scene through another camera. `earlier` is the view a
    /// moment before, for motion blur.
    fn set_camera(&mut self, view: Mat4, earlier: Mat4, projection: Mat4) {
        let mut push = Vec::new();
        push.extend_from_slice(&(projection * view).to_cols_array());
        push.extend_from_slice(&view.to_cols_array());
        self.scene_draws.clear();
        self.scene_draws.push_with(
            Draw::new(&self.pipeline).mesh(&self.mesh),
            bytes::of_f32(&push),
        );
        self.camera = PostCamera {
            projection,
            view,
            previous_view_projection: Some(projection * earlier),
        };
    }

    /// Re-create the scene images at another size (the output stays as
    /// it is) and bind them: a render scale.
    fn rescale(&mut self, width: u32, height: u32) {
        let size = Extent { width, height };
        let image = |format| {
            self.device
                .create_image(&ImageDesc::render_target(format, size))
                .unwrap()
        };
        self.color = image(Format::Rgba16Float);
        self.normals = image(Format::Rgba8Unorm);
        self.depth = image(Format::Depth32Float);
        self.bind(true, true);
    }

    fn bind(&mut self, depth: bool, normals: bool) {
        self.post
            .bind(
                &PostInputs {
                    color: &self.color,
                    depth: depth.then_some(&self.depth),
                    normals: normals.then_some(&self.normals),
                    normal_space: NormalSpace::View,
                },
                extent(),
            )
            .unwrap();
    }

    /// Render `frames` frames with `settings` and return the last picture.
    fn shoot(&mut self, settings: &PostSettings, frames: u32) -> Vec<u8> {
        self.shoot_over(settings, frames, 1.0 / 60.0)
    }

    /// The same, each frame lasting `dt` seconds.
    fn shoot_over(&mut self, settings: &PostSettings, frames: u32, dt: f32) -> Vec<u8> {
        for _ in 0..frames {
            self.post
                .prepare(&self.device, settings, &self.camera, dt)
                .unwrap();
            let sky = Color::new(0.5, 0.8, 1.5, 1.0);
            let mut passes = vec![
                FramePass::new(&[
                    ColorTarget::clear(Target::image(&self.color), sky),
                    ColorTarget::clear(
                        Target::image(&self.normals),
                        Color::new(0.5, 0.5, 1.0, 1.0),
                    ),
                ])
                .depth(DepthTarget::clear(&self.depth, 0.0))
                .draws(&self.scene_draws),
            ];
            let post_passes = self.post.passes(&Target::Surface);
            assert_eq!(post_passes.len(), self.post.pass_count());
            passes.extend_from_slice(post_passes.as_slice());
            let writes = [self.post.buffer_write()];
            self.target
                .render_frame(&Frame {
                    writes: &writes,
                    passes: &passes,
                })
                .unwrap();
        }
        self.target.read_back_into(&mut self.pixels);
        let report = self.device.validation_report();
        assert_eq!(
            report.errors, 0,
            "validation errors; first messages: {:?}",
            report.first_messages
        );
        self.pixels.clone()
    }

    fn save(&self, name: &str, width: u32, height: u32, pixels: &[u8]) {
        let png = renew_png::encode(width, height, pixels).unwrap();
        std::fs::write(self.out_dir.join(format!("{name}.png")), png).unwrap();
    }

    /// Four pictures as one 2x2 sheet.
    fn sheet(&self, name: &str, shots: &[Vec<u8>]) {
        let (w, h) = (WIDTH as usize, HEIGHT as usize);
        let mut out = vec![0_u8; w * 2 * h * 2 * 4];
        for (index, shot) in shots.iter().enumerate().take(4) {
            let (ox, oy) = ((index % 2) * w, (index / 2) * h);
            for y in 0..h {
                let from = y * w * 4;
                let to = ((oy + y) * w * 2 + ox) * 4;
                out[to..to + w * 4].copy_from_slice(&shot[from..from + w * 4]);
            }
        }
        self.save(name, WIDTH * 2, HEIGHT * 2, &out);
    }

    /// A region of each picture enlarged without filtering, side by side.
    fn zoom(&self, name: &str, shots: &[Vec<u8>], x0: usize, y0: usize, size: usize, scale: usize) {
        let side = size * scale;
        let mut out = vec![0_u8; side * shots.len() * side * 4];
        for (index, shot) in shots.iter().enumerate() {
            for y in 0..side {
                for x in 0..side {
                    let from = ((y0 + y / scale) * WIDTH as usize + x0 + x / scale) * 4;
                    let to = (y * side * shots.len() + index * side + x) * 4;
                    out[to..to + 4].copy_from_slice(&shot[from..from + 4]);
                }
            }
        }
        self.save(name, (side * shots.len()) as u32, side as u32, &out);
    }
}

/// Mean absolute difference per channel, in 8-bit steps.
fn difference(a: &[u8], b: &[u8]) -> f32 {
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f32 / a.len() as f32
}

fn mean(pixels: &[u8]) -> f32 {
    pixels.iter().map(|v| f32::from(*v)).sum::<f32>() / pixels.len() as f32
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * WIDTH + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn with(edit: impl FnOnce(&mut PostSettings)) -> PostSettings {
    let mut settings = PostSettings::default();
    edit(&mut settings);
    settings
}

#[test]
fn gallery() {
    let Some(mut rig) = Rig::new() else { return };
    rig.bind(true, true);

    let base = rig.shoot(&PostSettings::default(), 1);
    assert_eq!(rig.post.pass_count(), 1, "the default chain is one pass");
    rig.save("00_base", WIDTH, HEIGHT, &base);
    // The far wall's ramp runs from display white to black across the
    // picture (the engine's clip space puts view +X on the left), and
    // the sky is not black.
    let (left, right) = (pixel(&base, 330, 150), pixel(&base, 610, 150));
    assert!(
        left[0] > right[0].saturating_add(80),
        "ramp: {left:?} then {right:?}"
    );
    assert!(pixel(&base, 480, 20)[2] > 100);

    let changed = |rig: &mut Rig, name: &str, settings: &PostSettings, frames: u32| {
        let shot = rig.shoot(settings, frames);
        let delta = difference(&base, &shot);
        eprintln!(
            "{name}: {} passes, {} images, mean change {delta:.2}",
            rig.post.pass_count(),
            rig.post.frame_image_count()
        );
        assert!(delta > 0.02, "{name} left the picture unchanged ({delta})");
        shot
    };

    // Tone mapping operators.
    let none = changed(
        &mut rig,
        "tonemap none",
        &with(|s| s.tonemap.operator = TonemapOperator::None),
        1,
    );
    let reinhard = changed(
        &mut rig,
        "reinhard",
        &with(|s| s.tonemap.operator = TonemapOperator::Reinhard),
        1,
    );
    let hable = changed(
        &mut rig,
        "hable",
        &with(|s| s.tonemap.operator = TonemapOperator::Hable),
        1,
    );
    let agx = changed(
        &mut rig,
        "agx",
        &with(|s| s.tonemap.operator = TonemapOperator::AgX),
        1,
    );
    let neutral = changed(
        &mut rig,
        "neutral",
        &with(|s| s.tonemap.operator = TonemapOperator::Neutral),
        1,
    );
    rig.sheet(
        "01_tonemap_aces_none_reinhard_hable",
        &[base.clone(), none, reinhard, hable],
    );

    // Exposure: manual, and automatic on its first frame and once settled.
    let brighter = changed(&mut rig, "exposure +1.5", &with(|s| s.exposure.ev = 1.5), 1);
    let auto = with(|s| {
        s.exposure.mode = ExposureMode::Automatic;
        s.exposure.compensation = -0.5;
    });
    rig.post.reset_history();
    let auto_first = changed(&mut rig, "auto exposure first frame", &auto, 1);
    let auto_settled = rig.shoot_over(&auto, 12, 0.1);
    assert!(
        difference(&auto_first, &auto_settled) < 1.0,
        "automatic exposure snaps on its first frame and then holds on a static scene"
    );
    // A darker scene (stopped down three stops) is brought back up over time.
    let dim = with(|s| {
        s.exposure.mode = ExposureMode::Automatic;
        s.exposure.compensation = -3.5;
    });
    let adapting = rig.shoot(&dim, 2);
    let adapted = rig.shoot_over(&dim, 40, 0.1);
    assert!(
        mean(&adapting) > mean(&adapted) + 5.0,
        "exposure adapts gradually, not at once"
    );
    // With bloom on, the metered exposure reaches the tone-mapping pass
    // through the bloom image instead: the picture must come out the same.
    rig.post.reset_history();
    let auto_settled_again = rig.shoot(&auto, 3);
    rig.post.reset_history();
    let through_bloom = rig.shoot(
        &with(|s| {
            s.exposure.mode = ExposureMode::Automatic;
            s.exposure.compensation = -0.5;
            s.bloom.enabled = true;
            s.bloom.intensity = 1.0e-5;
        }),
        3,
    );
    let drift = difference(&auto_settled_again, &through_bloom);
    eprintln!("exposure direct vs through bloom: {drift:.3}");
    assert!(
        drift < 0.5,
        "exposure carried through bloom differs ({drift})"
    );
    rig.sheet(
        "02_agx_neutral_exposure_auto",
        &[agx, neutral, brighter, auto_settled],
    );

    // Bloom.
    let bloom = with(|s| s.bloom.enabled = true);
    let bloom_shot = changed(&mut rig, "bloom", &bloom, 1);
    let bloom_wide = changed(
        &mut rig,
        "bloom wide",
        &with(|s| {
            s.bloom.enabled = true;
            s.bloom.scatter = 0.95;
            s.bloom.intensity = 0.8;
            s.bloom.levels = 7;
            s.bloom.tint = [1.0, 0.8, 0.6];
        }),
        1,
    );
    let bloom_tight = changed(
        &mut rig,
        "bloom tight",
        &with(|s| {
            s.bloom.enabled = true;
            s.bloom.scatter = 0.2;
            s.bloom.threshold = 2.0;
            s.bloom.levels = 3;
        }),
        1,
    );
    rig.sheet(
        "03_bloom_off_default_wide_tight",
        &[base.clone(), bloom_shot.clone(), bloom_wide, bloom_tight],
    );
    rig.zoom(
        "03_bloom_zoom_off_on",
        &[base.clone(), bloom_shot],
        380,
        20,
        160,
        3,
    );

    // Grading.
    let warm = changed(
        &mut rig,
        "white balance",
        &with(|s| {
            s.grading.enabled = true;
            s.grading.temperature = 0.6;
            s.grading.tint = 0.1;
        }),
        1,
    );
    let punchy = changed(
        &mut rig,
        "contrast saturation",
        &with(|s| {
            s.grading.enabled = true;
            s.grading.contrast = 1.35;
            s.grading.saturation = 1.5;
        }),
        1,
    );
    let split = changed(
        &mut rig,
        "split toning lift gamma gain",
        &with(|s| {
            s.grading.enabled = true;
            s.grading.split_shadows = [0.3, 0.45, 0.7];
            s.grading.split_highlights = [0.75, 0.6, 0.35];
            s.grading.lift = [0.0, 0.0, 0.02];
            s.grading.gamma = [1.0, 1.05, 1.1];
            s.grading.gain = [1.1, 1.0, 0.9];
        }),
        1,
    );
    let mixed = changed(
        &mut rig,
        "channel mixer hue",
        &with(|s| {
            s.grading.enabled = true;
            s.grading.mixer_red = [0.0, 1.0, 0.0];
            s.grading.mixer_green = [1.0, 0.0, 0.0];
            s.grading.hue_shift = 0.4;
            s.grading.saturation = 0.6;
        }),
        1,
    );
    rig.sheet(
        "04_grading_warm_contrast_split_mixer",
        &[warm, punchy, split, mixed],
    );

    // Lens and film.
    let vignette = changed(
        &mut rig,
        "vignette",
        &with(|s| {
            s.vignette.enabled = true;
            s.vignette.intensity = 0.45;
            s.vignette.color = [0.1, 0.0, 0.15];
        }),
        1,
    );
    let grain = changed(
        &mut rig,
        "grain",
        &with(|s| {
            s.grain.enabled = true;
            s.grain.intensity = 0.6;
            s.grain.size = 3.0;
        }),
        1,
    );
    let chroma = changed(
        &mut rig,
        "chromatic aberration",
        &with(|s| {
            s.chromatic_aberration.enabled = true;
            s.chromatic_aberration.intensity = 1.0;
        }),
        1,
    );
    let lut = Lut3d::from_fn(33, |[r, g, b]| {
        // A teal-and-orange look: shadows toward teal, highlights toward orange.
        let level = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        [
            (r + 0.12 * (level - 0.4)).clamp(0.0, 1.0),
            (g + 0.02).clamp(0.0, 1.0),
            (b - 0.14 * (level - 0.45)).clamp(0.0, 1.0),
        ]
    });
    rig.post.set_lut(&rig.device, Some(&lut)).unwrap();
    let looked = changed(&mut rig, "lut", &PostSettings::default(), 1);
    rig.post
        .set_lut(&rig.device, Some(&Lut3d::identity(33)))
        .unwrap();
    let identity = rig.shoot(&PostSettings::default(), 1);
    assert!(
        difference(&base, &identity) < 0.6,
        "an identity LUT leaves the picture alone"
    );
    // A scene-referred LUT holding its own curve: here plain Reinhard over stops.
    let log_lut = Lut3d::from_fn(33, |rgb| {
        rgb.map(|x| {
            let linear = 0.18 * (-10.0 + 16.5 * x).exp2();
            let mapped = linear / (1.0 + linear);
            if mapped < 0.003_130_8 {
                mapped * 12.92
            } else {
                1.055 * mapped.powf(1.0 / 2.4) - 0.055
            }
        })
    });
    rig.post.set_lut(&rig.device, Some(&log_lut)).unwrap();
    let log_looked = rig.shoot(
        &with(|s| {
            s.tonemap.lut_space = LutSpace::SceneLog2 {
                min_ev: -10.0,
                max_ev: 6.5,
            };
        }),
        1,
    );
    rig.post.set_lut(&rig.device, None).unwrap();
    let reinhard_plain = rig.shoot(
        &with(|s| {
            s.tonemap.operator = TonemapOperator::Reinhard;
            s.tonemap.white_point = 1.0e4;
        }),
        1,
    );
    eprintln!(
        "scene-log LUT vs the curve it holds: {:.2}",
        difference(&log_looked, &reinhard_plain)
    );
    assert!(
        difference(&log_looked, &reinhard_plain) < 3.0,
        "a scene-log LUT reproduces its curve"
    );
    rig.sheet(
        "05_vignette_grain_chroma_lut",
        &[vignette, grain, chroma, looked],
    );

    // Anti-aliasing and sharpening, enlarged.
    let fxaa = changed(&mut rig, "fxaa", &with(|s| s.fxaa.enabled = true), 1);
    let sharp = changed(
        &mut rig,
        "sharpen",
        &with(|s| {
            s.sharpen.enabled = true;
            s.sharpen.strength = 1.0;
        }),
        1,
    );
    let both = changed(
        &mut rig,
        "fxaa + sharpen",
        &with(|s| {
            s.fxaa.enabled = true;
            s.sharpen.enabled = true;
        }),
        1,
    );
    rig.zoom(
        "06_zoom_off_fxaa_sharpen_both",
        &[base.clone(), fxaa, sharp, both],
        250,
        250,
        120,
        4,
    );
    let undithered = rig.shoot(&with(|s| s.dither.enabled = false), 1);
    rig.zoom(
        "06_zoom_dither_on_off",
        &[base.clone(), undithered],
        300,
        120,
        80,
        6,
    );

    // Depth-driven effects.
    let ao = changed(
        &mut rig,
        "ambient occlusion",
        &with(|s| {
            s.ambient_occlusion.enabled = true;
            s.ambient_occlusion.intensity = 1.5;
        }),
        1,
    );
    let outline = with(|s| s.outline.enabled = true);
    let outline_shot = changed(&mut rig, "outline", &outline, 1);
    let fog = changed(
        &mut rig,
        "fog",
        &with(|s| {
            s.fog.enabled = true;
            s.fog.density = 0.06;
            s.fog.color = [0.55, 0.6, 0.7];
        }),
        1,
    );
    let height_fog = changed(
        &mut rig,
        "height fog",
        &with(|s| {
            s.fog.enabled = true;
            s.fog.mode = FogMode::Linear;
            s.fog.start = 10.0;
            s.fog.end = 60.0;
            s.fog.max_opacity = 0.6;
            s.fog.height_density = 0.35;
            s.fog.height_falloff = 0.9;
            s.fog.sky_amount = 0.5;
            s.fog.color = [0.8, 0.7, 0.6];
        }),
        1,
    );
    rig.sheet(
        "07_ao_outline_fog_heightfog",
        &[ao.clone(), outline_shot.clone(), fog, height_fog],
    );
    rig.zoom("07_zoom_ao_off_on", &[base.clone(), ao], 330, 240, 200, 3);
    let thick = changed(
        &mut rig,
        "thick coloured outline",
        &with(|s| {
            s.outline.enabled = true;
            s.outline.thickness = 4.0;
            s.outline.color = [0.5, 0.02, 0.02];
            s.outline.fade_start = 8.0;
            s.outline.fade_end = 20.0;
        }),
        1,
    );

    // Stylised and gameplay effects.
    let radial = changed(
        &mut rig,
        "radial blur and speed lines",
        &with(|s| {
            s.radial_blur.enabled = true;
            s.radial_blur.strength = 0.25;
            s.radial_blur.line_intensity = 0.7;
        }),
        1,
    );
    let pixels = changed(
        &mut rig,
        "pixelate palette",
        &with(|s| {
            s.stylise.enabled = true;
            s.stylise.pixel_size = 8.0;
            s.stylise.palette = Palette::new(&[
                [0.02, 0.02, 0.05],
                [0.2, 0.05, 0.1],
                [0.6, 0.1, 0.05],
                [0.9, 0.5, 0.1],
                [0.95, 0.9, 0.5],
                [0.1, 0.3, 0.1],
                [0.2, 0.6, 0.3],
                [0.05, 0.1, 0.4],
                [0.2, 0.4, 0.9],
                [0.5, 0.8, 1.0],
                [0.3, 0.3, 0.3],
                [1.0, 1.0, 1.0],
            ]);
        }),
        1,
    );
    let ramp = changed(
        &mut rig,
        "luminance steps halftone",
        &with(|s| {
            s.stylise.enabled = true;
            s.stylise.pixel_size = 1.0;
            s.stylise.levels = 5;
            s.stylise.halftone = 0.8;
            s.stylise.scanlines = 0.0;
        }),
        1,
    );
    let fade_flash = changed(
        &mut rig,
        "fade and flash",
        &with(|s| {
            s.fade.amount = 0.5;
            s.fade.color = [0.0, 0.0, 0.1];
            s.flash.amount = 0.3;
            s.flash.color = [1.0, 0.2, 0.1];
        }),
        1,
    );
    rig.sheet(
        "08_radial_pixelpalette_halftone_fadeflash",
        &[radial, pixels, ramp, fade_flash],
    );
    let gameboy = changed(
        &mut rig,
        "four-tone ramp",
        &with(|s| {
            s.stylise.enabled = true;
            s.stylise.pixel_size = 6.0;
            s.stylise.palette_mode = PaletteMode::LuminanceSteps;
            s.stylise.palette = Palette::new(&[
                [0.005, 0.03, 0.01],
                [0.03, 0.12, 0.05],
                [0.25, 0.4, 0.1],
                [0.6, 0.75, 0.2],
            ]);
        }),
        1,
    );

    // Colour vision: what a deuteranope sees, and the corrected picture.
    let simulated = changed(
        &mut rig,
        "deuteranopia simulated",
        &with(|s| {
            s.color_blind.mode = ColorBlindMode::Deuteranopia;
            s.color_blind.simulate = true;
        }),
        1,
    );
    let corrected = changed(
        &mut rig,
        "deuteranopia corrected",
        &with(|s| {
            s.color_blind.mode = ColorBlindMode::Deuteranopia;
        }),
        1,
    );
    rig.sheet(
        "09_outline_thick_fourtone_deutan_sim_corrected",
        &[thick, gameboy, simulated, corrected],
    );

    // Depth of field and motion blur.
    let dof = changed(
        &mut rig,
        "depth of field",
        &with(|s| {
            s.depth_of_field.enabled = true;
            s.depth_of_field.focus_distance = 9.0;
            s.depth_of_field.aperture = 1.4;
            s.depth_of_field.focal_length = 85.0;
            s.depth_of_field.max_blur = 16.0;
        }),
        1,
    );
    let near_focus = changed(
        &mut rig,
        "near focus",
        &with(|s| {
            s.depth_of_field.enabled = true;
            s.depth_of_field.focus_distance = 4.2;
            s.depth_of_field.aperture = 1.4;
            s.depth_of_field.focal_length = 85.0;
            s.depth_of_field.max_blur = 16.0;
        }),
        1,
    );
    let tilt = changed(
        &mut rig,
        "tilt shift",
        &with(|s| {
            s.depth_of_field.enabled = true;
            s.depth_of_field.mode = FocusMode::TiltShift {
                center: 0.55,
                half_width: 0.08,
            };
            s.depth_of_field.max_blur = 14.0;
        }),
        1,
    );
    let motion = changed(
        &mut rig,
        "motion blur",
        &with(|s| {
            s.motion_blur.enabled = true;
            s.motion_blur.shutter = 1.0;
            s.motion_blur.samples = 16;
        }),
        1,
    );
    rig.sheet(
        "10_dof_far_near_tiltshift_motion",
        &[dof, near_focus, tilt, motion],
    );

    // Streaks, fog lit from behind, and one colour kept.
    let lens = changed(
        &mut rig,
        "streaks lens",
        &with(|s| s.streaks.enabled = true),
        1,
    );
    let wet = changed(
        &mut rig,
        "streaks wet road",
        &with(|s| {
            s.bloom.enabled = true;
            s.streaks.enabled = true;
            s.streaks.direction = [0.0, 1.0];
            s.streaks.both_ways = false;
            s.streaks.length = 320.0;
            s.streaks.intensity = 0.8;
            s.streaks.tint = [1.0, 0.7, 0.4];
        }),
        1,
    );
    let scatter = changed(
        &mut rig,
        "fog scatter",
        &with(|s| {
            s.fog.enabled = true;
            s.fog.density = 0.05;
            s.fog.sky_amount = 1.0;
            s.fog.scatter_amount = 1.0;
            s.fog.scatter_color = [1.6, 1.1, 0.5];
            s.fog.scatter_direction = [0.5, -0.25, 1.0];
            s.fog.scatter_exponent = 6.0;
        }),
        1,
    );
    let accent = changed(
        &mut rig,
        "accent isolation",
        &with(|s| {
            s.grading.enabled = true;
            s.grading.accent_isolation = 1.0;
            s.grading.accent_hue = 0.0;
        }),
        1,
    );
    rig.sheet(
        "12_streaks_lens_wet_fogscatter_accent",
        &[lens, wet, scatter, accent],
    );

    // Lens distortion both ways, and a look halfway between two others.
    let barrel = changed(
        &mut rig,
        "lens barrel",
        &with(|s| {
            s.lens_distortion.enabled = true;
            s.lens_distortion.intensity = 0.6;
        }),
        1,
    );
    let pincushion = changed(
        &mut rig,
        "lens pincushion",
        &with(|s| {
            s.lens_distortion.enabled = true;
            s.lens_distortion.intensity = -0.6;
        }),
        1,
    );
    let night = with(|s| {
        s.exposure.ev = -1.5;
        s.bloom.enabled = true;
        s.bloom.intensity = 1.0;
        s.grading.enabled = true;
        s.grading.temperature = -0.6;
        s.grading.saturation = 0.6;
        s.vignette.enabled = true;
        s.fog.enabled = true;
        s.fog.color = [0.05, 0.08, 0.15];
        s.fog.density = 0.04;
        s.fog.sky_amount = 0.8;
    });
    let night_shot = changed(&mut rig, "night look", &night, 1);
    let halfway = changed(
        &mut rig,
        "halfway to night",
        &PostSettings::default().blend(&night, 0.5),
        1,
    );
    // A lens-dirt mask: soft smudges that only show where bloom shines.
    let (dirt_w, dirt_h) = (160_u32, 90_u32);
    let mut dirt_pixels = Vec::with_capacity((dirt_w * dirt_h * 4) as usize);
    for y in 0..dirt_h {
        for x in 0..dirt_w {
            let (u, v) = (x as f32 / dirt_w as f32, y as f32 / dirt_h as f32);
            let mut level = 0.0_f32;
            for (cx, cy, radius) in [
                (0.2, 0.3, 0.12),
                (0.62, 0.35, 0.2),
                (0.8, 0.7, 0.15),
                (0.4, 0.75, 0.1),
            ] {
                let distance = ((u - cx) * 1.78).hypot(v - cy);
                level = level.max(1.0 - (distance / radius).min(1.0));
            }
            let byte = (level * level * 255.0) as u8;
            dirt_pixels.extend_from_slice(&[byte, byte, byte, 255]);
        }
    }
    let dirt = rig
        .device
        .create_image(&ImageDesc::texture(
            Format::Rgba8Unorm,
            Extent {
                width: dirt_w,
                height: dirt_h,
            },
        ))
        .unwrap();
    dirt.write(renew_rhi::ImageRegion::level(&dirt, 0, 0), &dirt_pixels)
        .unwrap();
    rig.post.set_dirt_mask(Some(&dirt));
    let dirty = changed(
        &mut rig,
        "bloom lens dirt",
        &with(|s| {
            s.bloom.enabled = true;
            s.bloom.scatter = 0.9;
            s.bloom.dirt_intensity = 6.0;
        }),
        1,
    );
    rig.post.set_dirt_mask(None);
    rig.save("14_bloom_lens_dirt", WIDTH, HEIGHT, &dirty);

    rig.sheet(
        "13_barrel_pincushion_night_halfway",
        &[barrel, pincushion, night_shot, halfway],
    );

    // Four whole looks built from the general effects, to see that the
    // parameters reach them: a misty dusk through an authored LUT, an
    // inked toon picture, a wet night street, an arcade racer at speed.
    // The LUT is read from the `.cube` file named by RENEW_POST_LUT when
    // that is set (a scene-referred LUT over -10..+6.5 stops); otherwise
    // the built-in AgX operator stands in.
    let authored = std::env::var_os("RENEW_POST_LUT").map(|path| {
        let text = std::fs::read_to_string(&path).unwrap();
        let lut = Lut3d::parse_cube(&text).unwrap();
        eprintln!(
            "authored LUT: {} entries per axis from {}",
            lut.size(),
            path.display()
        );
        lut
    });
    rig.post.set_lut(&rig.device, authored.as_ref()).unwrap();
    let dusk = changed(
        &mut rig,
        "look misty dusk",
        &with(|s| {
            if authored.is_some() {
                s.tonemap.lut_space = LutSpace::SceneLog2 {
                    min_ev: -10.0,
                    max_ev: 6.5,
                };
            } else {
                s.tonemap.operator = TonemapOperator::AgX;
            }
            s.exposure.ev = -0.3;
            s.fog.enabled = true;
            s.fog.mode = FogMode::Linear;
            s.fog.start = 6.0;
            s.fog.end = 34.0;
            s.fog.max_opacity = 0.7;
            s.fog.color = [0.55, 0.5, 0.6];
            s.fog.sky_amount = 1.0;
            s.bloom.enabled = true;
            s.bloom.threshold = 0.9;
            s.bloom.intensity = 0.5;
            s.grading.enabled = true;
            s.grading.split_shadows = [0.4, 0.45, 0.65];
            s.grading.split_highlights = [0.7, 0.58, 0.42];
            s.grading.contrast = 1.08;
            s.vignette.enabled = true;
            s.vignette.intensity = 0.22;
        }),
        1,
    );
    rig.post.set_lut(&rig.device, None).unwrap();
    let inked = changed(
        &mut rig,
        "look inked toon",
        &with(|s| {
            s.tonemap.operator = TonemapOperator::Neutral;
            s.outline.enabled = true;
            s.outline.thickness = 3.0;
            s.outline.color = [0.03, 0.025, 0.035];
            s.grading.enabled = true;
            s.grading.saturation = 1.25;
            s.stylise.enabled = true;
            s.stylise.pixel_size = 1.0;
            s.stylise.levels = 6;
            s.stylise.dither = 0.0;
            s.fxaa.enabled = true;
        }),
        1,
    );
    let wet_night = changed(
        &mut rig,
        "look wet night",
        &with(|s| {
            s.exposure.ev = -2.2;
            s.bloom.enabled = true;
            s.bloom.threshold = 0.6;
            s.bloom.intensity = 0.9;
            s.bloom.scatter = 0.85;
            s.streaks.enabled = true;
            s.streaks.threshold = 0.6;
            s.streaks.direction = [0.0, 1.0];
            s.streaks.both_ways = false;
            s.streaks.length = 380.0;
            s.streaks.intensity = 1.2;
            s.streaks.tint = [1.0, 0.75, 0.5];
            s.fog.enabled = true;
            s.fog.color = [0.02, 0.03, 0.06];
            s.fog.density = 0.03;
            s.fog.height_density = 0.12;
            s.fog.height_falloff = 0.6;
            s.fog.sky_amount = 1.0;
            s.grading.enabled = true;
            s.grading.split_shadows = [0.3, 0.42, 0.7];
            s.grading.accent_isolation = 0.7;
            s.grading.accent_hue = 0.07;
            s.grading.accent_range = 0.09;
            s.vignette.enabled = true;
            s.grain.enabled = true;
            s.grain.intensity = 0.25;
        }),
        1,
    );
    let racer = changed(
        &mut rig,
        "look arcade racer",
        &with(|s| {
            s.tonemap.operator = TonemapOperator::Neutral;
            s.bloom.enabled = true;
            s.bloom.threshold = 0.85;
            s.bloom.intensity = 0.45;
            s.grading.enabled = true;
            s.grading.contrast = 1.15;
            s.grading.saturation = 1.3;
            s.grading.gain = [1.05, 1.0, 0.95];
            s.vignette.enabled = true;
            s.vignette.roundness = 0.6;
            s.radial_blur.enabled = true;
            s.radial_blur.strength = 0.08;
            s.radial_blur.inner_radius = 0.3;
            s.radial_blur.line_intensity = 0.5;
            s.radial_blur.line_start = 0.5;
            s.chromatic_aberration.enabled = true;
            s.outline.enabled = true;
            s.outline.color = [0.02, 0.03, 0.08];
            s.fxaa.enabled = true;
        }),
        1,
    );
    rig.sheet(
        "15_looks_dusk_inked_wetnight_racer",
        &[dusk, inked, wet_night, racer],
    );

    // Everything at once: the longest chain the stack can build.
    let everything = with(|s| {
        s.exposure.mode = ExposureMode::Automatic;
        s.exposure.compensation = -0.5;
        s.bloom.enabled = true;
        s.bloom.levels = 7;
        s.streaks.enabled = true;
        s.grading.enabled = true;
        s.grading.contrast = 1.1;
        s.vignette.enabled = true;
        s.grain.enabled = true;
        s.chromatic_aberration.enabled = true;
        s.fxaa.enabled = true;
        s.sharpen.enabled = true;
        s.ambient_occlusion.enabled = true;
        s.outline.enabled = true;
        s.fog.enabled = true;
        s.depth_of_field.enabled = true;
        s.depth_of_field.focus_distance = 9.0;
        s.motion_blur.enabled = true;
        s.motion_blur.shutter = 0.3;
        s.stylise.enabled = true;
        s.stylise.pixel_size = 1.0;
        s.stylise.scanlines = 0.15;
    });
    let full = changed(&mut rig, "everything", &everything, 3);
    // 34 at 1080 lines; this 540-line scene gets one bloom level fewer.
    assert_eq!(rig.post.pass_count(), 32);

    // The remaining variants of effects already shown.
    let tritan = changed(
        &mut rig,
        "tritanopia simulated",
        &with(|s| {
            s.color_blind.mode = ColorBlindMode::Tritanopia;
            s.color_blind.simulate = true;
        }),
        1,
    );
    let protan = changed(
        &mut rig,
        "protanopia corrected",
        &with(|s| s.color_blind.mode = ColorBlindMode::Protanopia),
        1,
    );
    let ramp_scan = changed(
        &mut rig,
        "luminance ramp and scanlines",
        &with(|s| {
            s.stylise.enabled = true;
            s.stylise.pixel_size = 1.0;
            s.stylise.dither = 0.0;
            s.stylise.palette_mode = PaletteMode::LuminanceRamp;
            s.stylise.palette = Palette::new(&[
                [0.01, 0.0, 0.05],
                [0.3, 0.02, 0.2],
                [0.9, 0.3, 0.05],
                [1.0, 0.9, 0.5],
            ]);
            s.stylise.scanlines = 0.35;
        }),
        1,
    );
    let wall_fog = changed(
        &mut rig,
        "fog squared, centre metering",
        &with(|s| {
            s.fog.enabled = true;
            s.fog.mode = FogMode::ExponentialSquared;
            s.fog.density = 0.06;
            s.exposure.mode = ExposureMode::Automatic;
            s.exposure.metering = Metering::CenterWeighted;
        }),
        2,
    );
    rig.sheet(
        "18_tritan_protan_ramp_scanlines_fogsquared",
        &[tritan, protan, ramp_scan, wall_fog],
    );

    // The views a developer tunes by: depth, occlusion alone, glow alone.
    let depth_view = changed(
        &mut rig,
        "view depth",
        &with(|s| s.debug_view = DebugView::Depth),
        1,
    );
    let ao_view = changed(
        &mut rig,
        "view occlusion",
        &with(|s| {
            s.ambient_occlusion.enabled = true;
            s.debug_view = DebugView::AmbientOcclusion;
        }),
        1,
    );
    let glow_view = changed(
        &mut rig,
        "view glow",
        &with(|s| {
            s.bloom.enabled = true;
            s.streaks.enabled = true;
            s.debug_view = DebugView::Glow;
        }),
        1,
    );
    // Occlusion strength is a property of the scene, not of the tap
    // count: a quality setting that takes more taps must not darken the
    // look. Mean darkness of the occlusion view, 255 being open.
    let darkness = |rig: &mut Rig, samples: u32| {
        let view = rig.shoot(
            &with(|s| {
                s.ambient_occlusion.enabled = true;
                s.ambient_occlusion.samples = samples;
                s.debug_view = DebugView::AmbientOcclusion;
            }),
            1,
        );
        let total: f32 = view
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| 255.0 - f32::from(p[0]))
            .sum();
        total / (view.len() / 4) as f32
    };
    let by_taps: Vec<(u32, f32)> = [6, 8, 12, 16, 24, 32]
        .into_iter()
        .map(|samples| (samples, darkness(&mut rig, samples)))
        .collect();
    println!("occlusion darkness by taps: {by_taps:?}");
    let densest = by_taps[by_taps.len() - 1].1;
    for (samples, dark) in &by_taps {
        assert!(
            (dark - densest).abs() <= 0.12 * densest,
            "{samples} taps darken by {dark}, 32 taps by {densest}"
        );
    }
    rig.sheet(
        "17_views_depth_occlusion_glow",
        &[depth_view, ao_view, glow_view],
    );

    // The same look with the scene rendered at half and at one and a
    // half times the output's size: lengths are authored against the
    // picture, so the look should hold.
    let scaled_look = with(|s| {
        s.bloom.enabled = true;
        s.outline.enabled = true;
        s.outline.thickness = 4.0;
        s.ambient_occlusion.enabled = true;
        s.depth_of_field.enabled = true;
        s.depth_of_field.focus_distance = 9.0;
        s.depth_of_field.aperture = 1.4;
        s.depth_of_field.focal_length = 85.0;
        s.fxaa.enabled = true;
    });
    let native = rig.shoot(&scaled_look, 1);
    rig.rescale(WIDTH / 2, HEIGHT / 2);
    let half = rig.shoot(&scaled_look, 1);
    rig.rescale(WIDTH * 3 / 2, HEIGHT * 3 / 2);
    let more = rig.shoot(&scaled_look, 1);
    rig.rescale(WIDTH, HEIGHT);
    let drift_half = difference(&native, &half);
    let drift_more = difference(&native, &more);
    eprintln!("render scale drift: half {drift_half:.2}, one and a half {drift_more:.2}");
    assert!(
        drift_half < 6.0 && drift_more < 4.0,
        "{drift_half} {drift_more}"
    );
    rig.sheet(
        "16_render_scale_native_half_oneandhalf",
        &[native, half, more],
    );

    // An orthographic camera looking down at an angle: every depth-driven
    // effect reads position through the same inverse projection, so the
    // chain should not care what kind of projection it is.
    let aspect = WIDTH as f32 / HEIGHT as f32;
    let ortho = Mat4::orthographic(-7.0 * aspect, 7.0 * aspect, -7.0, 7.0, 0.1, 90.0);
    let high = Mat4::look_at(
        Vec3::new(14.0, 16.0, 16.0),
        Vec3::new(0.0, 0.5, -4.0),
        Vec3::Y,
    );
    let high_earlier = Mat4::look_at(
        Vec3::new(13.4, 16.0, 16.0),
        Vec3::new(-0.6, 0.5, -4.0),
        Vec3::Y,
    );
    let (perspective_view, perspective) = (rig.camera.view, rig.camera.projection);
    let perspective_earlier = rig.camera.previous_view_projection;
    rig.set_camera(high, high_earlier, ortho);
    let ortho_plain = rig.shoot(&PostSettings::default(), 1);
    let ortho_depth = rig.shoot(
        &with(|s| {
            s.ambient_occlusion.enabled = true;
            s.ambient_occlusion.intensity = 1.5;
            s.outline.enabled = true;
            s.fog.enabled = true;
            s.fog.mode = FogMode::Linear;
            s.fog.start = 22.0;
            s.fog.end = 55.0;
            s.fog.max_opacity = 0.8;
        }),
        1,
    );
    let ortho_tilt = rig.shoot(
        &with(|s| {
            s.depth_of_field.enabled = true;
            s.depth_of_field.mode = FocusMode::TiltShift {
                center: 0.5,
                half_width: 0.1,
            };
            s.depth_of_field.max_blur = 14.0;
            s.bloom.enabled = true;
        }),
        1,
    );
    let ortho_motion = rig.shoot(
        &with(|s| {
            s.motion_blur.enabled = true;
            s.motion_blur.shutter = 1.0;
            s.depth_of_field.enabled = true;
            s.depth_of_field.focus_distance = 26.0;
            s.depth_of_field.aperture = 0.5;
            s.depth_of_field.focal_length = 200.0;
        }),
        1,
    );
    assert!(difference(&ortho_plain, &ortho_depth) > 0.5);
    // Silhouette ink (the depth test alone) must not depend on where the
    // clip planes are: the picture is the same, only raw depth changes.
    let silhouettes = with(|s| {
        s.outline.enabled = true;
        s.outline.normal_threshold = 2.0;
    });
    let mut ink = Vec::new();
    // Both ranges hold the whole scene, so the pictures are the same.
    for far in [400.0, 2000.0] {
        let clip = Mat4::orthographic(-7.0 * aspect, 7.0 * aspect, -7.0, 7.0, 0.1, far);
        rig.set_camera(high, high_earlier, clip);
        let plain = rig.shoot(&PostSettings::default(), 1);
        let inked = rig.shoot(&silhouettes, 1);
        let count = inked
            .iter()
            .zip(&plain)
            .step_by(4)
            .filter(|(a, b)| i32::from(**b) - i32::from(**a) > 60)
            .count();
        ink.push(count);
    }
    assert!(
        ink[0] > 1000 && ink[0].abs_diff(ink[1]) * 10 < ink[0],
        "orthographic silhouettes follow the clip range: {ink:?} inked pixels"
    );
    rig.set_camera(high, high_earlier, ortho);
    rig.sheet(
        "19_orthographic_plain_ao_outline_fog_tiltshift_motion_dof",
        &[ortho_plain, ortho_depth, ortho_tilt, ortho_motion],
    );
    rig.camera = PostCamera {
        projection: perspective,
        view: perspective_view,
        previous_view_projection: perspective_earlier,
    };
    rig.set_camera(perspective_view, perspective_view, perspective);
    rig.camera.previous_view_projection = perspective_earlier;

    // Without a normal image, and without depth at all.
    rig.bind(true, false);
    let outline_from_depth = changed(&mut rig, "outline from depth", &outline, 1);
    let ao_from_depth = changed(
        &mut rig,
        "ao from depth",
        &with(|s| {
            s.ambient_occlusion.enabled = true;
            s.ambient_occlusion.intensity = 1.5;
        }),
        1,
    );
    // Normals rebuilt from depth draw no line along the picture border:
    // the last two rows and columns look as they do with the normal image
    // (the floor's depth runs into the bottom edge; past the border the
    // clamped depth once read as a step and inked it).
    let border_green = |pixels: &[u8], rows: bool, from: u32| {
        let (count, across) = if rows {
            (HEIGHT, WIDTH)
        } else {
            (WIDTH, HEIGHT)
        };
        let at = |line: u32, i: u32| {
            if rows {
                pixel(pixels, i, line)
            } else {
                pixel(pixels, line, i)
            }
        };
        let lines = [from, from + 1].map(|l| l.min(count - 1));
        let total: f32 = lines
            .iter()
            .flat_map(|line| (0..across).map(move |i| (*line, i)))
            .map(|(line, i)| f32::from(at(line, i)[1]))
            .sum();
        total / (2 * across) as f32
    };
    for (edge, rows, from) in [
        ("bottom", true, HEIGHT - 2),
        ("top", true, 0),
        ("left", false, 0),
        ("right", false, WIDTH - 2),
    ] {
        let rebuilt = border_green(&outline_from_depth, rows, from);
        let given = border_green(&outline_shot, rows, from);
        assert!(
            (rebuilt - given).abs() < 6.0,
            "{edge} border: green {rebuilt} with normals from depth, {given} with the normal image"
        );
    }
    rig.sheet(
        "11_everything_outline_nonormals_ao_nonormals",
        &[full, outline_from_depth, ao_from_depth, outline_shot],
    );
    rig.bind(false, false);
    let no_depth = rig.shoot(&everything, 2);
    assert!(
        rig.post.pass_count() < 30,
        "depth effects are skipped without a depth image"
    );
    drop(no_depth);
}
