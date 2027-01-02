//! Pelvic opening (ADR-0089) on a synthetic crotch: two walls meeting at the
//! midline, weighted about half to each thigh like the owner's model, with
//! a buttock cleft behind, inner-thigh skin in front, a floor above and the
//! outer hip, at known places, at several sizes and both facings.

use crate::pelvic::*;
use crate::testbody;
use bw_ir::{AnimPath, AnimTarget, IrAnimChannel, IrAnimationClip, IrBlendShape, IrScene, PoseDriverMode};
use bw_rig_engine::{Deformed, ScenePose, apply_pose_drivers, deform_mesh, full_weights};

use crate::testbody::{CROTCH_WALL_X as WALL_X, Crotch as Fixture, CrotchPart as Part, THIGH_L, THIGH_R, crotch as fixture};


fn shape<'a>(sc: &'a IrScene, name: &str) -> &'a IrBlendShape {
    sc.meshes[0].blend_shapes.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no shape {name}"))
}

fn len(d: [f32; 3]) -> f64 {
    ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) as f64).sqrt()
}

/// Both thighs turned out (about her forward axis) by `out_l`, `out_r`
/// degrees and forward by `fwd` degrees.
fn thighs(sc: &IrScene, out_l: f64, out_r: f64, fwd: f64, zs: f64) -> ScenePose {
    let mut p = ScenePose::rest(sc);
    let q = |axis: [f64; 3], deg: f64| {
        let h = deg.to_radians() * 0.5;
        [axis[0] * h.sin(), axis[1] * h.sin(), axis[2] * h.sin(), h.cos()]
    };
    for (bone, out, s) in [(THIGH_L, out_l, 1.0), (THIGH_R, out_r, -1.0)] {
        // Out first: about +z, straight down turns toward +x (her left, in
        // both facings). Then forward: about -x, down turns toward +z; the
        // body facing -z turns about +x.
        let r_out = q([0.0, 0.0, 1.0], s * out);
        let r_fwd = q([-zs, 0.0, 0.0], fwd);
        p.skeletons[0].locals[bone].r = bw_math::quat_mul(r_fwd, r_out);
    }
    p
}

fn deform(sc: &IrScene, pose: &ScenePose) -> Deformed {
    let mut wts = full_weights(sc, None);
    apply_pose_drivers(sc, pose, &mut wts);
    let mut o = Deformed::default();
    let mw = if sc.meshes[0].blend_shapes.is_empty() { None } else { Some(&wts[0][..]) };
    deform_mesh(sc, 0, pose, mw, None, &mut o);
    o
}

fn driver_weights(sc: &IrScene, pose: &ScenePose) -> [f32; 2] {
    let mut wts = full_weights(sc, None);
    apply_pose_drivers(sc, pose, &mut wts);
    let names: Vec<&str> = sc.meshes[0].blend_shapes.iter().map(|b| b.name.as_str()).collect();
    SHAPES.map(|s| wts[0][names.iter().position(|n| *n == s).unwrap()])
}

/// Distance between the centroids of the two walls.
fn gap(o: &Deformed, parts: &[Part]) -> f64 {
    let c = |want: Part| {
        let mut a = [0.0f64; 3];
        let mut n = 0.0;
        for (i, p) in parts.iter().enumerate() {
            if *p == want {
                for k in 0..3 {
                    a[k] += o.positions[i][k] as f64;
                }
                n += 1.0;
            }
        }
        a.map(|x| x / n)
    };
    bw_math::length(bw_math::sub(c(Part::WallL), c(Part::WallR)))
}

