//! What an effect is: plain data describing emitters, their modules and
//! ribbons. Nothing here simulates or draws; the runtime types read
//! these descriptions, and [`crate::Effect::to_bytes`] saves them.
//!
//! Units throughout: metres, seconds, radians. Colours are linear RGBA
//! with straight alpha. A shape's own axis is its local **+Y**.

use renew_curve::{Curve, Gradient, MinMaxCurve, MinMaxGradient};
use renew_math::Color;

/// Which frame particles live in once born.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SimulationSpace {
    /// Particles are left behind in the world as the emitter moves.
    #[default]
    World,
    /// Particles move and turn with the emitter.
    Local,
}

/// A burst: a batch of particles at a moment of the emitter's cycle,
/// optionally repeated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Burst {
    /// When in the cycle the first batch fires, in seconds.
    pub time: f32,
    /// Fewest and most particles per batch, drawn uniformly.
    pub count: (u32, u32),
    /// How many batches fire per cycle; zero repeats until the cycle
    /// ends.
    pub cycles: u32,
    /// Seconds between repeated batches.
    pub interval: f32,
    /// Chance each batch fires at all, `0.0..=1.0`.
    pub probability: f32,
}

impl Default for Burst {
    fn default() -> Self {
        Self {
            time: 0.0,
            count: (10, 10),
            cycles: 1,
            interval: 0.1,
            probability: 1.0,
        }
    }
}

impl Burst {
    /// One batch of exactly `count` particles at `time` seconds.
    #[must_use]
    pub fn once(time: f32, count: u32) -> Self {
        Self {
            time,
            count: (count, count),
            ..Self::default()
        }
    }
}

/// When and how many particles an emitter makes.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnDesc {
    /// Particles per second; a curve reads the emitter's progress
    /// through its cycle.
    pub rate_over_time: MinMaxCurve,
    /// Particles per metre the emitter moves.
    pub rate_over_distance: f32,
    /// Batches at fixed moments of the cycle.
    pub bursts: Vec<Burst>,
}

impl Default for SpawnDesc {
    fn default() -> Self {
        Self {
            rate_over_time: MinMaxCurve::Constant(0.0),
            rate_over_distance: 0.0,
            bursts: Vec::new(),
        }
    }
}

/// A caller-supplied place to spawn: a position on some surface and
/// the direction leaving it, both in the emitter's local frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfacePoint {
    /// Where the particle is born.
    pub position: [f32; 3],
    /// The direction it leaves in; need not be unit length.
    pub normal: [f32; 3],
}

/// Where in the emitter's local frame particles are born, and which
/// way each one initially faces.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum SpawnShape {
    /// At the origin, heading along +Y.
    #[default]
    Point,
    /// In a ball, heading outward. `thickness` is the fraction of the
    /// radius that spawns: `1.0` the whole volume, `0.0` the shell.
    Sphere {
        /// Radius of the ball.
        radius: f32,
        /// Spawning fraction of the radius, measured from the surface.
        thickness: f32,
    },
    /// The +Y half of a ball, heading outward.
    Hemisphere {
        /// Radius of the ball.
        radius: f32,
        /// Spawning fraction of the radius, measured from the surface.
        thickness: f32,
    },
    /// A cone opening along +Y from a disc at the origin: particles at
    /// the disc's centre head straight up, those at its rim lean out by
    /// `angle`. A zero `radius` fans directions from one point.
    Cone {
        /// Half-angle of the cone.
        angle: f32,
        /// Radius of the base disc.
        radius: f32,
        /// How far along the cone particles may be born; zero spawns on
        /// the base only.
        length: f32,
    },
    /// An axis-aligned box centred on the origin, heading along +Y.
    Box {
        /// Half the box's size on each axis.
        half_extents: [f32; 3],
        /// Spawn on the faces only rather than throughout.
        shell: bool,
    },
    /// A disc in the XZ plane, heading radially outward. A `thickness`
    /// of zero is a ring.
    Circle {
        /// Radius of the disc.
        radius: f32,
        /// Spawning fraction of the radius, measured from the rim.
        thickness: f32,
        /// How much of the circle spawns, `TAU` for all of it.
        arc: f32,
    },
    /// A segment along X centred on the origin, heading along +Y.
    Line {
        /// The segment's full length.
        length: f32,
    },
    /// Caller-supplied surface points, one chosen at random per
    /// particle, heading along its normal.
    Points(Vec<SurfacePoint>),
}

