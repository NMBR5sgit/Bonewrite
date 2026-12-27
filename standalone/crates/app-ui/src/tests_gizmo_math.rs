//! The gizmo's pure maths (ADR-0074): picking, drags in every space, rotation
//! angles, snapping, nudges and the transform handed to the bone, including
//! parents that are rotated and scaled non-uniformly.

use crate::gizmo_math::*;
use crate::settings::HeatPalette;
use bw_math::{Trs, quat_from_axis_angle};
use glam::{DMat4, DQuat, DVec2, DVec3};

const EPS: f64 = 1e-9;

fn close(a: DVec3, b: DVec3) -> bool {
    (a - b).length() < 1e-7
}

fn steps() -> Steps {
    Steps::default()
}

/// A camera 20 units away looking at `at` along `dir`, as the pick ray of
/// the point `p`.
fn ray_to(eye: DVec3, p: DVec3) -> Ray {
    Ray::new(eye, p - eye)
}

const EYE: DVec3 = DVec3::new(3.0, 4.0, 20.0);

fn view_dir() -> DVec3 {
    (DVec3::ZERO - EYE).normalize()
}

/// A rotated, non-uniformly scaled parent and a bone below it.
fn parent() -> DMat4 {
    let r = DQuat::from_axis_angle(DVec3::new(1.0, 2.0, 3.0).normalize(), 0.9);
    DMat4::from_scale_rotation_translation(DVec3::new(2.0, 0.5, 1.5), r, DVec3::new(0.3, -1.0, 0.7))
}

fn start() -> Trs {
    Trs { t: [0.4, 0.2, -0.3], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.4), s: [1.0, 1.0, 1.0] }
}

fn world_of(parent: &DMat4, t: &Trs) -> DMat4 {
    *parent * DMat4::from_cols_array(&t.to_mat4())
}

fn frames() -> Vec<(Space, Frame)> {
    let p = parent();
    let bone_world = world_of(&p, &start());
    let origin = bone_world.w_axis.truncate();
    Space::ALL.iter().map(|&s| (s, Frame::for_space(s, origin, &bone_world, &p))).collect()
}

#[test]
fn frames_are_orthonormal_even_under_a_skewed_parent() {
    for (s, f) in frames() {
        for i in 0..3 {
            assert!((f.axes[i].length() - 1.0).abs() < EPS, "{s:?} axis {i} is a unit vector");
            assert!(f.axes[i].dot(f.axes[(i + 1) % 3]).abs() < EPS, "{s:?} axes are perpendicular");
        }
        assert!(f.axes[0].cross(f.axes[1]).dot(f.axes[2]) > 0.0, "{s:?} is right-handed");
    }
    let (_, world) = frames().remove(2);
    assert_eq!(world.axes, [DVec3::X, DVec3::Y, DVec3::Z]);
}

#[test]
fn an_axis_drag_moves_exactly_along_the_axis_in_every_space() {
    for (space, frame) in frames() {
        for i in 0..3 {
            let a = frame.axes[i];
            let r0 = ray_to(EYE, frame.origin + a * 1.0);
            let mut d = Drag::begin(Mode::Translate, Handle::Axis(i), frame, view_dir(), &r0).expect("drag starts");
            // The pointer wanders off the axis; only its projection counts.
            let off = frame.axes[(i + 1) % 3] * 0.8 + frame.axes[(i + 2) % 3] * -0.5;
            let r1 = ray_to(EYE, frame.origin + a * 1.7 + off);
            let Some(Op::Translate(t)) = d.update(&r1, None) else { panic!("{space:?}: a translation") };
            assert!((t - a * t.dot(a)).length() < 1e-9, "{space:?} axis {i}: no sideways motion, got {t:?}");
            assert!(t.dot(a) > 0.3, "{space:?} axis {i}: the move follows the pointer along the axis, got {}", t.dot(a));

            // The bone's world position moves by exactly `t`, through a
            // rotated, non-uniformly scaled parent.
            let p = parent();
            let before = world_of(&p, &start()).w_axis.truncate();
            let (new, err) = apply_to_local(&Op::Translate(t), &frame, &start(), &p).expect("applies");
            let after = world_of(&p, &new).w_axis.truncate();
            assert!(close(after - before, t), "{space:?} axis {i}: world displacement {:?} vs {t:?}", after - before);
            assert!(err < 1e-6, "a pure move has no fit error ({err})");
            // Rotation and scale of the bone are untouched by a move.
            assert!(new.r.iter().zip(start().r).all(|(a, b)| (a - b).abs() < 1e-9), "rotation untouched: {:?}", new.r);
            assert!(new.s.iter().zip(start().s).all(|(a, b)| (a - b).abs() < 1e-9), "scale untouched: {:?}", new.s);
        }
    }
}

