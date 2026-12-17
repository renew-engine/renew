//! The dolly rig: a camera riding a path.

use crate::smooth::Bound;
use renew_math::Vec3;

use crate::smooth::{approach, finite_or, step, unit_or};
use crate::{LookAt, View};

/// A path sampled into points, addressed by distance travelled along
/// it, so a camera moves at an even speed whatever the spacing of the
/// points that made it.
#[derive(Clone, Debug, PartialEq)]
pub struct DollyPath {
    points: Vec<Vec3>,
    /// Distance along the path at each point; one more entry than
    /// points when closed (the way back to the first).
    lengths: Vec<f32>,
    closed: bool,
}

impl DollyPath {
    /// A path of straight segments through `points`. A closed path
    /// joins the last point back to the first and wraps.
    #[must_use]
    pub fn from_points(points: &[Vec3], closed: bool) -> Self {
        let points = points.to_vec();
        let mut lengths = Vec::with_capacity(points.len() + 1);
        let mut total = 0.0f32;
        for (index, point) in points.iter().enumerate() {
            if index > 0 {
                total += (*point - points[index - 1]).length();
            }
            lengths.push(total);
        }
        let closed = closed && points.len() > 2;
        if closed && let (Some(first), Some(last)) = (points.first(), points.last()) {
            lengths.push(total + (*first - *last).length());
        }
        Self {
            points,
            lengths,
            closed,
        }
    }

