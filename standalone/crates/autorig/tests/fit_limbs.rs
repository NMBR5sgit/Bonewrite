//! Fit skeleton to model, generic limbs (ADR-0073 amendment): legs of a
//! quadruped and a spider spread differently from the rig are turned onto
//! the model's legs; a limb missing from the model is left alone.

use std::collections::BTreeMap;

use bw_autorig::Limits;
use bw_autorig::fit_skeleton::{FitOptions, Fitted, fit_skeleton, joint_positions};
use bw_autorig::testmesh::{TriMesh, scene_of};
use bw_ir::{BoneSide, IrBone, IrScene, IrSkeleton};
use bw_math::{Quat, QUAT_IDENTITY, Trs, Vec3, add, dot, length, normalize, quat_conj, quat_from_to, quat_mul, quat_rotate, scale, sub};

/// A bone: name, parent name, head, tail (world).
type Spec = (String, Option<String>, Vec3, Vec3);

fn skeleton(specs: &[Spec]) -> IrSkeleton {
    let mut world: BTreeMap<String, (Quat, Vec3, usize)> = BTreeMap::new();
    let mut bones = Vec::new();
    for (i, (name, parent, head, tail)) in specs.iter().enumerate() {
        let r = quat_from_to([0.0, 1.0, 0.0], normalize(sub(*tail, *head)).unwrap());
        let (pr, ph, pi) = parent.as_ref().map_or((QUAT_IDENTITY, [0.0; 3], -1), |p| {
            let (q, h, k) = world[p];
            (q, h, k as i32)
        });
        let local = Trs { t: quat_rotate(quat_conj(pr), sub(*head, ph)), r: quat_mul(quat_conj(pr), r), s: [1.0; 3] };
        let mut b = IrBone::new(i as u32, pi, name.clone(), local, length(sub(*tail, *head)));
        b.side = if name.ends_with(".L") {
            BoneSide::Left
        } else if name.ends_with(".R") {
            BoneSide::Right
        } else {
            BoneSide::Center
        };
        bones.push(b);
        world.insert(name.clone(), (r, *head, i));
    }
    let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    sk
}

fn spec(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3) -> Spec {
    (name.to_string(), parent.map(str::to_string), head, tail)
}

/// A two-bone leg from `root` along `dir`, `len` long.
fn leg(specs: &mut Vec<Spec>, upper: &str, lower: &str, parent: &str, root: Vec3, dir: Vec3, len: f64) {
    let knee = add(root, scale(dir, len * 0.5));
    specs.push(spec(upper, Some(parent), root, knee));
    specs.push(spec(lower, Some(upper), knee, add(root, scale(dir, len))));
}

fn tube(a: Vec3, b: Vec3, r: f64) -> TriMesh {
    TriMesh::tube(a, b, r, 10, 12)
}

/// Fit `sk` to `mesh`, with source bounds equal to the target's (so only
/// the limb pose differs) and no facing turn.
fn fit(mesh: TriMesh, sk: IrSkeleton) -> (Fitted, BTreeMap<String, Vec3>) {
    let mut scene: IrScene = scene_of(vec![mesh]);
    let pts: Vec<Vec3> = scene.meshes[0].positions.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]).collect();
    let lo = pts.iter().fold([f64::MAX; 3], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].min(p[2])]);
    let hi = pts.iter().fold([f64::MIN; 3], |a, p| [a[0].max(p[0]), a[1].max(p[1]), a[2].max(p[2])]);
    let id = sk.id;
    scene.skeletons.push(sk);
    let opts = FitOptions { forward: Some([0.0, 0.0, 1.0]), source_forward: Some([0.0, 0.0, 1.0]), ..FitOptions::default() };
    let f = fit_skeleton(&scene, id, Some((lo, hi)), &opts, &Limits::default()).expect("fits");
    let mut out = scene.clone();
    f.cmd.clone().apply(&mut out).expect("applies");
    let j = joint_positions(&out, f.report.skeleton).into_iter().collect();
    (f, j)
}

/// Distance of `p` from the line through `o` along unit `d`.
fn off_axis(p: Vec3, o: Vec3, d: Vec3) -> f64 {
    let r = sub(p, o);
    length(sub(r, scale(d, dot(r, d))))
}

// ------------------------------------------------------------- quadruped

const HIND: f64 = -0.4;
const FRONT: f64 = 0.4;
const HIP_Y: f64 = 0.55;
const LEG: f64 = 0.5;