/// What a particle is born with.
#[derive(Clone, Debug, PartialEq)]
pub struct InitDesc {
    /// Seconds the particle lives.
    pub lifetime: MinMaxCurve,
    /// Speed along its initial direction, metres per second.
    pub speed: MinMaxCurve,
    /// Width in metres — and height too, unless `size_y` says
    /// otherwise.
    pub size: MinMaxCurve,
    /// Height in metres for particles that are not square.
    pub size_y: Option<MinMaxCurve>,
    /// Angle about the view axis at birth.
    pub rotation: MinMaxCurve,
    /// Spin, radians per second.
    pub angular_velocity: MinMaxCurve,
    /// Colour at birth.
    pub color: MinMaxGradient,
    /// Half-angle of a cone of random deviation around the shape's
    /// direction; `PI` scatters over the whole sphere.
    pub spread: f32,
    /// Blend from the shape's direction (`0.0`) to a fully random one
    /// (`1.0`).
    pub randomize_direction: f32,
    /// Fraction of the emitter's own velocity a particle starts with
    /// (world space only).
    pub inherit_velocity: f32,
    /// A velocity every particle starts with on top of its direction
    /// and speed, in the emitter's axes.
    pub velocity: [f32; 3],
    /// Chance a particle's rotation and spin are mirrored, `0.0..=1.0`.
    pub flip_rotation: f32,
}

impl Default for InitDesc {
    fn default() -> Self {
        Self {
            lifetime: MinMaxCurve::Constant(1.0),
            speed: MinMaxCurve::Constant(1.0),
            size: MinMaxCurve::Constant(0.1),
            size_y: None,
            rotation: MinMaxCurve::Constant(0.0),
            angular_velocity: MinMaxCurve::Constant(0.0),
            color: MinMaxGradient::Color(Color::WHITE),
            spread: 0.0,
            randomize_direction: 0.0,
            inherit_velocity: 0.0,
            velocity: [0.0; 3],
            flip_rotation: 0.0,
        }
    }
}

/// How a particle changes as it ages. Every curve reads the particle's
/// age over its lifetime; `None` leaves the property alone.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OverLifetime {
    /// Multiplies the birth colour, channel by channel.
    pub color: Option<MinMaxGradient>,
    /// Multiplies alpha on top of `color`.
    pub alpha: Option<MinMaxCurve>,
    /// Multiplies the birth size on both axes.
    pub size: Option<MinMaxCurve>,
    /// Multiplies width only.
    pub size_x: Option<MinMaxCurve>,
    /// Multiplies height only.
    pub size_y: Option<MinMaxCurve>,
    /// A velocity added to the particle's motion on each axis of the
    /// simulation space, metres per second. Moves the particle without
    /// changing the velocity forces act on.
    pub velocity: Option<[MinMaxCurve; 3]>,
    /// Multiplies how fast the particle moves along its velocity.
    pub speed: Option<MinMaxCurve>,
    /// Added to the particle's spin, radians per second.
    pub angular_velocity: Option<MinMaxCurve>,
}

/// Size and colour driven by how fast a particle is moving, on top of
/// what its age gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct BySpeed {
    /// The speeds, in metres per second, mapped to the start and end of
    /// the curves below; slower and faster particles hold the ends.
    pub range: (f32, f32),
    /// Multiplies the colour.
    pub color: Option<Gradient>,
    /// Multiplies the size.
    pub size: Option<Curve<f32>>,
}

impl Default for BySpeed {
    fn default() -> Self {
        Self {
            range: (0.0, 1.0),
            color: None,
            size: None,
        }
    }
}

/// A swirl around an axis: tangential, inward and axial acceleration
/// that fades out with distance from the axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vortex {
    /// A point on the axis, relative to the emitter.
    pub position: [f32; 3],
    /// The axis direction, in the emitter's axes.
    pub axis: [f32; 3],
    /// Acceleration around the axis, counter-clockwise seen from its
    /// tip, metres per second squared.
    pub swirl: f32,
    /// Acceleration toward the axis.
    pub pull: f32,
    /// Acceleration along the axis.
    pub lift: f32,
    /// Distance from the axis at which the vortex has faded to nothing;
    /// zero never fades.
    pub radius: f32,
}