#[test]
fn an_exact_pointer_on_the_axis_gives_the_exact_distance() {
    let f = Frame::world(DVec3::new(1.0, 2.0, 3.0));
    let mut d = Drag::begin(Mode::Translate, Handle::Axis(1), f, view_dir(), &ray_to(EYE, f.origin + DVec3::Y * 2.0)).unwrap();
    let Some(Op::Translate(t)) = d.update(&ray_to(EYE, f.origin + DVec3::Y * 5.0), None) else { panic!() };
    assert!(close(t, DVec3::Y * 3.0), "{t:?}");
}

#[test]
fn a_plane_drag_stays_in_its_plane() {
    for (space, frame) in frames() {
        for i in 0..3 {
            let (u, v) = (frame.axes[(i + 1) % 3], frame.axes[(i + 2) % 3]);
            let p0 = frame.origin + u * 0.4 + v * 0.4;
            let mut d = Drag::begin(Mode::Translate, Handle::Plane(i), frame, view_dir(), &ray_to(EYE, p0)).expect("starts");
            let p1 = frame.origin + u * 1.1 - v * 0.2;
            let Some(Op::Translate(t)) = d.update(&ray_to(EYE, p1), None) else { panic!() };
            assert!(t.dot(frame.axes[i]).abs() < 1e-9, "{space:?} plane {i}: no motion along the normal");
            assert!(close(t, p1 - p0), "{space:?} plane {i}: {t:?} vs {:?}", p1 - p0);
        }
    }
}

#[test]
fn rotation_about_a_ring_is_the_dragged_angle() {
    for (space, frame) in frames() {
        for i in 0..3 {
            let (u, v, n) = (frame.axes[(i + 1) % 3], frame.axes[(i + 2) % 3], frame.axes[i]);
            let at = |a: f64| frame.origin + (u * a.cos() + v * a.sin()) * 0.8;
            let mut d = Drag::begin(Mode::Rotate, Handle::Ring(i), frame, view_dir(), &ray_to(EYE, at(0.3))).expect("starts");
            // Steps of 30Ã‚Â° keep every step below half a turn (as a mouse does).
            let mut last = None;
            for k in 1..=6 {
                last = d.update(&ray_to(EYE, at(0.3 + 0.5 * k as f64)), None);
            }
            let Some(Op::Rotate { axis, angle }) = last else { panic!() };
            assert!(close(axis, n), "{space:?} ring {i}: about the ring's axis");
            assert!((angle - 3.0).abs() < 1e-6, "{space:?} ring {i}: 6 Ãƒâ€” 0.5 rad = 3 rad, got {angle}");
        }
    }
}

#[test]
fn rotating_turns_the_bone_head_about_the_pivot_in_any_parent() {
    let p = parent();
    for (space, frame) in frames() {
        let op = Op::Rotate { axis: frame.axes[1], angle: 0.8 };
        let before = world_of(&p, &start());
        let (new, _) = apply_to_local(&op, &frame, &start(), &p).expect("applies");
        let after = world_of(&p, &new);
        let q = DQuat::from_axis_angle(frame.axes[1], 0.8);
        let head = before.w_axis.truncate();
        let want = frame.origin + q * (head - frame.origin);
        assert!(close(after.w_axis.truncate(), want), "{space:?}: head {:?} vs {want:?}", after.w_axis.truncate());
    }
}

