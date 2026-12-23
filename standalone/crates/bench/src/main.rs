//! Bonewrite performance bench (M8, ADR-0035): every stage of the pipeline
//! timed on one deterministic ~1M-triangle rigged mesh.
//!
//! Run with `cargo run --release -p bw_bench [-- --tris N] [-- --json out.json]
//! [-- --quick]`. Always measure release builds. The mesh is
//! `bw_autorig::testmesh::humanoid` at the smallest detail whose triangle
//! count reaches the target (default 1,000,000; detail 50 ≈ 1.0 M triangles,
//! ≈ 200k vertices), skinned to a simple humanoid bone set.
//!
//! Every stage is deterministic; repeated runs give the same numbers up to
//! machine noise. Stages that are cheap per call (deform, pick) run several
//! times and report the mean; the rest run once.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bw_app_ui::scene_view::SceneView;
use bw_autorig::testmesh::{TriMesh, humanoid, scene_of};
use bw_core::{Cmd, History};
use bw_ir::{Influence, IrBone, IrSkinBinding, IrSkeleton};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, quat_from_axis_angle, quat_mul};
use bw_plugin_host::OpOptions;
use bw_rig_engine::{Deformed, ScenePose, SkinCache, SkinMethod, deform_mesh_with};
use bw_render::OrbitCamera;
use bw_skinning::auto::{AutoInput, AutoSettings, auto_weights};
use bw_skinning::topology::Topology;
use glam::Vec2;

/// One timed stage.
struct Row {
    stage: String,
    ms: f64,
    calls: usize,
    detail: String,
}

impl Row {
    fn new(stage: impl Into<String>, d: Duration, calls: usize, detail: impl Into<String>) -> Self {
        Self { stage: stage.into(), ms: d.as_secs_f64() * 1000.0 / calls.max(1) as f64, calls: calls.max(1), detail: detail.into() }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned());
    let tris: usize = arg("--tris").and_then(|v| v.parse().ok()).unwrap_or(1_000_000);
    let quick = args.iter().any(|a| a == "--quick");
    // Bones-dependent stages only: weights, deform, viewport evaluate.
    let skin_only = args.iter().any(|a| a == "--skin-only");
    let bones: usize = arg("--bones").and_then(|v| v.parse().ok()).unwrap_or(9).max(9);
    let json = arg("--json");
    let out_dir = std::env::temp_dir().join("bw_bench");
    std::fs::create_dir_all(&out_dir).expect("create bench temp dir");

    let rows = run(&Options { tris, quick, skin_only, bones }, &out_dir);

    println!("{:<28} {:>12} {:>7}  detail", "stage", "ms", "calls");
    for r in &rows {
        println!("{:<28} {:>12.2} {:>7}  {}", r.stage, r.ms, r.calls, r.detail);
    }
    if let Some(path) = json {
        let stages: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| serde_json::json!({ "stage": r.stage, "ms": r.ms, "calls": r.calls, "detail": r.detail }))
            .collect();
        let doc = serde_json::json!({ "tris": tris, "quick": quick, "stages": stages });
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).expect("write json");
        println!("json: {path}");
    }
}

/// Command-line options of one bench run.
struct Options {
    tris: usize,
    quick: bool,
    skin_only: bool,
    bones: usize,
}