impl Default for Vortex {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            axis: [0.0, 1.0, 0.0],
            swirl: 1.0,
            pull: 0.0,
            lift: 0.0,
            radius: 0.0,
        }
    }
}

/// A point that pulls particles toward it (or, with negative strength,
/// pushes them away).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attractor {
    /// Where it is: relative to the emitter when part of an effect,
    /// world space when supplied through the environment.
    pub position: [f32; 3],
    /// Acceleration toward the point, metres per second squared.
    pub strength: f32,
    /// Range beyond which it does nothing, fading linearly to there;
    /// zero is unlimited and unfaded.
    pub radius: f32,
    /// Particles closer than this die.
    pub kill_radius: f32,
}

impl Default for Attractor {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            strength: 1.0,
            radius: 0.0,
            kill_radius: 0.0,
        }
    }
}

/// Curl-noise turbulence: a divergence-free flow field that swirls
/// particles without bunching them.
#[derive(Clone, Debug, PartialEq)]
pub struct Turbulence {
    /// Acceleration the field applies, metres per second squared.
    pub strength: f32,
    /// Spatial frequency: swirls per metre.
    pub frequency: f32,
    /// How fast the field drifts through itself, noise cells per second.
    pub scroll: f32,
    /// Layers of detail, each twice the frequency and half the strength
    /// of the last; one to four.
    pub octaves: u32,
    /// Scales the strength over the particle's life.
    pub over_life: Option<MinMaxCurve>,
}

impl Default for Turbulence {
    fn default() -> Self {
        Self {
            strength: 1.0,
            frequency: 0.5,
            scroll: 0.2,
            octaves: 1,
            over_life: None,
        }
    }
}

/// A cap on speed that eases particles down to it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeedLimit {
    /// The limit over the particle's life, metres per second.
    pub limit: MinMaxCurve,
    /// Fraction of the excess removed every sixtieth of a second;
    /// `1.0` is a hard clamp.
    pub dampen: f32,
}

/// What pushes particles around.
#[derive(Clone, Debug, PartialEq)]
pub struct ForcesDesc {
    /// Multiplies the environment's gravity, over the particle's life.
    /// Negative values rise.
    pub gravity_scale: MinMaxCurve,
    /// A constant acceleration in the simulation space's axes.
    pub acceleration: [f32; 3],
    /// Linear drag, per second: velocity decays as `1 / (1 + drag·dt)`
    /// each step.
    pub drag: f32,
    /// Extra drag per square metre of the particle's face, so large
    /// particles slow sooner.
    pub drag_by_size: f32,
    /// Acceleration away from the emitter's origin; negative pulls in.
    pub radial: f32,
    /// Acceleration around `orbital_axis` through the emitter's origin.
    pub orbital: f32,
    /// The axis `orbital` turns about, in the emitter's axes.
    pub orbital_axis: [f32; 3],
    /// Swirls.
    pub vortices: Vec<Vortex>,
    /// Curl-noise turbulence.
    pub turbulence: Option<Turbulence>,
    /// Attractor points that travel with the emitter.
    pub attractors: Vec<Attractor>,
    /// How strongly the environment's wind carries particles, per
    /// second; zero ignores wind.
    pub wind: f32,
    /// A cap on speed.
    pub speed_limit: Option<SpeedLimit>,
}

impl Default for ForcesDesc {
    fn default() -> Self {
        Self {
            gravity_scale: MinMaxCurve::Constant(0.0),
            acceleration: [0.0; 3],
            drag: 0.0,
            drag_by_size: 0.0,
            radial: 0.0,
            orbital: 0.0,
            orbital_axis: [0.0, 1.0, 0.0],
            vortices: Vec::new(),
            turbulence: None,
            attractors: Vec::new(),
            wind: 0.0,
            speed_limit: None,
        }
    }
}

/// Something solid, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Collider {
    /// The half-space behind a plane: points with
    /// `dot(normal, p) < offset` are inside.
    Plane {
        /// The plane's outward unit normal.
        normal: [f32; 3],
        /// The plane's distance from the origin along its normal.
        offset: f32,
    },
    /// A solid ball.
    Sphere {
        /// Its centre.
        center: [f32; 3],
        /// Its radius.
        radius: f32,
    },
    /// A solid axis-aligned box.
    Box {
        /// The corner with the smallest coordinates.
        min: [f32; 3],
        /// The corner with the largest.
        max: [f32; 3],
    },
}