fn quad_dir(side: f64, degrees: f64) -> Vec3 {
    let a = degrees.to_radians();
    [side * a.sin(), -a.cos(), 0.0]
}

/// A quadruped (faces +Z) with its legs spread `degrees` outward.
fn quad_mesh(degrees: f64) -> TriMesh {
    let mut parts = vec![tube([0.0, 0.6, -0.55], [0.0, 0.6, 0.55], 0.15), TriMesh::sphere([0.0, 0.75, 0.68], 0.12, 10, 12)];
    for side in [-1.0, 1.0] {
        for z in [HIND, FRONT] {
            let root = [side * 0.1, HIP_Y, z];
            parts.push(tube(root, add(root, scale(quad_dir(side, degrees), LEG)), 0.04));
        }
    }
    TriMesh::union(&parts)
}

/// Its rig with straight legs: `thigh`/`shin` names, which would be
/// humanoid legs in a humanoid skeleton.
fn quad_rig(degrees: f64) -> IrSkeleton {
    let mut s = vec![spec("spine", None, [0.0, 0.6, -0.5], [0.0, 0.6, 0.3]), spec("chest", Some("spine"), [0.0, 0.6, 0.3], [0.0, 0.62, 0.5]), spec("neck", Some("chest"), [0.0, 0.62, 0.5], [0.0, 0.75, 0.62])];
    for (side, sfx) in [(1.0, "L"), (-1.0, "R")] {
        let d = quad_dir(side, degrees);
        leg(&mut s, &format!("thigh.{sfx}"), &format!("shin.{sfx}"), "spine", [side * 0.1, HIP_Y, HIND], d, LEG);
        leg(&mut s, &format!("front_upper.{sfx}"), &format!("front_lower.{sfx}"), "chest", [side * 0.1, HIP_Y, FRONT], d, LEG);
    }
    skeleton(&s)
}

#[test]
fn quadruped_legs_spread_differently_from_the_rig_are_recovered() {
    let degrees = 30.0;
    let (f, j) = fit(quad_mesh(degrees), quad_rig(0.0));
    let r = &f.report;
    eprintln!("quadruped: limbs {:?}; notes {:?}", r.limbs, r.assumptions);
    assert_eq!(r.limbs.len(), 4, "{:?} {:?}", r.limbs, r.assumptions);
    for l in &r.limbs {
        assert!((l.rotated_degrees - degrees).abs() < 3.0, "{l:?}");
    }
    let mut worst = (0.0f64, String::new());
    for (side, sfx) in [(1.0, "L"), (-1.0, "R")] {
        for (z, names) in [(HIND, ["thigh", "shin"]), (FRONT, ["front_upper", "front_lower"])] {
            let (o, d) = ([side * 0.1, HIP_Y, z], quad_dir(side, degrees));
            let tip = add(o, scale(d, LEG));
            for n in [format!("{}.{sfx}", names[1]), format!("{}.{sfx}#tail", names[1])] {
                let e = off_axis(j[&n], o, d);
                if e > worst.0 {
                    worst = (e, n.clone());
                }
            }
            let e = length(sub(j[&format!("{}.{sfx}#tail", names[1])], tip));
            assert!(e < 0.04, "{} tip {e} from the model's", names[1]);
        }
    }
    eprintln!("quadruped: worst joint {:.4} off the leg axis ({})", worst.0, worst.1);
    assert!(worst.0 < 0.02, "{} is {} off its leg", worst.1, worst.0);
}

#[test]
fn a_rig_already_in_the_models_pose_is_not_turned() {
    let (f, _) = fit(quad_mesh(20.0), quad_rig(20.0));
    assert_eq!(f.report.limbs.len(), 4, "{:?}", f.report.assumptions);
    assert!(f.report.limbs.iter().all(|l| l.rotated_degrees == 0.0), "{:?}", f.report.limbs);
}

// ---------------------------------------------------------------- spider

const AZIMUTHS: [f64; 4] = [35.0, 70.0, 110.0, 145.0];
const BODY_Y: f64 = 0.35;

fn spider_dir(side: f64, azimuth: f64, elevation: f64) -> Vec3 {
    let (a, e) = (azimuth.to_radians(), elevation.to_radians());
    [side * a.sin() * e.cos(), e.sin(), a.cos() * e.cos()]
}

fn spider_root(side: f64, azimuth: f64) -> Vec3 {
    add([0.0, BODY_Y, 0.0], scale(spider_dir(side, azimuth, 0.0), 0.12))
}

