//! `--retarget` and `--resample` end to end (ADR-0055): the BVH walk fixture
//! onto a humanoid project skeleton, exported to glTF and imported back.

use bw_ir::{IrBone, IrScene, IrSkeleton};
use bw_math::{Quat, Trs};
use bw_plugin_host::Trust;
use bw_rig_engine::{Pose, node_world_matrices, sample_clip, skeleton_node_world};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn bw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_retarget_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// (name, parent, offset in BVH centimetres, humanoid name): the fixture's
/// joints under Blender-style names.
const BONES: [(&str, i32, [f64; 3], &str); 17] = [
    ("hips", -1, [0.0, 0.0, 0.0], "hips"),
    ("spine", 0, [0.0, 10.0, 0.0], "spine"),
    ("chest", 1, [0.0, 15.0, 0.0], "chest"),
    ("neck", 2, [0.0, 15.0, 0.0], "neck"),
    ("head", 3, [0.0, 8.0, 0.0], "head"),
    ("shoulder.L", 2, [5.0, 12.0, 0.0], "leftShoulder"),
    ("upperarm.L", 5, [12.0, 0.0, 0.0], "leftUpperArm"),
    ("lowerarm.L", 6, [25.0, 0.0, 0.0], "leftLowerArm"),
    ("shoulder.R", 2, [-5.0, 12.0, 0.0], "rightShoulder"),
    ("upperarm.R", 8, [-12.0, 0.0, 0.0], "rightUpperArm"),
    ("lowerarm.R", 9, [-25.0, 0.0, 0.0], "rightLowerArm"),
    ("thigh.L", 0, [9.0, -6.0, 0.0], "leftUpperLeg"),
    ("shin.L", 11, [0.0, -42.0, 0.0], "leftLowerLeg"),
    ("foot.L", 12, [0.0, -40.0, 0.0], "leftFoot"),
    ("thigh.R", 0, [-9.0, -6.0, 0.0], "rightUpperLeg"),
    ("shin.R", 14, [0.0, -42.0, 0.0], "rightLowerLeg"),
    ("foot.R", 15, [0.0, -40.0, 0.0], "rightFoot"),
];

/// A humanoid skeleton with the fixture's proportions at 90 %, in metres,
/// standing on y = 0.
fn humanoid_target() -> IrScene {
    let k = 0.009;
    let bones = BONES
        .iter()
        .enumerate()
        .map(|(i, (name, parent, off, human))| {
            let t = if i == 0 { [0.0, 88.0 * k, 0.0] } else { off.map(|x| x * k) };
            let mut b = IrBone::new(i as u32, *parent, *name, Trs { t, ..Trs::IDENTITY }, 0.1);
            b.standard_map.insert("humanoid".into(), (*human).into());
            b
        })
        .collect();
    let mut sk = IrSkeleton { id: 0, name: "character".into(), bones, root_count: 0 };
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..IrScene::default() }
}

/// World rotation and position of bone `name` of the first skeleton at `t`.
fn world(scene: &IrScene, t: f32, name: &str) -> (Quat, [f64; 3]) {
    let clip = &scene.animations[0];
    let sk = &scene.skeletons[0];
    let locals = sample_clip(scene, clip, t).pose.skeletons[0].locals.clone();
    let node = skeleton_node_world(scene, 0, &node_world_matrices(scene));
    let i = sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
    let m = bw_math::mat4_mul(&node, &Pose { locals }.world(sk)[i]);
    (Trs::from_mat4(&m).0.r, [m[12], m[13], m[14]])
}

fn same_rot(a: Quat, b: Quat) -> bool {
    a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>().abs() > 1.0 - 1e-5
}

fn import(path: &Path) -> IrScene {
    let none: [PathBuf; 0] = [];
    let (reg, failed) = bw_builtins::registry(Trust::default(), &none);
    assert!(failed.is_empty(), "{failed:?}");
    reg.import(path, Default::default()).unwrap_or_else(|e| panic!("import {}: {e}", path.display())).scene
}

