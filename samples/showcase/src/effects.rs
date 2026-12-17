//! Particle effects inside the scene renderer's frame: a render
//! extension that owns the effect instances and ribbons of a scene and
//! draws them with `renew-particles`' frame-path drawer. Mesh particles
//! go into the opaque phase, ribbons and quads into the transparent
//! phase against the scene's depth (soft particles).

use renew_app::rhi::{Device, Extent, MeshDesc, builtin};
use renew_math::Vec3;
use renew_particles::{
    AtlasDesc, EffectDrawer, EffectInstance, Environment, FrameDepth, PackLimits, Ribbon,
    ViewParams, library,
};
use renew_render::{
    FrameWrites, Phase, PhaseItems, RenderError, RenderExtension, Renderer, SceneDepth, ViewContext,
};

/// The effects a scene shows, and the drawer that puts them on screen.
/// Kept as a resource; the app framework's render plugin lends it to
/// the renderer every frame.
pub(crate) struct Effects {
    drawer: EffectDrawer,
    /// Effect instances, updated by the scene.
    pub(crate) instances: Vec<EffectInstance>,
    /// Free-standing ribbons, updated by the scene.
    pub(crate) ribbons: Vec<Ribbon>,
    depth_generation: Option<u32>,
}

/// Turns a particle renderer error into the scene renderer's own.
fn render_error(error: renew_particles::ParticleRenderError) -> RenderError {
    match error {
        renew_particles::ParticleRenderError::Pipeline(error) => RenderError::Pipeline(error),
        renew_particles::ParticleRenderError::Texture(error)
        | renew_particles::ParticleRenderError::Buffer(error) => RenderError::Device(error),
        _ => RenderError::InvalidHandle("particle renderer"),
    }
}

impl Effects {
    /// Builds the drawer for `renderer`'s transparent phase, with the
    /// effect library's atlas and its chunk mesh.
    pub(crate) fn new(device: &Device, renderer: &Renderer) -> Result<Self, RenderError> {
        let atlas = library::atlas();
        let chunk = device
            .create_mesh(&MeshDesc::new(
                &library::chunk_vertices(),
                builtin::MESH_STRIDE,
                &library::chunk_indices(),
            ))
            .map_err(RenderError::Device)?;
        let drawer = EffectDrawer::new(
            device,
            renderer.phase_format(Phase::Transparent),
            FrameDepth::Test(Renderer::DEPTH_FORMAT),
            &PackLimits::default(),
            &[AtlasDesc::new(
                Extent {
                    width: library::ATLAS_SIZE,
                    height: library::ATLAS_SIZE,
                },
                &atlas,
            )],
            vec![chunk],
        )
        .map_err(render_error)?;
        Ok(Self {
            drawer,
            instances: Vec::new(),
            ribbons: Vec::new(),
            depth_generation: None,
        })
    }

    /// Advances every instance and ribbon by `dt` seconds.
    pub(crate) fn update(&mut self, dt: f32, environment: &Environment<'_>) {
        for instance in &mut self.instances {
            instance.update(dt, environment);
        }
        for ribbon in &mut self.ribbons {
            ribbon.update(dt);
        }
    }
}

impl RenderExtension for Effects {
    fn scene_depth(&mut self, device: &Device, depth: &SceneDepth<'_>) -> Result<(), RenderError> {
        if self.depth_generation != Some(depth.generation) {
            self.drawer
                .set_scene_depth(device, depth.image)
                .map_err(render_error)?;
            self.depth_generation = Some(depth.generation);
        }
        Ok(())
    }

    fn prepare(&mut self, _device: &Device, view: &ViewContext) -> Result<(), RenderError> {
        if view.sequence == 0 {
            self.drawer.begin_frame();
        }
        #[allow(clippy::cast_precision_loss, reason = "pixel sizes")]
        let size = [view.target_size[0] as f32, view.target_size[1] as f32];
        let params = ViewParams {
            view_projection: view.view_projection,
            projection: view.projection,
            camera_position: view.camera_position,
            camera_right: view.camera_right,
            camera_up: view.camera_up,
            camera_forward: view.camera_forward,
            target_size: size,
            sun_direction: if view.sun_direction == Vec3::ZERO {
                Vec3::new(0.0, -1.0, 0.0)
            } else {
                view.sun_direction
            },
            sun_color: view.sun_color,
            ambient: view.ambient,
        };
        self.drawer.begin(&params);
        for ribbon in &self.ribbons {
            self.drawer.add_ribbon(ribbon);
        }
        for instance in &self.instances {
            self.drawer.add_instance(instance);
        }
        self.drawer.flush();
        Ok(())
    }

    fn contribute(&mut self, phase: Phase, _view: &ViewContext, out: &mut PhaseItems<'_>) {
        match phase {
            Phase::Opaque => self.drawer.for_each_mesh_draw(|draw| out.push(draw)),
            Phase::Transparent => self.drawer.for_each_draw(|draw| out.push(draw)),
            Phase::Overlay => {}
        }
    }

    fn writes<'a>(&'a self, out: &mut FrameWrites<'_, 'a>) {
        self.drawer.for_each_write(|write| out.push(write));
    }
}
