//! Behaviour of paths, curves and errors at their edges: the places a
//! caller reaches with empty, single-point or degenerate input.

// Test fixtures count in `f32` and compare stored coordinates exactly, as
// the library itself does (see its crate-level notes).
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::float_cmp,
    clippy::many_single_char_names,
    clippy::assert_is_empty,
    clippy::manual_contains,
    clippy::expect_used,
    clippy::unwrap_used
)]

use renew_geom::GeomError;
use renew_geom::curve::{ArcLengthTable, Catenary, Curve, Line, Polyline};
use renew_geom::path::{Frame, Path, PathBuilder};
use renew_math::Vec3;

fn near(a: Vec3, b: Vec3) -> bool {
    (a - b).length() < 1e-4
}

fn straight() -> Path {
    Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(0.0, 0.0, 10.0),
        ],
        Vec3::Y,
        false,
    )
}

#[test]
fn errors_say_what_went_wrong() {
    let text = GeomError::MissingStream("normals").to_string();
    assert!(text.contains("`normals`"), "{text}");
    assert!(
        GeomError::InvalidIndices
            .to_string()
            .contains("whole triangles")
    );
    assert!(
        GeomError::Degenerate
            .to_string()
            .contains("no usable extent")
    );
    let text = GeomError::TooLarge { asked: 9, limit: 4 }.to_string();
    assert!(
        text.contains("about 9") && text.contains("at most 4"),
        "{text}"
    );
}

#[test]
fn a_frame_rotation_matches_its_axes_in_every_orientation() {
    // Half turns about each axis leave a non-positive trace, so each
    // takes a different branch of the matrix-to-quaternion conversion.
    let frames = [
        Frame::new(
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(0.0, -1.0, 0.0),
        ),
        Frame::new(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y),
        Frame::new(Vec3::ZERO, Vec3::Z, Vec3::new(0.0, -1.0, 0.0)),
        Frame::new(Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), Vec3::Y),
    ];
    for frame in frames {
        let q = frame.rotation();
        for local in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert!(
                near(q.rotate(local), frame.transform_vector(local)),
                "{frame:?} {local:?}"
            );
        }
    }
}

#[test]
fn a_frame_that_is_not_a_number_rotates_nothing() {
    let nan = Vec3::new(f32::NAN, f32::NAN, f32::NAN);
    let frame = Frame {
        position: Vec3::ZERO,
        tangent: nan,
        normal: nan,
        binormal: nan,
    };
    assert_eq!(frame.rotation(), renew_math::Quat::IDENTITY);
}

#[test]
fn single_point_and_empty_paths_answer_sensibly() {
    let one = Path::from_points(&[Vec3::new(1.0, 2.0, 3.0)], Vec3::Y, false);
    assert_eq!(one.length(), 0.0);
    assert!(near(one.sample(5.0).position, Vec3::new(1.0, 2.0, 3.0)));
    assert_eq!(one.curvature(0.0), 0.0);
    let hit = one.closest_point(Vec3::new(1.0, 2.0, 5.0));
    assert!(near(hit.position, Vec3::new(1.0, 2.0, 3.0)));
    assert!((hit.distance - 2.0).abs() < 1e-5);
    // Cutting a path that has no length clamps to its only place.
    let (before, after) = one.split(4.0);
    assert_eq!(before.point_count(), 1);
    assert_eq!(after.point_count(), 1);
    assert!(near(
        one.slice(1.0, 2.0).sample(0.0).position,
        Vec3::new(1.0, 2.0, 3.0)
    ));
    // A single frame has no direction to recompute.
    let moved = one.offset(1.0, 0.0);
    assert_eq!(moved.point_count(), 1);

    let empty = Path::from_frames(&[], false);
    assert_eq!(empty.point_count(), 0);
    assert!(near(empty.sample(1.0).position, Vec3::ZERO));
}

#[test]
fn joining_with_an_empty_path_gives_the_other_one() {
    let empty = Path::from_frames(&[], false);
    let road = straight();
    assert_eq!(empty.join(&road).point_count(), road.point_count());
    assert_eq!(road.join(&empty).point_count(), road.point_count());
    assert_eq!(empty.append(&road).point_count(), road.point_count());
    assert_eq!(road.append(&empty).point_count(), road.point_count());
    assert!((road.join(&road).length() - 20.0).abs() < 1e-3);
}