#[test]
fn bvh_walk_onto_a_humanoid_project_and_out_to_gltf() {
    let t = Tmp::new("walk");
    let bvh = fixtures().join("walk_cycle.bvh");
    let char_path = t.p("char.bonewrite");
    bw_project::save(&humanoid_target(), Path::new(&char_path)).unwrap();
    let glb = t.p("out.glb");
    let o = bw(&["--import", &char_path, "--retarget", &bvh.to_string_lossy(), "--export", &glb, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let r = &v["retarget"];
    assert_eq!(r["ok"], true);
    assert_eq!(r["plugin"], "bonewrite.bvh");
    assert_eq!(r["result"]["mapped"], 17, "{}", r["result"]["map"]);
    assert_eq!(r["result"]["root"]["source"], "Hips");
    let codes: Vec<&str> = r["report"]["entries"].as_array().unwrap().iter().map(|e| e["code"].as_str().unwrap()).collect();
    for c in ["RETARGET_MAPPED", "RETARGET_ROOT_SCALE", "RETARGET_SAMPLED", "RETARGET_NO_CONTACT_SOLVE"] {
        assert!(codes.contains(&c), "{c} not in {codes:?}");
    }
    let scale = r["result"]["root_scale"].as_f64().unwrap();
    assert!(scale > 0.8 && scale < 1.0, "{scale}");

    let source = import(&bvh);
    let back = import(Path::new(&glb));
    assert_eq!(back.animations.len(), 1);
    let end = source.animations[0].end_time();
    let (s0, b0) = (world(&source, 0.0, "Hips").1, world(&back, 0.0, "hips").1);
    for k in 0..=8 {
        let time = end * k as f32 / 8.0;
        for (s, b) in [("Hips", "hips"), ("LeftArm", "upperarm.L"), ("RightArm", "upperarm.R"), ("LeftUpLeg", "thigh.L"), ("Spine", "spine")] {
            let (rs, rb) = (world(&source, time, s).0, world(&back, time, b).0);
            assert!(same_rot(rs, rb), "{b} at {time}: source {rs:?}, retargeted {rb:?}");
        }
        // Horizontal root motion scales by the hip-height ratio.
        let (ps, pb) = (world(&source, time, "Hips").1, world(&back, time, "hips").1);
        for axis in [0, 2] {
            assert!(((pb[axis] - b0[axis]) - (ps[axis] - s0[axis]) * scale).abs() < 1e-4, "axis {axis} at {time}: {ps:?} {pb:?}");
        }
    }
}

/// (name, parent, world head in metres, deforms), a template-named A-pose
/// character standing on y = -1 with its hips at the origin, `.L` on -X and
/// toes towards +Z: its left/right labels are mirrored against the BVH's
/// (`Left*` on +X, toes +Z). Clavicles, a two-bone neck, an elbow bent at
/// rest (upper arm 38 degrees down, forearm level), unmapped hands and toes,
/// and free IK controls driven by two-bone IK constraints.
const MIRRORED: [(&str, i32, [f64; 3], bool); 26] = [
    ("spine_01", -1, [0.0, 0.0, 0.0], true),
    ("ik_hand.L", -1, [-0.83, 0.60, -0.05], false),
    ("ik_hand.R", -1, [0.83, 0.60, -0.05], false),
    ("ik_foot.L", -1, [-0.14, -0.99, 0.02], false),
    ("ik_foot.R", -1, [0.14, -0.99, 0.02], false),
    ("spine_02", 0, [0.0, 0.25, 0.0], true),
    ("spine_03", 5, [0.0, 0.50, 0.0], true),
    ("neck_01", 6, [0.0, 0.78, -0.02], true),
    ("neck_02", 7, [0.0, 0.84, -0.02], true),
    ("head_01", 8, [0.0, 0.90, -0.02], true),
    ("clavicle.L", 6, [-0.01, 0.77, -0.04], true),
    ("upperarm.L", 10, [-0.16, 0.80, -0.03], true),
    ("forearm.L", 11, [-0.47, 0.56, -0.08], true),
    ("hand.L", 12, [-0.83, 0.60, -0.05], true),
    ("clavicle.R", 6, [0.01, 0.77, -0.04], true),
    ("upperarm.R", 14, [0.16, 0.80, -0.03], true),
    ("forearm.R", 15, [0.47, 0.56, -0.08], true),
    ("hand.R", 16, [0.83, 0.60, -0.05], true),
    ("thigh.L", 0, [-0.11, -0.10, -0.02], true),
    ("shin.L", 18, [-0.14, -0.54, -0.10], true),
    ("foot.L", 19, [-0.14, -0.99, 0.02], true),
    ("toe.L", 20, [-0.14, -1.00, 0.12], true),
    ("thigh.R", 0, [0.11, -0.10, -0.02], true),
    ("shin.R", 22, [0.14, -0.54, -0.10], true),
    ("foot.R", 23, [0.14, -0.99, 0.02], true),
    ("toe.R", 24, [0.14, -1.00, 0.12], true),
];

fn rot_y(deg: f64) -> Quat {
    let h = deg.to_radians() / 2.0;
    [0.0, h.sin(), 0.0, h.cos()]
}

/// [`MIRRORED`] turned by `turn` degrees about Y. Bones point at their
/// first child (leaves continue their parent's direction; the head points
/// up); `spine_01` is additionally turned 180 degrees about its axis, as
/// the template pelvis is.
fn mirrored_target(turn: f64) -> IrScene {
    use bw_ir::{BoneKey, ConstraintKind, IrConstraint, Target};
    use bw_math::{mat4_inverse, mat4_mul, normalize, quat_from_to, quat_mul, quat_rotate, sub};
    let q = rot_y(turn);
    let head = |i: usize| quat_rotate(q, MIRRORED[i].2);
    let child = |i: usize| (0..MIRRORED.len()).find(|&c| MIRRORED[c].1 == i as i32);
    let mut world = Vec::new();
    for (i, (name, parent, _, _)) in MIRRORED.iter().enumerate() {
        let dir = match (child(i), *parent) {
            _ if *name == "head_01" || name.starts_with("ik_") => [0.0, 1.0, 0.0],
            (Some(c), _) => sub(head(c), head(i)),
            (None, p) if p >= 0 => sub(head(i), head(p as usize)),
            _ => [0.0, 1.0, 0.0],
        };
        let mut r = quat_from_to([0.0, 1.0, 0.0], normalize(dir).unwrap());
        if *name == "spine_01" {
            r = quat_mul(r, rot_y(180.0));
        }
        world.push(Trs { t: head(i), r, ..Trs::IDENTITY }.to_mat4());
    }
    let bones = MIRRORED
        .iter()
        .enumerate()
        .map(|(i, (name, parent, _, deform))| {
            let local = if *parent < 0 { world[i] } else { mat4_mul(&mat4_inverse(&world[*parent as usize]).unwrap(), &world[i]) };
            let len = child(i).map_or(0.1, |c| bw_math::length(sub(head(c), head(i))));
            let mut b = IrBone::new(i as u32, *parent, *name, Trs::from_mat4(&local).0, len);
            b.deform = *deform;
            b
        })
        .collect();
    let mut sk = IrSkeleton { id: 0, name: "Humanoid".into(), bones, root_count: 0 };
    sk.recount_roots();
    let mut scene = IrScene { skeletons: vec![sk], ..IrScene::default() };
    let bone = |n: &str| MIRRORED.iter().position(|b| b.0 == n).unwrap() as u32;
    for (id, (owner, target)) in
        [("forearm.L", "ik_hand.L"), ("forearm.R", "ik_hand.R"), ("shin.L", "ik_foot.L"), ("shin.R", "ik_foot.R")].into_iter().enumerate()
    {
        scene.rig.constraints.push(IrConstraint {
            id: id as u32,
            name: format!("ik_{owner}"),
            owner: BoneKey { skeleton: 0, bone: bone(owner) },
            enabled: true,
            influence: 1.0,
            kind: ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: 0, bone: bone(target) }, pole: None },
            properties: Default::default(),
        });
    }
    scene
}