    /// A smooth path through `waypoints`: a Catmull–Rom spline sampled
    /// `samples_per_span` times between each pair (at least one, at most
    /// 1024).
    #[must_use]
    pub fn through(waypoints: &[Vec3], samples_per_span: usize, closed: bool) -> Self {
        let count = waypoints.len();
        if count < 3 {
            return Self::from_points(waypoints, false);
        }
        let samples = samples_per_span.clamp(1, 1024);
        let closed_spans = if closed { count } else { count - 1 };
        let last = count - 1;
        // The four control points around span `span`: wrapped on a
        // closed path, repeated at the ends of an open one.
        let around = |span: usize| -> [Vec3; 4] {
            let indices = if closed {
                [
                    (span + count - 1) % count,
                    span % count,
                    (span + 1) % count,
                    (span + 2) % count,
                ]
            } else {
                [
                    span.saturating_sub(1),
                    span.min(last),
                    (span + 1).min(last),
                    (span + 2).min(last),
                ]
            };
            indices.map(|index| waypoints[index])
        };
        let mut points = Vec::with_capacity(closed_spans * samples + 1);
        for span in 0..closed_spans {
            let [p0, p1, p2, p3] = around(span);
            for step in 0..samples {
                #[allow(clippy::cast_precision_loss, reason = "sample counts are small")]
                let t = step as f32 / samples as f32;
                let t2 = t * t;
                let t3 = t2 * t;
                points.push(
                    (p1 * 2.0
                        + (p2 - p0) * t
                        + (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * t2
                        + (p1 * 3.0 - p0 - p2 * 3.0 + p3) * t3)
                        * 0.5,
                );
            }
        }
        if !closed {
            points.push(waypoints[count - 1]);
        }
        Self::from_points(&points, closed)
    }

    /// Total length of the path, metres (including the closing segment
    /// of a closed path).
    #[must_use]
    pub fn length(&self) -> f32 {
        self.lengths.last().copied().unwrap_or(0.0)
    }

    /// Whether the path wraps round.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The sampled points.
    #[must_use]
    pub fn points(&self) -> &[Vec3] {
        &self.points
    }

    /// `distance` brought into the path: wrapped on a closed path,
    /// clamped to the ends on an open one.
    #[must_use]
    pub fn normalize_distance(&self, distance: f32) -> f32 {
        let length = self.length();
        if length <= 0.0 {
            0.0
        } else if self.closed {
            distance.rem_euclid(length)
        } else {
            distance.bound(0.0, length)
        }
    }

    /// The segment holding `distance`: its end points and the fraction
    /// along it.
    fn locate(&self, distance: f32) -> Option<(Vec3, Vec3, f32)> {
        let first = *self.points.first()?;
        if self.points.len() == 1 || self.length() <= 0.0 {
            return Some((first, first, 0.0));
        }
        let distance = self.normalize_distance(distance);
        let segments = self.lengths.len() - 1;
        let index = self
            .lengths
            .partition_point(|length| *length <= distance)
            .saturating_sub(1)
            .min(segments - 1);
        let from = self.points[index];
        let to = self.points[(index + 1) % self.points.len()];
        let span = self.lengths[index + 1] - self.lengths[index];
        let fraction = if span > 0.0 {
            ((distance - self.lengths[index]) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some((from, to, fraction))
    }

    /// The point `distance` metres along the path; the origin for an
    /// empty path.
    #[must_use]
    pub fn position_at(&self, distance: f32) -> Vec3 {
        self.locate(distance)
            .map_or(Vec3::ZERO, |(from, to, fraction)| {
                from + (to - from) * fraction
            })
    }

    /// The unit direction of travel `distance` metres along the path;
    /// +Z where the path has none.
    #[must_use]
    pub fn tangent_at(&self, distance: f32) -> Vec3 {
        let fallback = Vec3::new(0.0, 0.0, 1.0);
        self.locate(distance)
            .map_or(fallback, |(from, to, _)| unit_or(to - from, fallback))
    }

    /// The distance along the path of its point closest to `point`.
    #[must_use]
    pub fn closest_distance(&self, point: Vec3) -> f32 {
        let mut best = (f32::INFINITY, 0.0f32);
        let segments = self.lengths.len().saturating_sub(1);
        for index in 0..segments {
            let from = self.points[index];
            let to = self.points[(index + 1) % self.points.len()];
            let edge = to - from;
            let length_squared = edge.length_squared();
            let fraction = if length_squared > 0.0 {
                ((point - from).dot(edge) / length_squared).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let gap = (from + edge * fraction - point).length_squared();
            if gap < best.0 {
                let span = self.lengths[index + 1] - self.lengths[index];
                best = (gap, self.lengths[index] + span * fraction);
            }
        }
        best.1
    }
}

/// Feel of a [`DollyRig`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DollyConfig {
    /// Time constant with which the camera's place on the path follows
    /// a tracked subject, seconds.
    pub track_lag: f32,
    /// When tracking, how far along the path ahead of (positive) or
    /// behind the subject's closest point the camera sits, metres.
    pub track_offset: f32,
    /// Time constant of the aim, seconds.
    pub aim_lag: f32,
    /// How far ahead the camera looks when it has no subject and aims
    /// along the path, metres.
    pub look_ahead: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Default for DollyConfig {
    fn default() -> Self {
        Self {
            track_lag: 0.4,
            track_offset: 0.0,
            aim_lag: 0.15,
            look_ahead: 5.0,
            fov_y: 0.872_664_6,
        }
    }
}

/// One frame of input to a [`DollyRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DollyInput {
    /// Metres to move along the path this frame (speed times `dt` for
    /// a timed move; zero when tracking).
    pub advance: f32,
    /// A subject to stay beside: the camera eases toward the point of
    /// the path closest to it.
    pub track: Option<Vec3>,
    /// What to look at. `None` looks along the path.
    pub look_at: Option<Vec3>,
}

/// A camera on rails: it moves along a [`DollyPath`] by a set amount
/// per frame or by tracking a subject, and aims with a damped look-at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DollyRig {
    /// Where the camera is, metres along the path.
    pub distance: f32,
    /// Feel; may be changed between updates.
    pub config: DollyConfig,
    aim: LookAt,
}

impl DollyRig {
    /// A rig starting `distance` metres along its path.
    #[must_use]
    pub fn new(distance: f32, config: DollyConfig) -> Self {
        Self {
            distance,
            config,
            aim: LookAt::new(config.aim_lag),
        }
    }

    /// Forgets the current aim so the next update looks straight at
    /// its subject — after a cut to a new place on the path.
    pub fn cut(&mut self, distance: f32) {
        self.distance = distance;
        self.aim.reset();
    }

    /// Vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.config.fov_y
    }

    /// Advances by `dt` seconds along `path` and returns the view.
    pub fn update(&mut self, dt: f32, path: &DollyPath, input: &DollyInput) -> View {
        let dt = step(dt);
        let length = path.length();
        // Inputs that are not finite are read as "nothing this frame",
        // and a place on the path that is not a number as its start.
        self.distance = finite_or(self.distance, 0.0) + finite_or(input.advance, 0.0);
        if let Some(subject) = input.track.filter(|subject| subject.is_finite()) {
            let mut wanted = path.closest_distance(subject) + self.config.track_offset;
            if path.is_closed() && length > 0.0 {
                // Chase the nearer way round the loop.
                let ahead = (wanted - self.distance).rem_euclid(length);
                wanted = self.distance
                    + if ahead > 0.5 * length {
                        ahead - length
                    } else {
                        ahead
                    };
            }
            self.distance = approach(self.distance, wanted, self.config.track_lag, dt);
        }
        self.distance = path.normalize_distance(self.distance);

        let eye = path.position_at(self.distance);
        let look_at = input.look_at.filter(|subject| subject.is_finite());
        let subject = look_at.unwrap_or_else(|| {
            eye + path.tangent_at(self.distance)
                * finite_or(self.config.look_ahead, 5.0).max(1.0e-2)
        });
        self.aim.time_constant = self.config.aim_lag;
        self.aim.update(dt, eye, subject)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corner() -> DollyPath {
        DollyPath::from_points(
            &[
                Vec3::ZERO,
                Vec3::new(10.0, 0.0, 0.0),
                Vec3::new(10.0, 0.0, 5.0),
            ],
            false,
        )
    }

    #[test]
    fn a_path_is_addressed_by_distance() {
        let path = corner();
        assert!((path.length() - 15.0).abs() < 1e-6);
        assert!((path.position_at(4.0) - Vec3::new(4.0, 0.0, 0.0)).length() < 1e-5);
        assert!((path.position_at(12.0) - Vec3::new(10.0, 0.0, 2.0)).length() < 1e-5);
        assert!((path.position_at(99.0) - Vec3::new(10.0, 0.0, 5.0)).length() < 1e-5);
        assert!((path.tangent_at(12.0) - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-6);
        assert!((path.closest_distance(Vec3::new(11.0, 3.0, 4.0)) - 14.0).abs() < 1e-5);
        let ring = DollyPath::from_points(
            &[
                Vec3::ZERO,
                Vec3::new(4.0, 0.0, 0.0),
                Vec3::new(4.0, 0.0, 4.0),
                Vec3::new(0.0, 0.0, 4.0),
            ],
            true,
        );
        assert!((ring.length() - 16.0).abs() < 1e-6);
        assert!((ring.position_at(18.0) - Vec3::new(2.0, 0.0, 0.0)).length() < 1e-5);
        assert!((ring.position_at(-2.0) - Vec3::new(0.0, 0.0, 2.0)).length() < 1e-5);
    }

    #[test]
    fn a_spline_passes_through_its_waypoints_at_even_speed() {
        let waypoints = [
            Vec3::ZERO,
            Vec3::new(5.0, 0.0, 0.0),
            Vec3::new(5.0, 0.0, 5.0),
            Vec3::new(0.0, 2.0, 5.0),
        ];
        let path = DollyPath::through(&waypoints, 16, false);
        for waypoint in waypoints {
            let nearest = path.position_at(path.closest_distance(waypoint));
            assert!((nearest - waypoint).length() < 1e-3, "{waypoint:?}");
        }
        assert!(path.length() > 14.0);
        // Equal steps in distance are equal steps in space.
        let step = path.length() / 50.0;
        for index in 0..50u8 {
            let from = path.position_at(f32::from(index) * step);
            let to = path.position_at(f32::from(index + 1) * step);
            assert!((to - from).length() <= step + 1e-4);
            assert!((to - from).length() > step * 0.9);
        }
    }

    #[test]
    fn a_closed_spline_wraps_onto_itself() {
        let corners = [
            Vec3::ZERO,
            Vec3::new(6.0, 0.0, 0.0),
            Vec3::new(6.0, 1.0, 6.0),
            Vec3::new(0.0, 0.0, 6.0),
        ];
        let circuit = DollyPath::through(&corners, 12, true);
        assert!(circuit.is_closed() && circuit.length() > 20.0);
        for corner in corners {
            let nearest = circuit.position_at(circuit.closest_distance(corner));
            assert!((nearest - corner).length() < 1e-3, "{corner:?}");
        }
        let length = circuit.length();
        assert!((circuit.position_at(length + 2.0) - circuit.position_at(2.0)).length() < 1e-4);
        assert!((circuit.position_at(-1.0) - circuit.position_at(length - 1.0)).length() < 1e-4);
        // Tracking picks the short way across the seam.
        let mut rig = DollyRig::new(length - 1.0, DollyConfig::default());
        let input = DollyInput {
            track: Some(circuit.position_at(1.0)),
            ..DollyInput::default()
        };
        rig.update(0.05, &circuit, &input);
        assert!(
            rig.distance > length - 1.0 || rig.distance < 1.0,
            "{}",
            rig.distance
        );
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_rig() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        let path = corner();
        for dt in bad {
            for x in bad {
                let wild = DollyPath::through(
                    &[
                        Vec3::new(x, dt, 0.0),
                        Vec3::new(dt, 1.0, x),
                        Vec3::new(1.0, 2.0, 3.0),
                        Vec3::new(x, x, x),
                    ],
                    usize::MAX,
                    x > 0.0,
                );
                let _ = (
                    wild.length(),
                    wild.position_at(x),
                    wild.tangent_at(dt),
                    wild.closest_distance(Vec3::new(x, dt, x)),
                    wild.normalize_distance(x),
                );
                let empty = DollyPath::from_points(&[], true);
                let _ = (
                    empty.position_at(x),
                    empty.tangent_at(x),
                    empty.closest_distance(Vec3::ZERO),
                );
                let mut rig = DollyRig::new(x, DollyConfig::default());
                rig.update(
                    dt,
                    &wild,
                    &DollyInput {
                        advance: x,
                        track: Some(Vec3::new(dt, x, dt)),
                        look_at: Some(Vec3::new(x, x, dt)),
                    },
                );
                rig.update(x, &empty, &DollyInput::default());
                rig.config.track_lag = x;
                rig.config.aim_lag = dt;
                rig.config.look_ahead = x;
                let nonsense = DollyInput {
                    advance: x,
                    track: Some(Vec3::new(f32::NAN, 0.0, 0.0)),
                    look_at: Some(Vec3::new(0.0, f32::INFINITY, 0.0)),
                };
                rig.update(dt, &path, &nonsense);
                rig.config = DollyConfig::default();
                let view = rig.update(0.016, &path, &DollyInput::default());
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!(
                    (0.0..=15.0).contains(&rig.distance),
                    "{dt} {x}: {}",
                    rig.distance
                );
            }
        }
    }

    #[test]
    fn the_rig_advances_tracks_and_aims() {
        let path = corner();
        let mut rig = DollyRig::new(0.0, DollyConfig::default());
        let view = rig.update(
            0.1,
            &path,
            &DollyInput {
                advance: 3.0,
                ..DollyInput::default()
            },
        );
        assert!((view.eye - Vec3::new(3.0, 0.0, 0.0)).length() < 1e-5);
        assert!(
            (view.target - Vec3::new(8.0, 0.0, 0.0)).length() < 1e-4,
            "looks along the path"
        );
        // Track a subject near the far leg while looking at it.
        let subject = Vec3::new(12.0, 1.0, 4.0);
        let input = DollyInput {
            track: Some(subject),
            look_at: Some(subject),
            ..DollyInput::default()
        };
        let mut view = rig.update(0.016, &path, &input);
        assert!(rig.distance > 3.0 && rig.distance < 5.0, "it eases");
        for _ in 0..600 {
            view = rig.update(0.016, &path, &input);
        }
        assert!((rig.distance - 14.0).abs() < 1e-2);
        assert!((view.eye - Vec3::new(10.0, 0.0, 4.0)).length() < 1e-2);
        assert!((view.target - subject).length() < 1e-2);
    }

    #[test]
    fn a_spline_needs_three_waypoints_or_it_is_the_plain_polyline() {
        let a = Vec3::ZERO;
        let b = Vec3::new(6.0, 0.0, 8.0);
        let path = DollyPath::through(&[a, b], 16, true);
        assert!(!path.is_closed());
        assert_eq!(path.points(), &[a, b]);
        assert!((path.length() - 10.0).abs() < 1e-5);
    }

    #[test]
    fn a_single_point_path_stays_put_wherever_it_is_asked() {
        let point = Vec3::new(1.0, 2.0, 3.0);
        let path = DollyPath::from_points(&[point], false);
        assert_eq!(path.position_at(7.0), point);
        assert_eq!(path.position_at(-7.0), point);
    }

    #[test]
    fn a_cut_jumps_along_the_path_and_the_aim_snaps() {
        let path = corner();
        let config = DollyConfig::default();
        let mut rig = DollyRig::new(0.0, config);
        assert_eq!(rig.fov_y(), config.fov_y);
        let input = DollyInput {
            look_at: Some(Vec3::new(0.0, 0.0, 50.0)),
            ..DollyInput::default()
        };
        for _ in 0..10 {
            rig.update(0.016, &path, &input);
        }
        // Without a cut the aim lags behind a change of subject.
        let lagging = rig.update(
            0.016,
            &path,
            &DollyInput {
                look_at: Some(Vec3::new(0.0, 50.0, 0.0)),
                ..DollyInput::default()
            },
        );
        assert!((lagging.target - lagging.eye).normalize().y < 0.5);
        rig.cut(12.0);
        assert_eq!(rig.distance, 12.0);
        let view = rig.update(
            0.016,
            &path,
            &DollyInput {
                look_at: Some(Vec3::new(10.0, 50.0, 2.0)),
                ..DollyInput::default()
            },
        );
        assert!((view.eye - Vec3::new(10.0, 0.0, 2.0)).length() < 1e-4);
        assert!((view.target - view.eye).normalize().y > 0.999);
    }
}