#[test]
fn a_closed_set_of_frames_whose_end_meets_its_start_is_closed_without_a_bridge() {
    let corners = [
        Vec3::ZERO,
        Vec3::new(4.0, 0.0, 0.0),
        Vec3::new(4.0, 0.0, 4.0),
        Vec3::new(0.0, 0.0, 4.0),
        Vec3::new(0.0, 0.0, 1e-7),
    ];
    let frames: Vec<Frame> = corners
        .iter()
        .map(|&p| Frame::new(p, Vec3::X, Vec3::Y))
        .collect();
    let ring = Path::from_frames(&frames, true);
    assert!(ring.is_closed());
    assert_eq!(ring.point_count(), 5);
    assert!((ring.length() - 16.0).abs() < 1e-3, "{}", ring.length());
}

#[test]
fn a_closed_curve_that_ends_where_it_starts_stays_closed() {
    let ring = Polyline {
        points: vec![
            Vec3::ZERO,
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(4.0, 0.0, 4.0),
            Vec3::new(0.0, 0.0, 4.0),
        ],
        closed: true,
    };
    // The sampled curve returns to its first point, so the path must not
    // add a second copy of it.
    let path = Path::from_curve(&ring, 8, Vec3::Y, true);
    assert!(path.is_closed());
    let first = path.frames()[0];
    let last = path.frames()[path.point_count() - 1];
    assert!(near(first.position, last.position));
    assert!(near(first.normal, last.normal));
    assert!((path.length() - 16.0).abs() < 0.2, "{}", path.length());
}

#[test]
fn even_samples_of_a_closed_path_do_not_repeat_the_start() {
    let ring = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(4.0, 0.0, 4.0),
            Vec3::new(0.0, 0.0, 4.0),
        ],
        Vec3::Y,
        true,
    );
    assert!(ring.sample_even(0).is_empty());
    let four = ring.sample_even(4);
    assert_eq!(four.len(), 4);
    assert!(near(four[1].position, Vec3::new(4.0, 0.0, 0.0)));
    assert!(!near(four[3].position, four[0].position));
}

#[test]
fn banking_keys_at_the_same_distance_jump_to_the_later_one() {
    let road = straight().resample(1.0);
    let banked = road.with_roll(&[(5.0, 0.2), (5.0, 0.6)]);
    let before = banked.sample(2.0);
    let after = banked.sample(8.0);
    assert!(near(before.normal, road.sample(2.0).rolled(0.2).normal));
    assert!(near(after.normal, road.sample(8.0).rolled(0.6).normal));
}

#[test]
fn a_windowed_search_crosses_the_seam_of_a_closed_path_both_ways() {
    let ring = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 10.0),
            Vec3::new(0.0, 0.0, 10.0),
        ],
        Vec3::Y,
        true,
    )
    .resample(1.0);
    let length = ring.length();
    // Near the end, looking across the seam into the start.
    let late = ring.closest_point_near(Vec3::new(2.0, 0.0, 0.1), length - 1.0, 6.0);
    assert!(
        near(late.position, Vec3::new(2.0, 0.0, 0.0)),
        "{:?}",
        late.position
    );
    // Near the start, looking back across it.
    let early = ring.closest_point_near(Vec3::new(0.1, 0.0, 3.0), 1.0, 6.0);
    assert!(
        near(early.position, Vec3::new(0.0, 0.0, 3.0)),
        "{:?}",
        early.position
    );
}

#[test]
fn steps_too_small_to_add_to_the_distance_leave_the_answers_alone() {
    // A long trip out and back, then steps so small that the distance
    // run so far swallows them.
    let tiny = 1e-20;
    let points = [
        Vec3::ZERO,
        Vec3::new(1.0e4, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(tiny, 0.0, 0.0),
        Vec3::new(2.0 * tiny, 0.0, 0.0),
        Vec3::new(3.0 * tiny, 0.0, 0.0),
    ];
    let path = Path::from_points(&points, Vec3::Y, false);
    assert_eq!(path.curvature(path.length()), 0.0);
    let hit = path.closest_point(Vec3::new(1.0e-20, 1.0, 0.0));
    assert!((hit.distance - 1.0).abs() < 1e-4);
}

#[test]
fn a_builders_length_is_the_distance_so_far() {
    let builder = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y).straight(6.0);
    assert!((builder.length() - 6.0).abs() < 1e-3);
    let more = builder.straight(4.0);
    assert!((more.length() - 10.0).abs() < 1e-3);
    assert!((more.build().length() - 10.0).abs() < 1e-3);
}