/// How particles meet solid things.
#[derive(Clone, Debug, PartialEq)]
pub struct CollisionDesc {
    /// Solids that belong to the effect itself, in world space.
    pub colliders: Vec<Collider>,
    /// Collide with the environment's ground-height callback.
    pub ground: bool,
    /// Collide with the solids the environment supplies each step.
    pub environment: bool,
    /// Fraction of the speed into the surface that comes back out.
    pub bounce: f32,
    /// Fraction of the speed along the surface lost per hit.
    pub dampen: f32,
    /// Fraction of its lifetime a particle loses per hit.
    pub lifetime_loss: f32,
    /// Kill the particle on its first hit.
    pub kill: bool,
    /// The particle's collision radius as a fraction of its size.
    pub radius_scale: f32,
    /// Kill a particle that hits while slower than this.
    pub min_kill_speed: f32,
}

impl Default for CollisionDesc {
    fn default() -> Self {
        Self {
            colliders: Vec::new(),
            ground: true,
            environment: true,
            bounce: 0.3,
            dampen: 0.2,
            lifetime_loss: 0.0,
            kill: false,
            radius_scale: 0.5,
            min_kill_speed: 0.0,
        }
    }
}

/// What makes a sub-emitter fire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SubTrigger {
    /// When a particle is born.
    Birth,
    /// When a particle dies.
    #[default]
    Death,
    /// When a particle hits something.
    Collision,
}

/// A link from one emitter's particles to another emitter of the same
/// effect: on the trigger, the target spawns at the particle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubEmitter {
    /// What fires it.
    pub trigger: SubTrigger,
    /// Index of the emitter that spawns, within the effect.
    pub emitter: u32,
    /// Particles spawned per trigger.
    pub count: u32,
    /// Chance each trigger fires, `0.0..=1.0`.
    pub probability: f32,
    /// Fraction of the parent particle's velocity the children start
    /// with.
    pub inherit_velocity: f32,
    /// Multiply the children's birth colour by the colour the parent
    /// was born with.
    pub inherit_color: bool,
}

impl Default for SubEmitter {
    fn default() -> Self {
        Self {
            trigger: SubTrigger::Death,
            emitter: 0,
            count: 1,
            probability: 1.0,
            inherit_velocity: 0.0,
            inherit_color: false,
        }
    }
}

/// How output combines with what is already drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BlendMode {
    /// Straight alpha: media that occlude.
    #[default]
    Alpha,
    /// Light that accumulates; alpha scales brightness.
    Additive,
    /// The colour is already multiplied by its alpha.
    Premultiplied,
}

/// The order particles of one emitter are drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortMode {
    /// Pool order: cheapest, right for additive effects.
    #[default]
    None,
    /// Farthest from the camera first.
    ByDistance,
    /// Oldest first, so young particles cover old ones.
    OldestFirst,
    /// Youngest first.
    YoungestFirst,
}

/// How a particle's quad is oriented.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum RenderMode {
    /// Faces the camera.
    #[default]
    Billboard,
    /// Faces the camera, stretched along its velocity.
    Stretched {
        /// Extra length per metre per second of speed.
        speed_scale: f32,
        /// Length as a multiple of the particle's width at rest.
        length_scale: f32,
    },
    /// Lies flat, facing up.
    Horizontal,
    /// Stands upright, turning about the vertical to face the camera.
    Vertical,
    /// Faces a fixed direction given in the emitter's axes.
    WorldAligned {
        /// The quad's facing direction.
        normal: [f32; 3],
    },
    /// An instanced mesh, tumbling about a per-particle axis.
    Mesh {
        /// Which of the renderer's registered meshes to draw.
        mesh: u32,
    },
    /// Not drawn as quads — an emitter that exists for its trails.
    None,
}

/// Texture-sheet animation: the particle's tile is a grid of frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flipbook {
    /// Frames across.
    pub columns: u32,
    /// Frames down.
    pub rows: u32,
    /// How many frames the grid holds, row-major from its top-left.
    pub frames: u32,
    /// Times the whole sequence plays over a particle's life.
    pub cycles: f32,
    /// Frames per second advanced regardless of lifetime.
    pub fps: f32,
    /// Start each particle on a random frame.
    pub random_start: bool,
    /// Cross-fade between consecutive frames.
    pub blend: bool,
}