#[test]
fn rotating_under_a_uniform_parent_is_exact() {
    let r = DQuat::from_axis_angle(DVec3::new(0.0, 1.0, 1.0).normalize(), 0.5);
    let p = DMat4::from_scale_rotation_translation(DVec3::splat(2.0), r, DVec3::new(1.0, 0.0, 0.0));
    let bone_world = world_of(&p, &start());
    let frame = Frame::for_space(Space::Local, bone_world.w_axis.truncate(), &bone_world, &p);
    let op = Op::Rotate { axis: frame.axes[2], angle: -0.6 };
    let (new, err) = apply_to_local(&op, &frame, &start(), &p).unwrap();
    assert!(err < 1e-9, "no shear, no error: {err}");
    let want = delta_matrix(&op, &frame) * bone_world;
    let got = world_of(&p, &new);
    assert!((want.to_cols_array().iter().zip(got.to_cols_array()).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max)) < 1e-9);
}

#[test]
fn a_skewed_parent_reports_the_shear_it_cannot_represent() {
    let p = parent();
    let bone_world = world_of(&p, &start());
    let frame = Frame::world(bone_world.w_axis.truncate());
    let op = Op::Rotate { axis: DVec3::new(0.3, 1.0, 0.2).normalize(), angle: 1.0 };
    let (_, err) = apply_to_local(&op, &frame, &start(), &p).unwrap();
    assert!(err > 1e-3, "a world rotation under a rotated, non-uniformly scaled parent shears the bone ({err})");
}

#[test]
fn scaling_an_axis_is_the_ratio_of_the_distances() {
    let f = Frame::world(DVec3::ZERO);
    let mut d = Drag::begin(Mode::Scale, Handle::Axis(0), f, view_dir(), &ray_to(EYE, DVec3::X * 2.0)).unwrap();
    let Some(Op::Scale(k)) = d.update(&ray_to(EYE, DVec3::X * 3.0), None) else { panic!() };
    assert!(close(k, DVec3::new(1.5, 1.0, 1.0)), "{k:?}");
    let (new, _) = apply_to_local(&Op::Scale(k), &f, &Trs::IDENTITY, &DMat4::IDENTITY).unwrap();
    assert!((new.s[0] - 1.5).abs() < EPS && (new.s[1] - 1.0).abs() < EPS && (new.s[2] - 1.0).abs() < EPS, "{:?}", new.s);
    // Never through zero.
    let Some(Op::Scale(k)) = d.update(&ray_to(EYE, DVec3::X * -3.0), None) else { panic!() };
    assert!(k.x >= MIN_SCALE_FACTOR, "{k:?}");
}

#[test]
fn the_centre_scales_uniformly() {
    let f = Frame::world(DVec3::ZERO);
    let vd = DVec3::NEG_Z;
    let eye = DVec3::new(0.0, 0.0, 10.0);
    let mut d = Drag::begin(Mode::Scale, Handle::Screen, f, vd, &ray_to(eye, DVec3::new(1.0, 0.0, 0.0))).unwrap();
    let Some(Op::Scale(k)) = d.update(&ray_to(eye, DVec3::new(0.0, 2.0, 0.0)), None) else { panic!() };
    assert!(close(k, DVec3::splat(2.0)), "{k:?}");
}

#[test]
fn snapping_uses_the_configured_steps() {
    assert!((snap(0.37, 0.1) - 0.4).abs() < EPS);
    assert!((snap(-0.37, 0.1) + 0.4).abs() < EPS);
    assert_eq!(snap(0.37, 0.0), 0.37, "a zero step disables snapping");

    let f = Frame::world(DVec3::ZERO);
    let mut d = Drag::begin(Mode::Translate, Handle::Axis(0), f, view_dir(), &ray_to(EYE, DVec3::X)).unwrap();
    let st = Steps { distance: 0.25, ..steps() };
    let Some(Op::Translate(t)) = d.update(&ray_to(EYE, DVec3::X * 1.4), Some(&st)) else { panic!() };
    assert!(close(t, DVec3::X * 0.5), "0.4 snaps to 0.5 with a 0.25 step: {t:?}");

    // Rotation snaps to 15Ã‚Â° by default.
    let mut r = Drag::begin(Mode::Rotate, Handle::Ring(2), f, DVec3::NEG_Z, &ray_to(DVec3::new(0.0, 0.0, 10.0), DVec3::new(0.8, 0.0, 0.0))).unwrap();
    let a = 40f64.to_radians();
    let Some(Op::Rotate { angle, .. }) = r.update(&ray_to(DVec3::new(0.0, 0.0, 10.0), DVec3::new(0.8 * a.cos(), 0.8 * a.sin(), 0.0)), Some(&steps())) else {
        panic!()
    };
    assert!((angle.to_degrees() - 45.0).abs() < 1e-6, "40Ã‚Â° snaps to 45Ã‚Â°, got {}", angle.to_degrees());

    // Scale snaps to 0.1.
    let mut s = Drag::begin(Mode::Scale, Handle::Axis(0), f, view_dir(), &ray_to(EYE, DVec3::X * 2.0)).unwrap();
    let Some(Op::Scale(k)) = s.update(&ray_to(EYE, DVec3::X * 2.46), Some(&steps())) else { panic!() };
    assert!((k.x - 1.2).abs() < 1e-9, "{k:?}");
}

