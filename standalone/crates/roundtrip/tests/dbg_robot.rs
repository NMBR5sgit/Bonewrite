//! Debug: RobotExpressive blend vs glb reference — dump skeleton TRS/IBMs
//! and the Arm.L mesh's first-vertex rest palette placement.

use bw_plugin_host::{OpOptions, Registry, Trust};
use bw_builtins;
use bw_math;

const BLEND: &str = r"H:\Hermes-Workspace\Hermes-Workspace\bw_work\blend\ext\RobotExpressive.blend";
const GLB: &str = r"H:\Hermes-Workspace\Hermes-Workspace\bw_work\blend\ext_ref\RobotExpressive.glb";

fn reg() -> Registry {
    let (reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[&Path]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

use std::path::Path;

fn dump(tag: &str, path: &str) {
    let r = reg();
    let scene = r.import(Path::new(path), OpOptions::default()).unwrap().scene;
    println!("== {tag}: {} skeletons, {} meshes", scene.skeletons.len(), scene.meshes.len());
    for (si, sk) in scene.skeletons.iter().enumerate() {
        println!(" skeleton {si} '{}' {} bones", sk.name, sk.bones.len());
        for (b, bone) in sk.bones.iter().enumerate() {
            if !["Bone", "Body", "Hips", "UpperArm.L", "Arm.L", "LowerArm.L"].contains(&bone.name.as_str()) {
                continue;
            }
            println!(
                "  bone {b} '{}' parent={:?} rest t={:?} r={:?} | bind t={:?} r={:?}",
                bone.name,
                bone.parent_index,
                round3(&bone.rest_local.t),
                round4(&bone.rest_local.r),
                round3(&bone.bind_local.t),
                round4(&bone.bind_local.r),
            );
        }
    }
    for (mi, m) in scene.meshes.iter().enumerate() {
        let Some(sk) = &m.skin else { continue };
        println!(" mesh {mi} '{}' skin skel={} ibms={}", m.name, sk.skeleton, sk.inverse_bind_matrices.len());
        for (b, ibm) in sk.inverse_bind_matrices.iter().enumerate() {
            let bone = scene.skeletons[sk.skeleton as usize].bones.get(b);
            let name = bone.map(|x| x.name.as_str()).unwrap_or("?");
            if ["Bone", "UpperArm.L", "Arm.L"].contains(&name) {
                println!("  ibm[{b}] {name}: {:?}", round3m(ibm));
            }
        }
    }
    // The Arm.L mesh node: transform, influences, and the skeleton root.
    if let Some(n) = scene.nodes.iter().find(|n| n.name == "Arm.L") {
        println!(" node Arm.L: mesh={:?} local t={:?} r={:?} s={:?} parent={:?}", n.mesh, round3(&n.local.t), round4(&n.local.r), round3(&n.local.s), n.parent);
    }
    for (mi, m) in scene.meshes.iter().enumerate() {
        let node = scene.nodes.iter().find(|n| n.mesh == Some(m.id));
        let Some(node) = node else { continue };
        if node.name != "Arm.L" {
            continue;
        }
        let Some(sk) = &m.skin else { println!(" mesh {mi} Arm.L: no skin"); continue };
        println!(" mesh {mi} 'Arm.L': vertex_count={} infl[0]={:?} infl[1]={:?}", m.positions.len(), sk.influences_per_vertex.first(), sk.influences_per_vertex.get(1));
        let skel = &scene.skeletons[scene.skeletons.iter().position(|s| s.id == sk.skeleton).unwrap()];
        for (b, bone) in skel.bones.iter().enumerate().take(6) {
            println!("  bone {b} '{}' parent={:?} bind t={:?} r={:?} | ibm {:?}", bone.name, bone.parent_index, round3(&bone.bind_local.t), round4(&bone.bind_local.r), round3m(&sk.inverse_bind_matrices[b]));
        }
    }
}

fn round3(t: &[f64; 3]) -> [f64; 3] {
    t.map(|v| (v * 1e6).round() / 1e6)
}
fn round4(t: &[f64; 4]) -> [f64; 4] {
    t.map(|v| (v * 1e6).round() / 1e6)
}
fn round3m(m: &[f64; 16]) -> [f64; 16] {
    m.map(|v| (v * 1e6).round() / 1e6)
}

/// Rest evaluation like the blend test: bind pose, skinned positions,
/// skeleton node world. Prints the first four Arm.L vertices.
fn eval_arm(tag: &str, path: &str) {
    use bw_rig_engine::{Deformed, Pose, deform_mesh, node_world_matrices, skeleton_node_world};
    let r = reg();
    let scene = r.import(std::path::Path::new(path), bw_plugin_host::OpOptions::default()).unwrap().scene;
    let nw = node_world_matrices(&scene);
    let pose = bw_rig_engine::ScenePose { skeletons: scene.skeletons.iter().map(Pose::bind).collect() };
    for (ni, n) in scene.nodes.iter().enumerate() {
        if n.name != "Arm.L" {
            continue;
        }
        println!(
            "{tag}: node {ni} 'Arm.L' mesh={:?} skeleton={:?} parent={:?}",
            n.mesh, n.skeleton, n.parent
        );
        let Some(mid) = n.mesh else { continue };
        let mi = scene.meshes.iter().position(|m| m.id == mid).unwrap();
        println!(
            "{tag}:   mesh {mi} '{}' skin={} verts={} pos[0]={:?} posmin={:?} posmax={:?} nodelocal t={:?} r={:?} nodeworld t={:?}",
            scene.meshes[mi].name,
            scene.meshes[mi].skin.as_ref().map_or("none".to_string(), |s| format!("skel={} ibms={} infl0={:?}", s.skeleton, s.inverse_bind_matrices.len(), s.influences_per_vertex.first())),
            scene.meshes[mi].positions.len(),
            scene.meshes[mi].positions.first().map(|p| p.map(|x| x as f64)),
            scene.meshes[mi].positions.iter().map(|p| p[0] as f64).fold(f64::INFINITY, f64::min),
            scene.meshes[mi].positions.iter().map(|p| p[2] as f64).fold(f64::INFINITY, f64::min),
            round3(&n.local.t),
            round4(&n.local.r),
            round3(&[nw[ni][12], nw[ni][13], nw[ni][14]]),
        );
    }
    for (ni, n) in scene.nodes.iter().enumerate() {
        if n.name != "Arm.L" {
            continue;
        }
        let mid = n.mesh.unwrap();
        let mi = scene.meshes.iter().position(|m| m.id == mid).unwrap();
        let mut d = Deformed::default();
        let skinned = deform_mesh(&scene, mi, &pose, None, None, &mut d).is_some();
        let snw = scene
            .meshes[mi]
            .skin
            .as_ref()
            .map(|sk| {
                let si = scene.skeletons.iter().position(|s| s.id == sk.skeleton).unwrap();
                skeleton_node_world(&scene, si, &nw)
            })
            .unwrap_or(bw_math::IDENTITY);
        println!("{tag}: Arm.L node {ni} skinned={skinned} snw={:?}", round3m(&snw));
        for p in d.positions.iter().take(4) {
            let w = bw_math::mat4_transform_point(&snw, p.map(f64::from));
            println!("  rest raw {:?} -> world {:?}", p.map(|x| x as f64), [w[0], w[1], w[2]]);
        }
        // The bone the vertices are weighted to.
        if let Some(sk) = scene.meshes[mi].skin.as_ref() {
            let si = scene.skeletons.iter().position(|s| s.id == sk.skeleton).unwrap();
            let b = sk.influences_per_vertex[0][0].bone_index as usize;
            let bone = &scene.skeletons[si].bones[b];
            let ibm_t: [f64; 3] = sk.inverse_bind_matrices[b][12..15].try_into().unwrap();
            println!("  weighted bone {b} '{}' bind t={:?} r={:?} ibm t={:?}", bone.name, round3(&bone.bind_local.t), round4(&bone.bind_local.r), round3(&ibm_t));
        } else {
            println!("  no skin; node local t={:?} r={:?}", round3(&n.local.t), round4(&n.local.r));
        }
    }
}

/// Exact replica of the blend test's reference import + eval: Registry::default
/// with only fmt_gltf, options_json Some("{}", unskinned meshes use d.morphed.
fn eval_test_ref() {
    use bw_rig_engine::{Deformed, Pose, deform_mesh, node_world_matrices};
    let mut r = bw_plugin_host::Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let scene = r
        .import(
            std::path::Path::new(GLB),
            bw_plugin_host::OpOptions { options_json: Some("{}".to_string()), ..bw_plugin_host::OpOptions::default() },
        )
        .unwrap()
        .scene;
    let nw = node_world_matrices(&scene);
    let pose = bw_rig_engine::ScenePose { skeletons: scene.skeletons.iter().map(Pose::bind).collect() };
    println!("test-ref: {} skeletons {} meshes", scene.skeletons.len(), scene.meshes.len());
    for (ni, n) in scene.nodes.iter().enumerate() {
        if n.name != "Arm.L" {
            continue;
        }
        let mid = n.mesh.unwrap();
        let mi = scene.meshes.iter().position(|m| m.id == mid).unwrap();
        let mut d = Deformed::default();
        deform_mesh(&scene, mi, &pose, None, None, &mut d);
        let skinned = scene.meshes[mi].skin.is_some();
        let pts = if skinned { &d.positions } else { &d.morphed };
        println!("test-ref: node {ni} 'Arm.L' mesh={mi} '{}' skinned={skinned} verts={}", scene.meshes[mi].name, pts.len());
        println!("  nodelocal t={:?} r={:?} world t={:?}", round3(&n.local.t), round4(&n.local.r), round3(&[nw[ni][12], nw[ni][13], nw[ni][14]]));
        println!("  raw[0]={:?}", scene.meshes[mi].positions.first().map(|p| p.map(|x| x as f64)));
        for p in pts.iter().take(4) {
            let w = bw_math::mat4_transform_point(&nw[ni], p.map(f64::from));
            println!("  world [{}, {}, {}]", w[0], w[1], w[2]);
        }
    }
}

#[test]
fn dbg_robot() {
    if !std::path::Path::new(BLEND).is_file() || !std::path::Path::new(GLB).is_file() {
        println!("skipped: files absent");
        return;
    }
    dump("A blend-import", BLEND);
    dump("B glb-import", GLB);
    eval_arm("A", BLEND);
    eval_arm("B", GLB);
    eval_test_ref();
}