impl Default for Flipbook {
    fn default() -> Self {
        Self {
            columns: 1,
            rows: 1,
            frames: 1,
            cycles: 1.0,
            fps: 0.0,
            random_start: false,
            blend: false,
        }
    }
}

/// How an emitter's particles are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawDesc {
    /// Quad orientation, or mesh.
    pub mode: RenderMode,
    /// How output combines with the target.
    pub blend: BlendMode,
    /// Draw order within the emitter.
    pub sort: SortMode,
    /// The atlas rectangle sampled: min u, min v, max u, max v.
    pub tile: [f32; 4],
    /// Frame animation within `tile`.
    pub flipbook: Option<Flipbook>,
    /// Distance over which a particle fades out as it nears scene
    /// geometry behind it; zero is a hard edge. Needs a renderer given
    /// the scene's depth.
    pub soft_distance: f32,
    /// How much sun and ambient light shade the particle: `0.0` unlit,
    /// `1.0` fully lit.
    pub lit: f32,
    /// Which of the renderer's texture layers the tile lives in.
    pub layer: u32,
}

impl Default for DrawDesc {
    fn default() -> Self {
        Self {
            mode: RenderMode::Billboard,
            blend: BlendMode::Alpha,
            sort: SortMode::None,
            tile: [0.0, 0.0, 1.0, 1.0],
            flipbook: None,
            soft_distance: 0.0,
            lit: 0.0,
            layer: 0,
        }
    }
}

/// Distance culling and level of detail, measured from the
/// environment's viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodDesc {
    /// Beyond this distance the emitter neither spawns nor draws; zero
    /// never culls.
    pub cull_distance: f32,
    /// Distance at which the spawn rate starts to fall.
    pub lod_start: f32,
    /// Spawn-rate multiplier reached at the cull distance.
    pub min_rate_scale: f32,
    /// Freeze the simulation entirely while culled, rather than letting
    /// live particles finish.
    pub pause_when_culled: bool,
}

impl Default for LodDesc {
    fn default() -> Self {
        Self {
            cull_distance: 0.0,
            lod_start: 0.0,
            min_rate_scale: 1.0,
            pause_when_culled: false,
        }
    }
}

/// How a ribbon maps its texture along its length.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum RibbonUv {
    /// The tile is stretched once from head to tail.
    #[default]
    Stretch,
    /// The tile repeats every `length` metres, locked to where each
    /// point was laid so detail never slides.
    Tile {
        /// Metres per repeat.
        length: f32,
    },
}

/// Which way a ribbon's flat side faces.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum RibbonFacing {
    /// Turns about its own length to face the camera.
    #[default]
    Camera,
    /// Lies in the plane perpendicular to a fixed direction — `+Y` for
    /// a mark on the ground. A point pushed with its own normal uses
    /// that instead.
    Fixed([f32; 3]),
}

/// How a ribbon looks: shared by standalone ribbons and per-particle
/// trails. Positions along the length run from `0.0` at the head (the
/// newest point) to `1.0` at the tail.
#[derive(Clone, Debug, PartialEq)]
pub struct RibbonStyle {
    /// Width multiplier along the length.
    pub width_over_length: Curve<f32>,
    /// Colour multiplier along the length.
    pub color_over_length: Gradient,
    /// Colour multiplier over each point's age, `0.0` when laid to
    /// `1.0` as it expires — a mark that sits for most of its life and
    /// then fades puts its keys near the end.
    pub color_over_age: Gradient,
    /// Texture mapping along the length.
    pub uv: RibbonUv,
    /// The atlas rectangle sampled: min u, min v, max u, max v. `u`
    /// runs across the width.
    pub tile: [f32; 4],
    /// How output combines with the target.
    pub blend: BlendMode,
    /// Which way the flat side faces.
    pub facing: RibbonFacing,
    /// Extra straight pieces each segment is split into along a smooth
    /// curve through the points, rounding corners; zero draws straight
    /// segments.
    pub smoothing: u32,
    /// Width of a bright core down the middle, as a fraction of the
    /// ribbon's width; zero has none.
    pub core_width: f32,
    /// Brightness the core adds on top of the ribbon's colour.
    pub core_gain: f32,
    /// Soft-particle fade distance; zero is a hard edge.
    pub soft_distance: f32,
    /// How much sun and ambient light shade it.
    pub lit: f32,
    /// Which of the renderer's texture layers the tile lives in.
    pub layer: u32,
}

