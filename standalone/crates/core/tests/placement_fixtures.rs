//! Place on grid on the real fixture files (ADR-0067): every importable
//! fixture is first moved off the grid, then placed. Evaluated world
//! points (deformed vertices of visible meshes and bone heads/tails) must
//! equal the originals plus the offset at rest and at several times of
//! every clip, the drawn rest pose must stand on y = 0, centred, and a
//! placed glTF must still be placed after export and re-import.

use bw_core::placement::{DrawnPoints, PlaceOptions, drawn_bounds, drawn_points, offset_scene, place_on_grid};
use bw_ir::IrScene;
use bw_math::Vec3;
use bw_plugin_host::{OpOptions, Registry, Trust};
use bw_rig_engine::{apply_constraints, sample_clip};
use std::path::{Path, PathBuf};

const EPS: f64 = 1e-5;
/// Moderate on purpose: clip keys are f32 (about 1e-6 resolution here).
const AWAY: Vec3 = [3.0, -15.0, -2.0];

fn registry() -> Registry {
    let none: [PathBuf; 0] = [];
    let (r, failed) = bw_builtins::registry(Trust::default(), &none);
    assert!(failed.is_empty(), "{failed:?}");
    r
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn apply(s: &IrScene, cmd: &bw_core::Cmd) -> IrScene {
    let mut t = s.clone();
    let inv = cmd.clone().apply(&mut t).unwrap_or_else(|e| panic!("{e}"));
    let after = t.clone();
    inv.apply(&mut t).expect("undo");
    assert_eq!(&t, s, "undo restores exactly");
    after
}

fn assert_shifted(before: &DrawnPoints, after: &DrawnPoints, d: Vec3, what: &str) {
    assert_eq!((before.meshes.len(), before.bones.len()), (after.meshes.len(), after.bones.len()), "{what}");
    for (a, b) in before.meshes.iter().zip(&after.meshes).chain(before.bones.iter().zip(&after.bones)) {
        for k in 0..3 {
            assert!((a[k] + d[k] - b[k]).abs() <= EPS, "{what}: {a:?} + {d:?} != {b:?}");
        }
    }
}

fn posed(s: &IrScene, clip: usize, t: f32) -> DrawnPoints {
    let mut c = sample_clip(s, &s.animations[clip], t);
    apply_constraints(s, &mut c.pose);
    drawn_points(s, Some(&c))
}

/// Rest and every clip at its start, a quarter, the middle and the end.
fn check_moved(before: &IrScene, after: &IrScene, d: Vec3, name: &str) {
    assert_shifted(&drawn_points(before, None), &drawn_points(after, None), d, &format!("{name} rest"));
    for (i, clip) in before.animations.iter().enumerate() {
        let start = clip.channels.iter().filter_map(|c| c.times.first()).copied().fold(f32::INFINITY, f32::min);
        let start = if start.is_finite() { start } else { 0.0 };
        for f in [0.0, 0.25, 0.5, 1.0] {
            let t = start + f * clip.duration();
            assert_shifted(&posed(before, i, t), &posed(after, i, t), d, &format!("{name} clip '{}' at {t}", clip.name));
        }
    }
}

fn on_grid(s: &IrScene, eps: f64, name: &str) {
    let (lo, hi) = drawn_bounds(s).placement().unwrap_or_else(|| panic!("{name}: nothing drawn"));
    assert!(lo[1].abs() <= eps, "{name}: min y {}", lo[1]);
    assert!(((lo[0] + hi[0]) * 0.5).abs() <= eps && ((lo[2] + hi[2]) * 0.5).abs() <= eps, "{name}: centre {lo:?} {hi:?}");
}

fn importable(reg: &Registry) -> Vec<(PathBuf, IrScene)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(fixtures()).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    paths.sort();
    paths.into_iter().filter_map(|p| reg.import(&p, OpOptions::default()).ok().map(|o| (p, o.scene))).collect()
}

#[test]
fn every_fixture_moves_rigidly_and_lands_on_the_grid() {
    let reg = registry();
    let all = importable(&reg);
    let names: Vec<String> = all.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    for want in [
        "chain_3bone.glb",
        "cylinder_2bone.glb",
        "quadruped_skeleton.glb",
        "multiroot_skeleton.glb",
        "rigid_parts_piston.glb",
        "robot_arm_hinges.glb",
        "nonuniform_scale.glb",
        "morph_cube.glb",
        "walk_cycle.bvh",
    ] {
        assert!(names.iter().any(|n| n == want), "{want} imports: {names:?}");
    }
    let mut animated = 0;
    for (path, s0) in &all {
        let name = path.file_name().unwrap().to_string_lossy();
        if drawn_bounds(s0).placement().is_none() {
            continue;
        }
        // Off the grid first, then back onto it.
        let away = offset_scene(s0, AWAY).unwrap_or_else(|e| panic!("{name}: {e}"));
        let s1 = apply(s0, &away.cmd);
        check_moved(s0, &s1, AWAY, &format!("{name} (away)"));
        let placed = place_on_grid(&s1, PlaceOptions::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let s2 = apply(&s1, &placed.output.cmd);
        check_moved(&s1, &s2, placed.offset, &name);
        on_grid(&s2, EPS, &name);
        animated += usize::from(!s0.animations.is_empty());
        // Ground only keeps x and z.
        let g = place_on_grid(&s1, PlaceOptions::GROUND).unwrap();
        assert_eq!((g.offset[0], g.offset[2]), (0.0, 0.0), "{name}");
        assert_eq!(g.offset[1], placed.offset[1], "{name}");
    }
    assert!(animated >= 2, "animated fixtures are covered ({animated})");
}

#[test]
fn a_placed_gltf_is_still_placed_after_export_and_reimport() {
    let reg = registry();
    let dir = std::env::temp_dir().join(format!("bw_core_place_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["cylinder_2bone.glb", "quadruped_skeleton.glb", "multiroot_skeleton.glb", "rigid_parts_piston.glb", "nonuniform_scale.glb", "morph_cube.glb"] {
        let s0 = reg.import(&fixtures().join(name), OpOptions::default()).unwrap().scene;
        let s1 = apply(&s0, &offset_scene(&s0, [0.0, -150.0, 40.0]).unwrap().cmd);
        let placed = place_on_grid(&s1, PlaceOptions::default()).unwrap();
        let s2 = apply(&s1, &placed.output.cmd);
        let out = dir.join(name);
        reg.export(&s2, &out, OpOptions::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let back = reg.import(&out, OpOptions::default()).unwrap().scene;
        // f32 in the file.
        on_grid(&back, 1e-4, &format!("{name} re-imported"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