#[test]
fn nudges_are_one_step_in_the_chosen_axis() {
    let f = Frame::for_space(Space::Local, DVec3::ZERO, &DMat4::from_quat(DQuat::from_rotation_z(0.5)), &DMat4::IDENTITY);
    let st = steps();
    let Op::Translate(a) = nudge(Mode::Translate, &f, 0, 1.0, &st, false) else { panic!() };
    assert!(close(a, f.axes[0] * 0.1));
    let Op::Translate(b) = nudge(Mode::Translate, &f, 1, -1.0, &st, true) else { panic!() };
    assert!(close(b, f.axes[1] * -0.01));
    let Op::Rotate { axis, angle } = nudge(Mode::Rotate, &f, 2, 1.0, &st, false) else { panic!() };
    assert!(close(axis, f.axes[2]) && (angle.to_degrees() - 15.0).abs() < 1e-9);
    assert_eq!(nudge(Mode::Scale, &f, 1, 1.0, &st, false), Op::Scale(DVec3::new(1.0, 1.1, 1.0)));
}

// ---- picking: an orthographic view looking down -Z, 100 px per unit

fn ortho(p: DVec3) -> Option<DVec2> {
    Some(DVec2::new(200.0 + p.x * 100.0, 200.0 - p.y * 100.0))
}

fn ortho_view() -> View {
    View { right: DVec3::X, up: DVec3::Y, dir: DVec3::NEG_Z }
}

#[test]
fn picking_prefers_the_centre_then_axes_then_planes() {
    let f = Frame::world(DVec3::ZERO);
    let v = ortho_view();
    let pick_t = |x: f64, y: f64| pick(Mode::Translate, &f, 1.0, &v, &ortho, DVec2::new(x, y));
    assert_eq!(pick_t(200.0, 200.0), Some(Handle::Screen));
    assert_eq!(pick_t(250.0, 202.0), Some(Handle::Axis(0)));
    assert_eq!(pick_t(198.0, 150.0), Some(Handle::Axis(1)));
    assert_eq!(pick_t(245.0, 155.0), Some(Handle::Plane(2)), "the XY square sits between the arms");
    assert_eq!(pick_t(400.0, 400.0), None);
    let pick_s = |x: f64, y: f64| pick(Mode::Scale, &f, 1.0, &v, &ortho, DVec2::new(x, y));
    assert_eq!(pick_s(250.0, 200.0), Some(Handle::Axis(0)));
    assert_eq!(pick_s(245.0, 155.0), None, "scale has no plane handles");
}

#[test]
fn picking_a_ring_takes_the_nearest_ring() {
    let f = Frame::world(DVec3::ZERO);
    let v = ortho_view();
    let p = |x: f64, y: f64| pick(Mode::Rotate, &f, 1.0, &v, &ortho, DVec2::new(x, y));
    let on_z = 80.0 * std::f64::consts::FRAC_1_SQRT_2;
    assert_eq!(p(200.0 + on_z, 200.0 - on_z), Some(Handle::Ring(2)));
    assert_eq!(p(300.0, 200.0), Some(Handle::ViewRing), "the outer ring faces the camera");
    assert_eq!(p(230.0, 170.0), None, "the middle of a ring is not a handle");
}