fn world_m(scene: &IrScene, locals: &[Trs], name: &str) -> bw_math::Mat4 {
    let sk = &scene.skeletons[0];
    let node = skeleton_node_world(scene, 0, &node_world_matrices(scene));
    let i = sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
    bw_math::mat4_mul(&node, &Pose { locals: locals.to_vec() }.world(sk)[i])
}

fn head_of(m: &bw_math::Mat4) -> [f64; 3] {
    [m[12], m[13], m[14]]
}

/// The user-reported case: the BVH walk onto a mirrored A-pose rig. Every
/// transferred segment points where the source's does, seen through the
/// mirror (and the turn), except that the collarbones keep their own rest
/// direction and turn as the source's do; the head stays upright, nothing flies off, and the
/// IK constraints leave the transferred pose alone.
#[test]
fn bvh_walk_onto_a_mirrored_a_pose_rig_keeps_world_directions() {
    let bvh = fixtures().join("walk_cycle.bvh");
    let source = import(&bvh);
    let ends: Vec<(String, [f64; 3])> = source.extensions.data["bvh:joints"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|j| Some((j["name"].as_str()?.to_string(), [0, 1, 2].map(|k| j["end_site"][k].as_f64().unwrap_or(0.0)))))
        .collect();
    let end_of = |n: &str| ends.iter().find(|e| e.0 == n).map(|e| e.1).unwrap();
    for turn in [0.0, 180.0] {
        let t = Tmp::new(&format!("mirror{turn}"));
        let char_path = t.p("char.bonewrite");
        let target = mirrored_target(turn);
        bw_project::save(&target, Path::new(&char_path)).unwrap();
        let out = t.p("out.bonewrite");
        let o = bw(&["--import", &char_path, "--retarget", &bvh.to_string_lossy(), "--export", &out, "--report", "json"]);
        assert_eq!(o.status.code(), Some(0), "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let entries = v["retarget"]["report"]["entries"].as_array().unwrap();
        let msg = |code: &str| entries.iter().find(|e| e["code"] == code).map(|e| e["message"].as_str().unwrap().to_string());
        let frame = msg("RETARGET_FRAME_MATCHED").expect("frame entry");
        assert!(frame.contains("mirrored") && frame.contains("source travel, target toes"), "{frame}");
        let follow = msg("RETARGET_IK_TARGETS_FOLLOW").expect("IK follow entry");
        assert!(follow.contains("ik_hand.L") && follow.contains("ik_foot.R"), "{follow}");
        let unmapped = msg("RETARGET_TARGET_UNMAPPED").unwrap();
        assert!(!unmapped.contains("ik_") && unmapped.contains("hand.L") && unmapped.contains("neck_02"), "{unmapped}");
        assert!(msg("RETARGET_CONSTRAINTS_ACTIVE").is_none());

        let (back, _) = bw_project::load(Path::new(&out)).unwrap();
        let clip = &back.animations[0];
        // Source world direction -> target world: mirror X, then the turn.
        let q = rot_y(turn);
        let map = |d: [f64; 3]| bw_math::quat_rotate(q, [-d[0], d[1], d[2]]);
        let unit = |d: [f64; 3]| bw_math::normalize(d).unwrap();
        let src0 = sample_clip(&source, &source.animations[0], 0.0).pose.skeletons[0].locals.clone();
        let end = source.animations[0].end_time();
        for k in 0..=6 {
            let time = end * k as f32 / 6.0;
            let ls = sample_clip(&source, &source.animations[0], time).pose.skeletons[0].locals.clone();
            let mut lt = sample_clip(&back, clip, time).pose;
            let pt = |n: &str, l: &[Trs]| head_of(&world_m(&back, l, n));
            let ps = |n: &str| head_of(&world_m(&source, &ls, n));
            let seg_s = |a: &str, b: &str| unit(bw_math::sub(ps(b), ps(a)));
            let end_s = |a: &str| {
                let m = world_m(&source, &ls, a);
                unit(bw_math::sub(bw_math::mat4_transform_point(&m, end_of(a)), head_of(&m)))
            };
            let locals = lt.skeletons[0].locals.clone();
            let seg_t = |a: &str, b: &str| unit(bw_math::sub(pt(b, &locals), pt(a, &locals)));
            // A collarbone keeps its own rest direction and takes the
            // source's shoulder rotation from its rest (ADR-0088): its rest
            // direction, seen in the source's world, turned by the source
            // collarbone's change since rest.
            let kept = |s: &str, a: &str, b: &str| {
                let rest_t: Vec<Trs> = back.skeletons[0].bones.iter().map(|x| x.rest_local).collect();
                let rest_s: Vec<Trs> = source.skeletons[0].bones.iter().map(|x| x.rest_local).collect();
                let d = unit(bw_math::sub(pt(b, &rest_t), pt(a, &rest_t)));
                let r = bw_math::quat_rotate(bw_math::quat_conj(q), d);
                let u = [-r[0], r[1], r[2]];
                let (now, rest) = (world_m(&source, &ls, s), world_m(&source, &rest_s, s));
                let lin = |m: &bw_math::Mat4, v: [f64; 3]| [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]];
                unit(lin(&now, lin(&bw_math::mat4_inverse(&rest).unwrap(), u)))
            };
            let axis_t = |a: &str| {
                let m = world_m(&back, &locals, a);
                unit(bw_math::sub(bw_math::mat4_transform_point(&m, [0.0, 1.0, 0.0]), head_of(&m)))
            };
            let checks = [
                ("neck", seg_t("neck_01", "head_01"), seg_s("Neck", "Head")),
                ("head", axis_t("head_01"), end_s("Head")),
                ("clavicle.L", seg_t("clavicle.L", "upperarm.L"), kept("LeftShoulder", "clavicle.L", "upperarm.L")),
                ("clavicle.R", seg_t("clavicle.R", "upperarm.R"), kept("RightShoulder", "clavicle.R", "upperarm.R")),
                ("upperarm.L", seg_t("upperarm.L", "forearm.L"), seg_s("LeftArm", "LeftForeArm")),
                ("upperarm.R", seg_t("upperarm.R", "forearm.R"), seg_s("RightArm", "RightForeArm")),
                ("forearm.L", seg_t("forearm.L", "hand.L"), end_s("LeftForeArm")),
                ("forearm.R", seg_t("forearm.R", "hand.R"), end_s("RightForeArm")),
                ("thigh.L", seg_t("thigh.L", "shin.L"), seg_s("LeftUpLeg", "LeftLeg")),
                ("shin.R", seg_t("shin.R", "foot.R"), seg_s("RightLeg", "RightFoot")),
            ];
            for (what, got, src) in checks {
                let want = map(src);
                assert!(bw_math::dot(got, want) > 1.0_f64.to_radians().cos(), "turn {turn}, {what} at {time}: target {got:?}, source mapped {want:?}");
            }
            // Upright head, hanging arms.
            assert!(checks[1].1[1] > 0.9, "head at {time}: {:?}", checks[1].1);
            assert!(checks[4].1[1] < -0.8 && checks[6].1[1] < -0.7, "arms at {time}");

            // Plausible: the root travels like the source's (scaled, along
            // the target's toes); no bone stretches away from the root (only
            // rotations transfer, so a bone is at most its chain's rest
            // length from it) or sinks more than 6 cm under the ground
            // (y = -1; no contact solve, and this foot is longer than the
            // source's).
            let root = pt("spine_01", &locals);
            let travel = bw_math::length(bw_math::sub(ps("Hips"), head_of(&world_m(&source, &src0, "Hips"))));
            // (+ 5 cm: the root keeps the pivot offset of the hips' tilt.)
            assert!(bw_math::length([root[0], 0.0, root[2]]) <= travel * 1.2 + 0.05, "root at {time}: {root:?}");
            if k > 0 {
                assert!(bw_math::dot(root, map([0.0, 0.0, 1.0])) > 0.9 * bw_math::length([root[0], 0.0, root[2]]), "walks towards its toes: {root:?}");
            }
            for (i, (name, ..)) in MIRRORED.iter().enumerate() {
                let p = pt(name, &locals);
                let mut chain = (0.0, i);
                while MIRRORED[chain.1].1 >= 0 {
                    let up = MIRRORED[chain.1].1 as usize;
                    chain = (chain.0 + bw_math::length(bw_math::sub(MIRRORED[chain.1].2, MIRRORED[up].2)), up);
                }
                if chain.1 == 0 {
                    assert!(bw_math::length(bw_math::sub(p, root)) <= chain.0 + 1e-6, "{name} at {time} stretched: {p:?}");
                }
                assert!(p[1] > -1.06, "{name} at {time}: {p:?}");
            }

            // IK targets ride on the chain ends: solving leaves the pose (to
            // f32 keys at a key; between keys the target moves on the chord
            // while the chain's slerped end moves on the arc, ~ r dθ²/8:
            // about 1 mm for a 0.9 m leg turning 5 degrees per key).
            bw_rig_engine::apply_constraints(&back, &mut lt);
            let at_key = clip.channels[0].times.contains(&time);
            for n in ["hand.L", "hand.R", "foot.L", "foot.R"] {
                let (a, b) = (pt(n, &locals), pt(n, &lt.skeletons[0].locals));
                let tol = if at_key { 1e-5 } else { 2e-3 };
                assert!(bw_math::length(bw_math::sub(a, b)) < tol, "turn {turn}: IK moved {n} at {time}: {a:?} -> {b:?}");
            }
        }
    }
}