fn run(opts: &Options, out_dir: &std::path::Path) -> Vec<Row> {
    let Options { tris, quick, skin_only, bones } = *opts;
    let mut rows = Vec::new();

    // ---- generate -------------------------------------------------------
    // Find the detail outside the timed region: the search builds meshes.
    let detail = (1..).find(|&d| humanoid(d).triangle_count() >= tris).unwrap_or(50);
    let t = Instant::now();
    let mesh = humanoid(detail);
    rows.push(Row::new("generate.mesh", t.elapsed(), 1, format!("detail {detail}, {} verts, {} tris", mesh.vertex_count(), mesh.triangle_count())));

    // ---- scene build ----------------------------------------------------
    let sk = skeleton(bones);
    let t = Instant::now();
    let mut scene = scene_of(vec![mesh.clone()]);
    scene.skeletons.push(sk.clone());
    rows.push(Row::new("scene.build", t.elapsed(), 1, format!("{} bones", sk.bones.len())));

    // ---- topology -------------------------------------------------------
    let t = Instant::now();
    let topo = Topology::new(&mesh.positions, &mesh.indices, 1e-7);
    rows.push(Row::new("topology.new", t.elapsed(), 1, format!("{} welded verts, {} tris", topo.welded_len(), topo.stats.triangles)));

    // ---- analysis -------------------------------------------------------
    let limits = bw_autorig::Limits::default();
    if !skin_only {
        let t = Instant::now();
        let analysis = bw_autorig::analysis::analyze(&scene, None, &limits).expect("analyze");
        rows.push(Row::new("autorig.analyze", t.elapsed(), 1, format!("{} islands", analysis.islands)));

        // ---- symmetry ---------------------------------------------------
        let t = Instant::now();
        let sym = bw_autorig::symmetry::symmetry_proposal(&scene, None, &limits).expect("symmetry");
        rows.push(Row::new("symmetry.propose", t.elapsed(), 1, format!("confidence {:.3}", sym.confidence)));
    }

    // ---- curve skeleton -------------------------------------------------
    if !quick && !skin_only {
        let t = Instant::now();
        let skel = bw_autorig::skeleton::propose_skeleton(&scene, 1, &Default::default(), &limits).expect("curve skeleton");
        rows.push(Row::new("skeleton.curve", t.elapsed(), 1, format!("{} nodes, {} chains", skel.skeleton.nodes.len(), skel.skeleton.chains.len())));
    }

    // ---- automatic weights ----------------------------------------------
    let mut stage_marks: Vec<(String, Instant)> = Vec::new();
    let t = Instant::now();
    let weights = auto_weights(
        &AutoInput { positions: &mesh.positions, indices: &mesh.indices, skeleton: &sk, existing: None },
        &AutoSettings::default(),
        &mut |frac, stage| {
            if stage_marks.last().map(|(s, _)| s != stage).unwrap_or(true) {
                stage_marks.push((stage.to_string(), Instant::now()));
            }
            let _ = frac;
            true
        },
    )
    .expect("auto weights");
    let total = t.elapsed();
    // FNV-1a over every (bone, weight bits): equal across thread counts.
    let mut fingerprint = 0xcbf2_9ce4_8422_2325u64;
    for inf in weights.weights.iter().flatten() {
        for word in [inf.bone_index, inf.weight.to_bits()] {
            fingerprint = (fingerprint ^ u64::from(word)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    let mut detail = format!("method {:?}, {} max infl, hash {fingerprint:016x}", weights.method, weights.weights.iter().map(|v| v.len()).max().unwrap_or(0));
    for (i, (name, at)) in stage_marks.iter().enumerate() {
        let end = stage_marks.get(i + 1).map(|(_, e)| *e).unwrap_or_else(|| t + total);
        detail.push_str(&format!("; {name} {:.0}ms", end.duration_since(*at).as_secs_f64() * 1000.0));
    }
    rows.push(Row::new("auto_weights", total, 1, detail));

    // ---- skin binding ---------------------------------------------------
    let ibms: Vec<Mat4> = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap_or(IDENTITY)).collect();
    scene.meshes[0].skin = Some(IrSkinBinding { skeleton: sk.id, influences_per_vertex: weights.weights, inverse_bind_matrices: ibms });
    let cache = SkinCache::new(scene.meshes[0].skin.as_ref().unwrap(), mesh.vertex_count(), sk.bones.len());

    // ---- deform (LBS + DQS), cached skin --------------------------------
    let mut posed = ScenePose::rest(&scene);
    let arm = quat_from_axis_angle([0.0, 0.0, 1.0], 0.6);
    for i in [3, 4] {
        posed.skeletons[0].locals[i].r = quat_mul(arm, posed.skeletons[0].locals[i].r);
    }
    let mut out = Deformed::default();
    let frames = 10;
    let t = Instant::now();
    for _ in 0..frames {
        deform_mesh_with(&scene, 0, &posed, None, Some(&cache), SkinMethod::Linear, &mut out);
    }
    rows.push(Row::new("deform.lbs", t.elapsed(), frames, format!("{} verts, {} ms/frame → {:.1} fps", out.positions.len(), t.elapsed().as_secs_f64() * 1000.0 / frames as f64, frames as f64 / t.elapsed().as_secs_f64())));
    let t = Instant::now();
    for _ in 0..frames {
        deform_mesh_with(&scene, 0, &posed, None, Some(&cache), SkinMethod::DualQuaternion, &mut out);
    }
    rows.push(Row::new("deform.dqs", t.elapsed(), frames, format!("{:.1} fps", frames as f64 / t.elapsed().as_secs_f64())));

    // ---- viewport preparation (CPU side of the viewport) ----------------
    let mut view = SceneView::default();
    let t = Instant::now();
    view.rebuild(&scene);
    rows.push(Row::new("viewport.rebuild", t.elapsed(), 1, "skin caches".to_string()));
    let t = Instant::now();
    for _ in 0..frames {
        view.evaluate_pose(&scene, &posed);
    }
    rows.push(Row::new("viewport.evaluate", t.elapsed(), frames, format!("{} draw items", view.items.len())));
    if skin_only {
        return rows;
    }

    // ---- picking / raycast ------------------------------------------------
    let cam = OrbitCamera { target: glam::Vec3::new(0.0, 1.0, 0.0), distance: 3.0, yaw: 0.3, pitch: 0.2, ..Default::default() };
    let picks = 50;
    let t = Instant::now();
    let mut hits = 0;
    for i in 0..picks {
        let cursor = Vec2::new((i as f32 * 37.0) % 800.0, (i as f32 * 53.0) % 600.0);
        hits += usize::from(view.pick_mesh(&scene, &cam, cursor, Vec2::new(1280.0, 720.0)).is_some());
    }
    rows.push(Row::new("pick.mesh", t.elapsed(), picks, format!("{hits}/{picks} hit")));
    let t = Instant::now();
    let ray = bw_autorig::raycast::first_hit(&scene, [0.0, 1.0, 3.0], [0.0, 0.0, -1.0]);
    rows.push(Row::new("raycast.first_hit", t.elapsed(), 1, format!("{ray:?}")));

    // ---- OBJ import ------------------------------------------------------
    let obj_path = out_dir.join("bench.obj");
    let t = Instant::now();
    write_obj(&mesh, &obj_path);
    rows.push(Row::new("obj.write", t.elapsed(), 1, format!("{} bytes", obj_path.metadata().map(|m| m.len()).unwrap_or(0))));
    let (reg, failed) = bw_builtins::registry(bw_plugin_host::Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    let t = Instant::now();
    let imported = reg.import(&obj_path, OpOptions::default()).expect("obj import");
    rows.push(Row::new("obj.import", t.elapsed(), 1, format!("{} via {}", imported.scene.meshes[0].positions.len(), imported.plugin_id)));

    // ---- glTF/GLB export + import ----------------------------------------
    let glb_path = out_dir.join("bench.glb");
    let t = Instant::now();
    reg.export(&scene, &glb_path, OpOptions::default()).expect("glb export");
    rows.push(Row::new("glb.export", t.elapsed(), 1, format!("{} bytes", glb_path.metadata().map(|m| m.len()).unwrap_or(0))));
    let t = Instant::now();
    let gltf = reg.import(&glb_path, OpOptions::default()).expect("glb import");
    rows.push(Row::new("glb.import", t.elapsed(), 1, format!("{} meshes, {} skins", gltf.scene.meshes.len(), gltf.scene.skeletons.len())));

    // ---- project save / load ---------------------------------------------
    let proj_path = out_dir.join("bench.bonewrite");
    let t = Instant::now();
    bw_project::save(&scene, &proj_path).expect("project save");
    rows.push(Row::new("project.save", t.elapsed(), 1, format!("{} bytes", proj_path.metadata().map(|m| m.len()).unwrap_or(0))));
    let t = Instant::now();
    let (loaded, _) = bw_project::load(&proj_path).expect("project load");
    rows.push(Row::new("project.load", t.elapsed(), 1, format!("{} meshes", loaded.meshes.len())));

    // ---- validation --------------------------------------------------------
    let t = Instant::now();
    let issues = bw_ir::validate(&scene);
    rows.push(Row::new("ir.validate", t.elapsed(), 1, format!("{} issues", issues.len())));

    // ---- weight-paint brush latency (spec §13: < 50 ms) --------------------
    // One dab as the Studio does it per drag event: the brush changes the
    // working weights, then the heatmap colours are rebuilt for the whole
    // mesh. Releasing the brush commits the stroke as one undo step.
    let mut doc = bw_app_ui::Document::from_scene(scene.clone(), None);
    let t = Instant::now();
    let mut paint = bw_app_ui::paint_mode::WeightPaint::new(&doc, scene.meshes[0].id).expect("paint mode");
    rows.push(Row::new("paint.enter", t.elapsed(), 1, format!("radius {:.3}", paint.settings.radius)));
    let positions = &scene.meshes[0].positions;
    let dabs = 60usize;
    let step = (positions.len() / dabs).max(1);
    let (mut total, mut worst) = (Duration::ZERO, Duration::ZERO);
    for i in 0..dabs {
        let p = positions[(i * step) % positions.len()];
        let t = Instant::now();
        paint.dab([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])], 0.8);
        std::hint::black_box(paint.colors());
        let d = t.elapsed();
        total += d;
        worst = worst.max(d);
    }
    rows.push(Row::new("paint.dab+recolor", total, dabs, format!("worst {:.2} ms (target < 50 ms)", worst.as_secs_f64() * 1000.0)));
    let t = Instant::now();
    let changed = paint.end_stroke(&mut doc).expect("commit stroke");
    rows.push(Row::new("paint.commit", t.elapsed(), 1, format!("{changed} vertices, one undo step")));

    // ---- undo of a large command -------------------------------------------
    let mut hist = History::new();
    let verts: Vec<(u32, Vec<Influence>)> = scene.meshes[0].skin.as_ref().unwrap().influences_per_vertex.iter().enumerate().map(|(v, i)| (v as u32, i.clone())).collect();
    let t = Instant::now();
    hist.execute(&mut scene, Cmd::SetInfluences { mesh: 1, vertices: verts }).expect("set influences");
    rows.push(Row::new("undo.execute.set_influences", t.elapsed(), 1, format!("{} vertices", scene.meshes[0].skin.as_ref().unwrap().influences_per_vertex.len())));
    let t = Instant::now();
    hist.undo(&mut scene).expect("undo");
    rows.push(Row::new("undo.undo", t.elapsed(), 1, "restore influences".to_string()));

    rows
}

/// A small humanoid rig matching `testmesh::humanoid` (feet at y ≈ 0.05,
/// head top ≈ 1.8). Bones point along their local +Y.
///
/// With `total > 9` the humanoid gets extra four-bone chains (spec §13's
/// 500-bone case): each chain hangs from the hips and runs straight up from a
/// base point spread over the torso by a golden-ratio sequence, so the
/// layout is deterministic and the bones sit inside the body. The last chain
/// is shortened so the skeleton has exactly `total` bones.
fn skeleton(total: usize) -> IrSkeleton {
    let pi = std::f64::consts::PI;
    let qz180 = quat_from_axis_angle([0.0, 0.0, 1.0], pi);
    let qz90 = quat_from_axis_angle([0.0, 0.0, 1.0], pi / 2.0);
    let qz_neg90 = quat_from_axis_angle([0.0, 0.0, 1.0], -pi / 2.0);
    let qx90 = quat_from_axis_angle([1.0, 0.0, 0.0], pi / 2.0);
    let bone = |id: u32, parent: i32, name: &str, t: [f64; 3], r: bw_math::Quat, len: f64| IrBone::new(id, parent, name, Trs { t, r, ..Trs::IDENTITY }, len);
    let mut sk = IrSkeleton {
        id: 1,
        name: "bench".into(),
        bones: vec![
            bone(0, -1, "hips", [0.0, 0.90, 0.0], bw_math::QUAT_IDENTITY, 0.30),
            bone(1, 0, "spine", [0.0, 0.30, 0.0], bw_math::QUAT_IDENTITY, 0.30),
            bone(2, 1, "head", [0.0, 0.30, 0.0], bw_math::QUAT_IDENTITY, 0.30),
            bone(3, 1, "upper_arm.L", [0.2, 0.22, 0.0], qz_neg90, 0.60),
            bone(4, 1, "upper_arm.R", [-0.2, 0.22, 0.0], qz90, 0.60),
            bone(5, 0, "thigh.L", [0.1, 0.02, 0.0], qz180, 0.86),
            bone(6, 0, "thigh.R", [-0.1, 0.02, 0.0], qz180, 0.86),
            bone(7, 5, "foot.L", [0.0, 0.86, 0.0], qx90, 0.30),
            bone(8, 6, "foot.R", [0.0, 0.86, 0.0], qx90, 0.30),
        ],
        root_count: 0,
    };
    let mut id = sk.bones.len() as u32;
    let mut chain = 0usize;
    while sk.bones.len() < total {
        let frac = |k: f64| ((chain as f64 + 1.0) * k).fract();
        // Hips sit at [0, 0.90, 0] with identity rotation, so a world offset
        // from the hips is the local translation.
        let base = [-0.14 + 0.28 * frac(0.618_033_988_749_895), 0.05 + 0.50 * frac(0.754_877_666_246_693), -0.07 + 0.14 * frac(0.569_840_290_998_053)];
        let mut parent = 0i32;
        for k in 0..4 {
            if sk.bones.len() >= total {
                break;
            }
            let t = if k == 0 { base } else { [0.0, 0.05, 0.0] };
            sk.bones.push(IrBone::new(id, parent, format!("extra{chain}.{k}"), Trs { t, r: bw_math::QUAT_IDENTITY, ..Trs::IDENTITY }, 0.05));
            parent = id as i32;
            id += 1;
        }
        chain += 1;
    }
    sk.recount_roots();
    sk
}

fn write_obj(mesh: &TriMesh, path: &std::path::Path) {
    let f = std::fs::File::create(path).expect("create obj");
    let mut w = std::io::BufWriter::new(f);
    for p in &mesh.positions {
        writeln!(w, "v {} {} {}", p[0], p[1], p[2]).expect("write obj");
    }
    for t in mesh.indices.as_chunks::<3>().0 {
        writeln!(w, "f {} {} {}", t[0] + 1, t[1] + 1, t[2] + 1).expect("write obj");
    }
    w.flush().expect("flush obj");
}