/// An eight-legged model, legs at `elevation`; leg `missing` (1-based,
/// left side) left out.
fn spider_mesh(elevation: f64, missing: Option<usize>) -> TriMesh {
    let mut parts = vec![TriMesh::sphere([0.0, BODY_Y, 0.0], 0.13, 12, 16), TriMesh::sphere([0.0, BODY_Y, 0.2], 0.07, 8, 10)];
    for (side, left) in [(1.0, true), (-1.0, false)] {
        for (k, az) in AZIMUTHS.iter().enumerate() {
            if left && missing == Some(k + 1) {
                continue;
            }
            let root = spider_root(side, *az);
            parts.push(tube(root, add(root, scale(spider_dir(side, *az, elevation), 0.5)), 0.025));
        }
    }
    TriMesh::union(&parts)
}

fn spider_rig(elevation: f64) -> IrSkeleton {
    let mut s = vec![spec("body", None, [0.0, BODY_Y, -0.1], [0.0, BODY_Y, 0.1]), spec("head", Some("body"), [0.0, BODY_Y, 0.1], [0.0, BODY_Y, 0.25])];
    for (side, sfx) in [(1.0, "L"), (-1.0, "R")] {
        for (k, az) in AZIMUTHS.iter().enumerate() {
            leg(&mut s, &format!("leg{}.{sfx}", k + 1), &format!("leg{}_tip.{sfx}", k + 1), "body", spider_root(side, *az), spider_dir(side, *az, elevation), 0.5);
        }
    }
    skeleton(&s)
}

#[test]
fn spider_legs_lowered_on_the_model_are_recovered() {
    let (src, tgt) = (-10.0, -40.0);
    let (f, j) = fit(spider_mesh(tgt, None), spider_rig(src));
    let r = &f.report;
    eprintln!("spider: limbs {:?}", r.limbs);
    assert_eq!(r.limbs.len(), 8, "{:?} {:?}", r.limbs, r.assumptions);
    let mut worst = (0.0f64, String::new());
    for (side, sfx) in [(1.0, "L"), (-1.0, "R")] {
        for (k, az) in AZIMUTHS.iter().enumerate() {
            let tip = add(spider_root(side, *az), scale(spider_dir(side, *az, tgt), 0.5));
            let n = format!("leg{}_tip.{sfx}#tail", k + 1);
            let e = length(sub(j[&n], tip));
            if e > worst.0 {
                worst = (e, n);
            }
        }
    }
    eprintln!("spider: worst tip {:.4} from the model's ({})", worst.0, worst.1);
    assert!(worst.0 < 0.04, "{} is {} from the model's tip", worst.1, worst.0);
}

#[test]
fn a_limb_the_model_does_not_have_is_left_alone() {
    let (f, _) = fit(spider_mesh(-40.0, Some(2)), spider_rig(-10.0));
    let r = &f.report;
    // Its mirror limb is left alone too: a read on one side only is how a
    // misread shows.
    assert_eq!(r.limbs.len(), 6, "{:?}", r.limbs);
    assert!(!r.limbs.iter().any(|l| l.bone.starts_with("leg2.")));
    assert!(r.assumptions.iter().any(|a| a.contains("'leg2.L' was not matched")), "{:?}", r.assumptions);
    assert!(r.assumptions.iter().any(|a| a.contains("'leg2.R' was not matched") && a.contains("mirror limb 'leg2.L' could not be read")), "{:?}", r.assumptions);
}

#[test]
fn unsided_limb_names_are_paired_by_their_place() {
    // Names with no side (as some FBX and glTF exports have): the legs are
    // off the model's symmetry plane and each is the other's reflection.
    let mut sk = quad_rig(0.0);
    for b in &mut sk.bones {
        b.name = b.name.replace(".L", "_a").replace(".R", "_b");
        b.side = BoneSide::None;
    }
    let (f, j) = fit(quad_mesh(30.0), sk);
    let r = &f.report;
    assert_eq!(r.limbs.len(), 4, "{:?} {:?}", r.limbs, r.assumptions);
    let tip = add([0.1, HIP_Y, HIND], scale(quad_dir(1.0, 30.0), LEG));
    assert!(length(sub(j["shin_a#tail"], tip)) < 0.04, "{:?}", j["shin_a#tail"]);
    // The spine and neck (on the plane) are not limbs.
    assert!(r.limbs.iter().all(|l| l.bone != "neck" && l.bone != "chest"), "{:?}", r.limbs);
}