#[test]
fn the_gizmo_keeps_its_size_on_screen() {
    let fov = 45f64.to_radians();
    for depth in [0.5, 4.0, 300.0] {
        let len = gizmo_length(depth, fov, 600.0);
        let px = len * 600.0 / (2.0 * depth * (fov * 0.5).tan());
        assert!((px - GIZMO_POINTS).abs() < 1e-9, "depth {depth}: {px} px");
    }
}

// ---- drawing

fn style(palette: HeatPalette, bold: bool) -> Style {
    Style { palette, bold }
}

#[test]
fn colour_blind_axis_colours_are_far_apart_and_letters_differ() {
    for palette in [HeatPalette::Classic, HeatPalette::ColorblindSafe] {
        for i in 0..3 {
            let (a, b) = (axis_color(palette, i), axis_color(palette, i + 1));
            let d: f32 = (0..3).map(|c| (a[c] - b[c]).abs()).sum();
            assert!(d > 0.5, "{palette:?}: axes {i} and {} are distinguishable", i + 1);
        }
    }
    // The letters are three different shapes, so colour is never the only cue.
    assert_ne!(glyph(0), glyph(1));
    assert_ne!(glyph(1), glyph(2));
    assert_ne!(glyph(0), glyph(2));
    assert_ne!(hover_color(HeatPalette::ColorblindSafe), axis_color(HeatPalette::ColorblindSafe, 0));
}

#[test]
fn the_drawn_gizmo_follows_mode_hover_and_drag() {
    let f = Frame::world(DVec3::ZERO);
    let v = ortho_view();
    let st = style(HeatPalette::Classic, false);
    let t = lines(Mode::Translate, &f, 1.0, &v, st, None, None);
    let r = lines(Mode::Rotate, &f, 1.0, &v, st, None, None);
    let s = lines(Mode::Scale, &f, 1.0, &v, st, None, None);
    assert!(!t.is_empty() && !r.is_empty() && !s.is_empty());
    assert_ne!(t.len(), s.len(), "arrows and cubes are different shapes");
    // Hover lights exactly the handle in the highlight colour.
    let hot = lines(Mode::Translate, &f, 1.0, &v, st, Some(Handle::Axis(0)), None);
    assert!(hot.iter().any(|g| g.color == hover_color(HeatPalette::Classic)));
    assert!(t.iter().all(|g| g.color != hover_color(HeatPalette::Classic)));
    // While dragging only the grabbed handle remains.
    let drag = lines(Mode::Translate, &f, 1.0, &v, st, None, Some(Handle::Axis(1)));
    assert!(!drag.is_empty() && drag.iter().all(|g| g.color == hover_color(HeatPalette::Classic)), "the grabbed handle alone, lit");
    // High contrast draws heavier lines.
    let bold = lines(Mode::Translate, &f, 1.0, &v, style(HeatPalette::Classic, true), None, None);
    assert!(bold.len() > t.len());
    // The axes end at the requested length.
    let far = t.iter().flat_map(|g| [g.a, g.b]).map(|p| p.x).fold(f64::MIN, f64::max);
    assert!(far > 1.0 && far < 1.5, "X arrow tip and its letter lie just beyond 1.0: {far}");
}

#[test]
fn a_zero_operation_changes_nothing() {
    let f = Frame::world(DVec3::ZERO);
    let (t, e) = apply_to_local(&Op::Translate(DVec3::ZERO), &f, &start(), &parent()).unwrap();
    assert_eq!(t, start());
    assert_eq!(e, 0.0);
    // A parent that cannot be inverted gives no answer instead of NaNs.
    let singular = DMat4::from_scale(DVec3::new(1.0, 0.0, 1.0));
    assert!(apply_to_local(&Op::Translate(DVec3::X), &f, &start(), &singular).is_none());
}

#[test]
fn rays_parallel_to_the_handle_do_not_start_a_drag() {
    let f = Frame::world(DVec3::ZERO);
    let along_x = Ray::new(DVec3::new(-5.0, 0.0, 0.0), DVec3::X);
    assert!(Drag::begin(Mode::Translate, Handle::Axis(0), f, view_dir(), &along_x).is_none());
    assert!(Drag::begin(Mode::Rotate, Handle::Axis(0), f, view_dir(), &along_x).is_none(), "a handle of the wrong mode");
}