#[test]
fn pelvic_opening_moves_only_the_walls_outward_at_any_size_and_facing() {
    for zs in [1.0, -1.0] {
        for k in [0.5, 1.0, 2.0] {
            let Fixture { mut scene, parts } = fixture(k, zs, false);
            let skin_before = scene.meshes[0].skin.clone();
            let pos_before = scene.meshes[0].positions.clone();
            let rep = add_pelvic_soft_tissue(&mut scene, 3, &PelvicOptions::default()).unwrap();
            let ctx = format!("size {k} facing {zs}");
            // Found exactly the two walls: not the cleft, the thighs' skin,
            // the floor or the outer hips.
            let nwall = parts.iter().filter(|p| matches!(p, Part::WallL | Part::WallR)).count();
            assert_eq!(rep.walls, nwall, "{ctx}");
            let u = |v: f64| v / k;
            assert!((u(rep.heights.0) + 0.16).abs() < 1e-6 && (u(rep.heights.1) + 0.08).abs() < 1e-6, "{ctx}: heights {:?}", rep.heights);
            assert!((u(rep.depths.0) + 0.01).abs() < 1e-6 && (u(rep.depths.1) - 0.07).abs() < 1e-6, "{ctx}: depths {:?}", rep.depths);
            assert!((u(rep.half_width) - WALL_X).abs() < 1e-6, "{ctx}");
            // Full move: opening x hip half-width (0.1 at unit size).
            let full = 0.03 * 0.1 * k;
            for (s, side) in rep.sides.iter().enumerate() {
                assert_eq!(side.shape, SHAPES[s]);
                assert_eq!(side.thigh, ["thigh_l", "thigh_r"][s], "each side driven by its own thigh");
                assert_eq!(side.mode, PoseDriverMode::Swing, "testbody thighs run along -Y: a twist does not count");
                assert_eq!(side.meshes, 1);
                assert!((side.max_delta - full).abs() < 1e-6 * k, "{ctx}: {side:?}");
            }
            // Per vertex: each side's walls move out along her left / right
            // by the full amount; nothing else of note moves; nothing moves
            // across the midline; the weights, positions and skin stay.
            let m = &scene.meshes[0];
            assert_eq!(m.positions, pos_before);
            assert_eq!(&m.skin, &skin_before, "the weights do not change");
            let (l, r) = (shape(&scene, SHAPES[0]), shape(&scene, SHAPES[1]));
            assert_eq!(l.default_weight, 0.0);
            for (i, p) in parts.iter().enumerate() {
                let (dl, dr) = (l.position_deltas[i], r.position_deltas[i]);
                let x = m.positions[i][0] as f64;
                match p {
                    Part::WallL => {
                        assert!((dl[0] as f64 - full).abs() < 1e-6 * k && dl[1].abs() < 1e-7 && dl[2].abs() < 1e-7, "{ctx}: left wall {i} {dl:?}");
                        assert_eq!(len(dr), 0.0, "{ctx}: the right shape moves the left wall");
                    }
                    Part::WallR => {
                        assert!((dr[0] as f64 + full).abs() < 1e-6 * k && len(dl) == 0.0, "{ctx}: right wall {i} {dr:?} {dl:?}");
                    }
                    Part::Cleft | Part::Thigh | Part::Outer => {
                        assert_eq!((len(dl), len(dr)), (0.0, 0.0), "{ctx}: {p:?} vertex {i} at {:?} moves", m.positions[i]);
                    }
                    Part::Floor => {
                        if x.abs() < 1e-9 {
                            assert_eq!((len(dl), len(dr)), (0.0, 0.0), "{ctx}: the midline moves");
                        }
                        assert!(dl[0] >= 0.0 && dr[0] <= 0.0 && (x >= 0.0 || len(dl) == 0.0) && (x <= 0.0 || len(dr) == 0.0), "{ctx}: floor {i} x {x} {dl:?} {dr:?}");
                    }
                }
            }
            // Drivers: one per thigh, a weight on its own side's shape only.
            assert_eq!(scene.rig.pose_drivers.len(), 2);
            for (s, d) in scene.rig.pose_drivers.iter().enumerate() {
                assert_eq!(d.name, SHAPES[s]);
                assert_eq!((d.bone.skeleton, d.bone.bone), (3, scene.skeletons[0].bones[[THIGH_L, THIGH_R][s]].id));
                assert!(d.enabled && d.poses.len() == POSES.len());
                assert!(d.poses.iter().all(|p| p.morphs.len() == 1 && p.morphs[0].shape == SHAPES[s] && p.morphs[0].mesh == m.id));
                assert!(d.poses[0].rotation.iter().zip([0.0, 0.0, 0.0, 1.0]).all(|(a, b)| (a - b).abs() < 1e-9), "legs straight down = the bind pose here");
            }
            assert!(bw_ir::validate(&scene).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{:?}", bw_ir::validate(&scene));
            let again = add_pelvic_soft_tissue(&mut scene, 3, &PelvicOptions::default());
            assert!(again.as_ref().is_err_and(|e| e.contains("already")), "twice is refused: {again:?}");
        }
    }
}

#[test]
fn pelvic_opening_parts_when_the_thighs_spread_and_stays_shut_walking() {
    for zs in [1.0, -1.0] {
        let Fixture { scene: before, parts } = fixture(1.0, zs, false);
        let mut sc = before.clone();
        add_pelvic_soft_tissue(&mut sc, 3, &PelvicOptions::default()).unwrap();
        let full = 0.03 * 0.1;
        let rest = ScenePose::rest(&sc);
        assert_eq!(driver_weights(&sc, &rest).map(|x| (x * 1e3).round()), [0.0, 0.0], "rest: shut");
        assert!((gap(&deform(&sc, &rest), &parts) - gap(&deform(&before, &rest), &parts)).abs() < 1e-9);
        // Spread 45 degrees: full on both sides, the walls part by about
        // twice the move (less the skinning's blend of the two thighs).
        let spread = thighs(&sc, 45.0, 45.0, 0.0, zs);
        let wts = driver_weights(&sc, &spread);
        assert!(wts.iter().all(|w| (w - 1.0).abs() < 0.02), "facing {zs}: spread {wts:?}");
        let opened = gap(&deform(&sc, &spread), &parts) - gap(&deform(&before, &spread), &parts);
        assert!((1.3 * full..2.05 * full).contains(&opened), "facing {zs}: opened {opened} of {full} a side");
        // Part way: 25 degrees out is 0.6.
        let part = driver_weights(&sc, &thighs(&sc, 25.0, 25.0, 0.0, zs));
        assert!(part.iter().all(|w| (w - 0.6).abs() < 0.05), "facing {zs}: 25 degrees {part:?}");
        // One leg out: only its side opens.
        let one = driver_weights(&sc, &thighs(&sc, 45.0, 0.0, 0.0, zs));
        assert!(one[0] > 0.95 && one[1].abs() < 0.02, "facing {zs}: left leg out {one:?}");
        let one = driver_weights(&sc, &thighs(&sc, 0.0, 45.0, 0.0, zs));
        assert!(one[1] > 0.95 && one[0].abs() < 0.02, "facing {zs}: right leg out {one:?}");
        // Legs crossed in: shut (no negative weight pulls the walls in).
        let crossed = driver_weights(&sc, &thighs(&sc, -15.0, -15.0, 0.0, zs));
        assert!(crossed.iter().all(|w| w.abs() < 0.02), "facing {zs}: crossed {crossed:?}");
        // Walking or kicking forward: shut.
        let kick = thighs(&sc, 0.0, 0.0, 45.0, zs);
        let wk = driver_weights(&sc, &kick);
        assert!(wk.iter().all(|w| w.abs() < 0.02), "facing {zs}: kick {wk:?}");
        let moved = gap(&deform(&sc, &kick), &parts) - gap(&deform(&before, &kick), &parts);
        assert!(moved.abs() < 0.05 * full, "facing {zs}: kick opens {moved}");
        // The other way (knees back) the same.
        let back = driver_weights(&sc, &thighs(&sc, 0.0, 0.0, -25.0, zs));
        assert!(back.iter().all(|w| w.abs() < 0.02), "facing {zs}: back {back:?}");
        // A squat with the knees out: nearly full.
        let squat = driver_weights(&sc, &thighs(&sc, 30.0, 30.0, 90.0, zs));
        assert!(squat.iter().all(|w| (w - 0.9).abs() < 0.05), "facing {zs}: squat {squat:?}");
    }
}

#[test]
fn pelvic_opening_reads_stored_normals_like_its_own() {
    let mut a = fixture(1.0, 1.0, false).scene;
    let mut b = fixture(1.0, 1.0, true).scene;
    let ra = add_pelvic_soft_tissue(&mut a, 3, &PelvicOptions::default()).unwrap();
    let rb = add_pelvic_soft_tissue(&mut b, 3, &PelvicOptions::default()).unwrap();
    assert_eq!(ra.walls, rb.walls);
    for s in SHAPES {
        for (x, y) in shape(&a, s).position_deltas.iter().zip(&shape(&b, s).position_deltas) {
            assert!((0..3).all(|k| (x[k] - y[k]).abs() < 1e-7), "{s}: {x:?} vs {y:?}");
        }
    }
    // Normals flipped outward (wrong way for walls): nothing found.
    let mut c = fixture(1.0, 1.0, true).scene;
    for n in &mut c.meshes[0].normals {
        *n = n.map(|x| -x);
    }
    assert!(add_pelvic_soft_tissue(&mut c, 3, &PelvicOptions::default()).unwrap_err().contains("no opening"));
}

#[test]
fn pelvic_opening_scales_with_the_options_and_widens_morph_keys() {
    let mut sc = fixture(1.0, 1.0, false).scene;
    let n = sc.meshes[0].positions.len();
    sc.meshes[0].blend_shapes.push(IrBlendShape { name: "smile".into(), position_deltas: vec![[0.0; 3]; n], normal_deltas: None, default_weight: 0.0 });
    let ch = |values: Vec<f32>| IrAnimChannel { target: AnimTarget::Morph { mesh: sc.meshes[0].id }, path: AnimPath::Weights, interpolation: Default::default(), times: vec![0.0, 1.0], values };
    let keyed = ch(vec![0.3, 0.7]);
    sc.animations.push(IrAnimationClip { name: "smiling".into(), channels: vec![keyed] });
    sc.animations.push(IrAnimationClip { name: "still".into(), channels: Vec::new() });
    let opts = PelvicOptions { opening: 0.06, ..PelvicOptions::default() };
    let rep = add_pelvic_soft_tissue(&mut sc, 3, &opts).unwrap();
    assert!((rep.sides[0].max_delta - 0.06 * 0.1).abs() < 1e-7, "{:?}", rep.sides[0]);
    let names: Vec<&str> = sc.meshes[0].blend_shapes.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["smile", SHAPES[0], SHAPES[1]], "appended after her own shapes");
    assert_eq!(rep.widened_clips, ["smiling"]);
    assert_eq!(sc.animations[0].channels[0].values, [0.3, 0.0, 0.0, 0.7, 0.0, 0.0], "each key gains the new shapes at 0");
    assert!(bw_ir::validate(&sc).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{:?}", bw_ir::validate(&sc));
    // Reach: a wider fade reaches the outer edges of the floor.
    let floor_moved = |reach: f64| {
        let mut s = fixture(1.0, 1.0, false).scene;
        add_pelvic_soft_tissue(&mut s, 3, &PelvicOptions { reach, ..PelvicOptions::default() }).unwrap();
        shape(&s, SHAPES[0]).position_deltas.iter().filter(|d| len(**d) > 0.0).count()
    };
    assert!(floor_moved(0.6) > floor_moved(0.3), "a longer reach moves more skin");
}

#[test]
fn pelvic_opening_refuses_a_body_without_one() {
    // The trunk tube: no walls between the legs.
    let mut sc = testbody::body(1.0, 1.0);
    let e = add_pelvic_soft_tissue(&mut sc, 3, &PelvicOptions::default()).unwrap_err();
    assert!(e.contains("no opening"), "{e}");
    assert!(sc.meshes[0].blend_shapes.is_empty() && sc.rig.pose_drivers.is_empty(), "nothing added");
    assert!(add_pelvic_soft_tissue(&mut sc, 99, &PelvicOptions::default()).unwrap_err().contains("missing"));
    // Unbound.
    let mut un = fixture(1.0, 1.0, false).scene;
    un.meshes[0].skin = None;
    assert!(add_pelvic_soft_tissue(&mut un, 3, &PelvicOptions::default()).unwrap_err().contains("no mesh"));
}