/// FNV-1a over every bit of a clip's channels.
fn clip_hash(clip: &bw_ir::IrAnimationClip) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(clip.name.as_bytes());
    for c in &clip.channels {
        eat(format!("{:?}{:?}{:?}", c.target, c.path, c.interpolation).as_bytes());
        c.times.iter().for_each(|t| eat(&t.to_bits().to_le_bytes()));
        c.values.iter().for_each(|v| eat(&v.to_bits().to_le_bytes()));
    }
    h
}

/// Foot locking off (the default) leaves the BVH fixture's retarget
/// bit-identical to the output before foot locking existed (ADR-0071).
#[test]
fn bvh_retarget_without_foot_lock_matches_the_recorded_output() {
    let source = import(&fixtures().join("walk_cycle.bvh"));
    let clip = bw_core::retarget::pick_clip(&source, None).unwrap();
    let opts = bw_rig_engine::RetargetOptions::default();
    let got: Vec<u64> = [humanoid_target(), mirrored_target(0.0)]
        .iter()
        .map(|t| match bw_core::retarget::plan_retarget(&source, clip, t, &opts).unwrap().cmd {
            bw_core::Cmd::SetClip { clip: Some(c), .. } => clip_hash(&c),
            other => panic!("{other:?}"),
        })
        .collect();
    // Recorded on x86_64 Windows (other C runtimes may differ in a last bit).
    // The mirrored rig's was re-recorded in 1.12.10: its collarbones keep
    // their rest direction (ADR-0088).
    if cfg!(all(windows, target_arch = "x86_64")) {
        assert_eq!(got, [0x2fa4_5e28_ef39_52d0, 0x418b_4a38_1710_af19], "{got:x?}");
    }
}