#[test]
fn the_curves_survive_having_nothing_to_walk() {
    let none = Polyline {
        points: vec![],
        closed: false,
    };
    assert_eq!(none.position(0.5), Vec3::ZERO);
    assert_eq!(none.derivative(0.5), Vec3::ZERO);
    let one = Polyline {
        points: vec![Vec3::new(1.0, 2.0, 3.0)],
        closed: true,
    };
    assert_eq!(one.position(0.5), Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(one.derivative(0.5), Vec3::ZERO);
    let open = Polyline {
        points: vec![
            Vec3::ZERO,
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(2.0, 2.0, 0.0),
        ],
        closed: false,
    };
    assert!(near(open.position(0.75), Vec3::new(2.0, 1.0, 0.0)));
    let line = Line {
        a: Vec3::ZERO,
        b: Vec3::new(0.0, 0.0, 2.0),
    };
    assert!(near(line.position(0.5), Vec3::new(0.0, 0.0, 1.0)));
}

#[test]
fn a_taut_rope_is_a_straight_line_and_its_lowest_point_an_end() {
    let a = Vec3::new(0.0, 5.0, 0.0);
    let b = Vec3::new(10.0, 1.0, 0.0);
    // Barely longer than the span, within tolerance: taut.
    let rope = Catenary::new(a, b, a.distance(b), -Vec3::Y);
    assert!(near(rope.lowest(), b));
    assert!(near(rope.position(0.5), (a + b) * 0.5));
    let rising = Catenary::new(b, a, a.distance(b), -Vec3::Y);
    assert!(near(rising.lowest(), b));
    // A rope hung from points one above the other has no slack to sag.
    let plumb = Catenary::new(a, Vec3::new(0.0, 1.0, 0.0), 8.0, -Vec3::Y);
    assert!(near(plumb.lowest(), Vec3::new(0.0, 1.0, 0.0)));
}

#[test]
fn a_nearly_taut_rope_still_sags() {
    let a = Vec3::new(0.0, 5.0, 0.0);
    let b = Vec3::new(10.0, 5.0, 0.0);
    let rope = Catenary::new(a, b, 10.01, -Vec3::Y);
    let low = rope.lowest();
    assert!(low.y < 5.0 && low.y > 4.0, "{low:?}");
    assert!((low.x - 5.0).abs() < 0.1);
}

#[test]
fn arc_length_tables_on_a_point_curve_measure_nothing() {
    let line = Line {
        a: Vec3::ZERO,
        b: Vec3::ZERO,
    };
    let table = ArcLengthTable::build(&line, 8);
    assert_eq!(table.length(), 0.0);
    // Nothing to measure along, so every distance is the start.
    assert_eq!(table.t_at_distance(0.0), 0.0);
    assert_eq!(table.distance_at_t(0.7), 0.0);
    let one = ArcLengthTable::build(
        &Line {
            a: Vec3::ZERO,
            b: Vec3::new(4.0, 0.0, 0.0),
        },
        1,
    );
    assert!((one.t_at_distance(1.0) - 0.25).abs() < 1e-5);
    assert_eq!(one.t_at_distance(-1.0), 0.0);
    assert_eq!(one.t_at_distance(f32::NAN), 0.0);
}

#[test]
fn splines_with_too_few_points_stay_on_the_first_one() {
    use renew_geom::curve::{BSpline, BezierKnot, BezierSpline, CatmullRom};
    let p = Vec3::new(1.0, 2.0, 3.0);
    let knot = BezierKnot {
        position: p,
        handle_in: Vec3::X,
        handle_out: Vec3::X,
    };
    let bezier = BezierSpline {
        knots: vec![knot],
        closed: false,
    };
    assert_eq!(bezier.segment_count(), 0);
    assert!(bezier.segment(0).is_none());
    assert_eq!(bezier.position(0.5), p);
    assert_eq!(bezier.derivative(0.5), Vec3::ZERO);
    let nothing = BezierSpline {
        knots: vec![],
        closed: true,
    };
    assert_eq!(nothing.position(0.5), Vec3::ZERO);

    let rom = CatmullRom::centripetal(vec![p], false);
    assert_eq!(rom.position(0.3), p);
    assert_eq!(rom.derivative(0.3), Vec3::ZERO);
    assert_eq!(
        CatmullRom::centripetal(vec![], true).position(0.3),
        Vec3::ZERO
    );

    let b = BSpline {
        points: vec![p],
        closed: true,
    };
    assert_eq!(b.position(0.3), p);
    assert_eq!(b.derivative(0.3), Vec3::ZERO);
    assert_eq!(
        BSpline {
            points: vec![],
            closed: false
        }
        .position(0.3),
        Vec3::ZERO
    );
}

#[test]
fn a_closed_loop_of_points_that_returns_to_its_start_is_not_doubled() {
    let a = Vec3::ZERO;
    let ring = [
        a,
        Vec3::new(4.0, 0.0, 0.0),
        Vec3::new(4.0, 0.0, 4.0),
        Vec3::new(0.0, 0.0, 4.0),
        a,
    ];
    let path = Path::from_points(&ring, Vec3::Y, true);
    assert!(path.is_closed());
    assert_eq!(path.point_count(), 5);
    assert!((path.length() - 16.0).abs() < 1e-3);
}