impl Default for RibbonStyle {
    fn default() -> Self {
        Self {
            width_over_length: Curve::constant(1.0),
            color_over_length: Gradient::default(),
            color_over_age: Gradient::default(),
            uv: RibbonUv::Stretch,
            tile: [0.0, 0.0, 1.0, 1.0],
            blend: BlendMode::Alpha,
            facing: RibbonFacing::Camera,
            smoothing: 0,
            core_width: 0.0,
            core_gain: 0.0,
            soft_distance: 0.0,
            lit: 0.0,
            layer: 0,
        }
    }
}

/// A trail each particle drags behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct TrailDesc {
    /// Points kept per particle.
    pub max_points: u32,
    /// Seconds a trail point lasts.
    pub lifetime: f32,
    /// A new point is laid once the particle has moved this far.
    pub min_vertex_distance: f32,
    /// Trail width as a multiple of the particle's width.
    pub width: f32,
    /// Tint the trail with the particle's current colour.
    pub inherit_color: bool,
    /// Join the emitter's particles, youngest to oldest, into one
    /// ribbon instead of giving each particle its own trail — a smoke
    /// ribbon behind a rocket, a bolt, a streamer. The ribbon's width
    /// and colour at each particle are that particle's; the style's
    /// age gradient reads the particle's age over its lifetime.
    pub connect: bool,
    /// Remove the trail the moment its particle dies. When `false` the
    /// trail stays where it was laid and fades out over its own
    /// lifetime, with the colour and width the particle had at the end.
    pub die_with_particle: bool,
    /// How it looks.
    pub style: RibbonStyle,
}

impl Default for TrailDesc {
    fn default() -> Self {
        Self {
            max_points: 16,
            lifetime: 0.5,
            min_vertex_distance: 0.05,
            width: 1.0,
            inherit_color: true,
            connect: false,
            die_with_particle: true,
            style: RibbonStyle::default(),
        }
    }
}

/// A standalone ribbon: a strip laid behind a moving point — a tyre
/// mark, a weapon swing, a light streak.
#[derive(Clone, Debug, PartialEq)]
pub struct RibbonDesc {
    /// Points kept; the oldest is dropped when a new one would exceed
    /// it.
    pub max_points: u32,
    /// Seconds a point lasts.
    pub lifetime: f32,
    /// A new point is laid once the head has moved this far.
    pub min_vertex_distance: f32,
    /// Width in metres.
    pub width: f32,
    /// Lift along the facing direction, to keep a ground mark clear of
    /// the ground it lies on.
    pub offset: f32,
    /// How it looks.
    pub style: RibbonStyle,
}

impl Default for RibbonDesc {
    fn default() -> Self {
        Self {
            max_points: 64,
            lifetime: 1.0,
            min_vertex_distance: 0.1,
            width: 0.2,
            offset: 0.0,
            style: RibbonStyle::default(),
        }
    }
}

/// One emitter: a pool of particles and the modules that spawn, move
/// and draw them.
#[derive(Clone, Debug, PartialEq)]
pub struct EmitterDesc {
    /// A label for tools and logs.
    pub name: String,
    /// The most particles alive at once; spawning past it is dropped.
    pub capacity: u32,
    /// Seconds after the effect starts before this emitter does.
    pub start_delay: f32,
    /// Length of one emission cycle in seconds.
    pub duration: f32,
    /// Start the cycle again when it ends.
    pub looping: bool,
    /// Begin as if one full cycle had already run (looping emitters):
    /// applied by the first update that finds the emitter within its
    /// cull distance, so an emitter placed out of range is full when
    /// the viewer arrives.
    pub prewarm: bool,
    /// Which frame particles live in.
    pub space: SimulationSpace,
    /// Half-extents of a box centred on the emitter that particles are
    /// kept inside by wrapping to the opposite face — a volume of rain
    /// or snow that travels with a camera at constant density.
    pub wrap_volume: Option<[f32; 3]>,
    /// When and how many.
    pub spawn: SpawnDesc,
    /// Where.
    pub shape: SpawnShape,
    /// Offset of the shape from the emitter's origin, in its axes.
    pub shape_offset: [f32; 3],
    /// Birth values.
    pub init: InitDesc,
    /// Change with age.
    pub over_life: OverLifetime,
    /// Change with speed.
    pub by_speed: Option<BySpeed>,
    /// Forces.
    pub forces: ForcesDesc,
    /// Collision, or `None` to pass through everything.
    pub collision: Option<CollisionDesc>,
    /// Other emitters of the effect this one's particles trigger.
    pub sub_emitters: Vec<SubEmitter>,
    /// Per-particle trails.
    pub trail: Option<TrailDesc>,
    /// Drawing.
    pub render: DrawDesc,
    /// Distance culling and level of detail.
    pub lod: LodDesc,
}