/// Largest travel of `bone`'s head from where each contact starts, in the
/// first clip of `scene` (measured on the exported file, not the report).
fn sliding(scene: &IrScene, bone: &str, contacts: &[(f32, f32)]) -> f64 {
    let clip = &scene.animations[0];
    let times: Vec<f32> = clip.channels[0].times.clone();
    let at = |t: f32| head_of(&world_m(scene, &sample_clip(scene, clip, t).pose.skeletons[0].locals, bone));
    let mut worst: f64 = 0.0;
    for &(a, b) in contacts {
        let p0 = at(a);
        for &t in times.iter().filter(|t| **t >= a && **t <= b) {
            worst = worst.max(bw_math::length(bw_math::sub(at(t), p0)));
        }
    }
    worst
}

/// Foot locking on the BVH fixture, through `--retarget-options`: the
/// stance feet slide before and stay put after (ADR-0071).
#[test]
fn bvh_walk_with_foot_lock_pins_the_stance_feet() {
    let bvh = fixtures().join("walk_cycle.bvh").to_string_lossy().into_owned();
    for (tag, target) in [("human", humanoid_target()), ("mirror", mirrored_target(0.0))] {
        let t = Tmp::new(&format!("lock_{tag}"));
        let char_path = t.p("char.bonewrite");
        bw_project::save(&target, Path::new(&char_path)).unwrap();
        let (off, on) = (t.p("off.bonewrite"), t.p("on.bonewrite"));
        let o = bw(&["--import", &char_path, "--retarget", &bvh, "--export", &off, "--report", "json"]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        let o = bw(&["--import", &char_path, "--retarget", &bvh, "--retarget-options", r#"{"foot_lock": true}"#, "--export", &on, "--report", "json"]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let fl = &v["retarget"]["result"]["foot_lock"];
        let codes = v["retarget"]["report"].to_string();
        assert!(codes.contains("RETARGET_FOOT_LOCKED"), "{codes}");
        let (off, _) = bw_project::load(Path::new(&off)).unwrap();
        let (on, _) = bw_project::load(Path::new(&on)).unwrap();
        let mut total = 0;
        for e in fl["effectors"].as_array().unwrap() {
            assert!(e["skipped"].is_null(), "{e}");
            let foot = e["chain"][2].as_str().unwrap();
            let contacts: Vec<(f32, f32)> =
                e["contacts"].as_array().unwrap().iter().map(|c| (c[0].as_f64().unwrap() as f32, c[1].as_f64().unwrap() as f32)).collect();
            total += contacts.len();
            let (before, after) = (sliding(&off, foot, &contacts), sliding(&on, foot, &contacts));
            eprintln!("{tag} {foot}: {} contact(s) {contacts:?}, sliding {before:.5} -> {after:.6} m, clamped {}", contacts.len(), e["clamped_frames"]);
            assert!((before - e["slide_before"].as_f64().unwrap()).abs() < 1e-4, "{e}");
            if e["clamped_frames"] == 0 {
                assert!(after <= 1e-4, "{tag} {foot}: {after}");
            } else {
                assert!(codes.contains("RETARGET_FOOT_LOCK_CLAMPED"), "{codes}");
            }
            // The fixture's stance leg is almost straight, so part of the
            // stance is out of reach (clamped: the leg points at the lock,
            // the pelvis is not lowered); the slide still shrinks.
            if !contacts.is_empty() {
                assert!(after < 0.25 * before, "{tag} {foot}: {before} -> {after}");
            }
        }
        // The fixture is one 24-key cycle: the right stance is inside it, the
        // left one straddles the loop seam (two keys at the end, shorter
        // than min_contact, so it is not locked).
        assert!(total >= 1, "{fl}");
    }
}

#[test]
fn resample_options_and_failures() {
    let t = Tmp::new("opts");
    let bvh = fixtures().join("walk_cycle.bvh").to_string_lossy().into_owned();
    let char_path = t.p("char.bonewrite");
    bw_project::save(&humanoid_target(), Path::new(&char_path)).unwrap();
    let out = t.p("out.bonewrite");
    let opts = r#"{"fps": 12, "in_place": true, "name": "walk_in_place", "map": {"head": null}}"#;
    let o = bw(&["--import", &char_path, "--retarget", &bvh, "--retarget-options", opts, "--resample", "6", "--export", &out, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["retarget"]["result"]["clip"], "walk_in_place");
    assert!(v["retarget"]["result"]["unmapped_targets"].as_array().unwrap().iter().any(|n| n == "head"));
    assert_eq!(v["resample"]["clips"][0]["ok"], true);
    let (scene, _) = bw_project::load(Path::new(&out)).unwrap();
    let clip = &scene.animations[0];
    assert_eq!(clip.name, "walk_in_place");
    let hips = clip.channels.iter().find(|c| c.path == bw_ir::AnimPath::Translation).unwrap();
    // 24 frames at 1/24 s: 0.958 s, at 6 fps 6 grid keys plus the end.
    assert_eq!(hips.times.len(), 7);
    assert!(hips.values.chunks(3).all(|v| v[0] == hips.values[0] && v[2] == hips.values[2]), "in place");

    // Bad options are usage errors; a failing retarget is exit 10.
    let o = bw(&["--import", &char_path, "--retarget", &bvh, "--retarget-options", r#"{"fsp": 1}"#]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    let o = bw(&["--import", &char_path, "--retarget-options", "{}"]);
    assert_eq!(o.status.code(), Some(2));
    let o = bw(&["--import", &char_path, "--retarget", &bvh, "--retarget-options", r#"{"clip": "nope"}"#, "--report", "json"]);
    assert_eq!(o.status.code(), Some(10), "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["retarget"]["report"]["entries"][0]["code"], "RETARGET_CLIP_MISSING");
    let o = bw(&["--import", &char_path, "--resample", "30"]);
    assert_eq!(o.status.code(), Some(10), "no clip to resample");
}