impl Default for EmitterDesc {
    fn default() -> Self {
        Self {
            name: String::new(),
            capacity: 256,
            start_delay: 0.0,
            duration: 1.0,
            looping: false,
            prewarm: false,
            space: SimulationSpace::World,
            wrap_volume: None,
            spawn: SpawnDesc::default(),
            shape: SpawnShape::Point,
            shape_offset: [0.0; 3],
            init: InitDesc::default(),
            over_life: OverLifetime::default(),
            by_speed: None,
            forces: ForcesDesc::default(),
            collision: None,
            sub_emitters: Vec::new(),
            trail: None,
            render: DrawDesc::default(),
            lod: LodDesc::default(),
        }
    }
}

/// A ribbon that belongs to an effect and is laid automatically behind
/// the effect instance as it moves.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct EffectRibbon {
    /// The ribbon.
    pub desc: RibbonDesc,
    /// Where the ribbon's head sits relative to the instance, in its
    /// axes.
    pub offset: [f32; 3],
}

/// An effect: several emitters (and ribbons) on one timeline, as plain
/// data. Play it with [`crate::EffectInstance`] or through
/// [`crate::EffectPlayer`].
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Effect {
    /// A label for tools and logs.
    pub name: String,
    /// The emitters, in update and draw order.
    pub emitters: Vec<EmitterDesc>,
    /// Ribbons laid behind the instance.
    pub ribbons: Vec<EffectRibbon>,
}

impl Effect {
    /// Seconds until every emitter has finished its first pass — the
    /// latest start delay plus duration, the timeline's length. A looping
    /// emitter contributes one cycle; see [`Effect::is_looping`].
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.emitters
            .iter()
            .map(|emitter| emitter.start_delay + emitter.duration)
            .fold(0.0, f32::max)
    }

    /// Whether any emitter loops, so the effect plays until stopped.
    #[must_use]
    pub fn is_looping(&self) -> bool {
        self.emitters.iter().any(|emitter| emitter.looping)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_describe_a_neutral_description() {
        let by_speed = BySpeed::default();
        assert_eq!(by_speed.range, (0.0, 1.0));
        assert!(by_speed.color.is_none() && by_speed.size.is_none());
        let flipbook = Flipbook::default();
        assert_eq!(
            (flipbook.columns, flipbook.rows, flipbook.frames),
            (1, 1, 1)
        );
        assert!(!flipbook.random_start && !flipbook.blend);
        assert_eq!(flipbook.cycles, 1.0);
    }

    #[test]
    fn an_effect_lasts_until_its_last_emitter_has_finished_a_pass() {
        let emitter = |start_delay: f32, duration: f32, looping: bool| EmitterDesc {
            start_delay,
            duration,
            looping,
            ..EmitterDesc::default()
        };
        assert_eq!(Effect::default().duration(), 0.0);
        assert!(!Effect::default().is_looping());
        let effect = Effect {
            emitters: vec![emitter(0.0, 2.0, false), emitter(1.5, 1.0, false)],
            ..Effect::default()
        };
        assert_eq!(effect.duration(), 2.5);
        assert!(!effect.is_looping());
        let looping = Effect {
            emitters: vec![emitter(0.0, 2.0, false), emitter(0.0, 1.0, true)],
            ..Effect::default()
        };
        assert!(looping.is_looping());
    }
}
