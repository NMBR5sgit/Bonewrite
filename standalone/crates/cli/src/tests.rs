use super::*;

fn p(v: &[&str]) -> Result<Args, String> {
    parse_args(v.iter().map(|s| s.to_string()))
}

#[test]
fn spec_style_invocation_parses() {
    let a = p(&["--headless", "--import", "in.glb", "--export", "a.glb", "--export", "b.gltf", "--exporter", "x.y", "--export-options", "{}"]).unwrap();
    assert_eq!(a.import.as_deref(), Some(Path::new("in.glb")));
    assert_eq!(a.exports.len(), 2);
    assert_eq!(a.exports[0], ExportTarget { path: "a.glb".into(), plugin_id: None, options_json: None, profile: None });
    assert_eq!(a.exports[1].plugin_id.as_deref(), Some("x.y"));
    assert_eq!(a.exports[1].options_json.as_deref(), Some("{}"));
}

#[test]
fn profile_flags_parse() {
    let a = p(&["--import", "in.glb", "--profile", "unity", "--export", "a.fbx", "--export", "b.glb", "--export-profile", "godot"]).unwrap();
    assert_eq!(a.profile.as_deref(), Some("unity"));
    assert_eq!(a.exports[0].profile, None);
    assert_eq!(a.exports[1].profile.as_deref(), Some("godot"));
    assert!(p(&["--import", "in.glb", "--export-profile", "unity"]).unwrap_err().contains("must follow an --export"));
    assert!(p(&["--import", "in.glb", "--export", "a.fbx", "--export-profile", "unity", "--export-profile", "web"]).unwrap_err().contains("twice"));
    assert!(p(&["--import", "in.glb", "--profile", "unity"]).unwrap_err().contains("needs an --export"));
    assert!(p(&["--import", "in.glb", "--profile", "a", "--profile", "b", "--export", "x.fbx"]).unwrap_err().contains("more than once"));
    assert!(p(&["--list-profiles"]).unwrap().list_profiles);
}

#[test]
fn per_export_options_must_follow_an_export() {
    assert!(p(&["--import", "a", "--exporter", "x"]).unwrap_err().contains("must follow"));
    assert!(p(&["--import", "a", "--export", "b", "--exporter", "x", "--exporter", "y"]).unwrap_err().contains("twice"));
}

#[test]
fn batch_flags_parse() {
    let a = p(&[
        "--import", "a.glb", "--import", "dir", "--target", ".GLB", "--export-profile", "web", "--target", "fbx", "--exporter", "x.y", "--export-options", "{\"k\":1}",
        "--out-dir", "out", "--name-pattern", "{profile}/{name}.{ext}", "--overwrite",
    ])
    .unwrap();
    assert!(a.is_batch());
    assert_eq!(a.import.as_deref(), Some(Path::new("a.glb")), "the first --import stays in `import`");
    assert_eq!(a.imports, [PathBuf::from("a.glb"), PathBuf::from("dir")]);
    assert_eq!((a.targets[0].format.as_str(), a.targets[0].profile.as_deref()), ("glb", Some("web")));
    assert_eq!((a.targets[1].exporter.as_deref(), a.targets[1].export_options.clone()), (Some("x.y"), Some(serde_json::json!({ "k": 1 }))));
    assert_eq!((a.out_dir.as_deref(), a.name_pattern.as_deref(), a.overwrite), (Some(Path::new("out")), Some("{profile}/{name}.{ext}"), true));
    assert!(p(&["--import", "a", "--target", "glb", "--profile", "unity"]).is_ok(), "--profile is the default for every target");
    let errs = [
        (&["--import", "a", "--target", "glb", "--export", "b.fbx"][..], "--export writes one file"),
        (&["--import", "a", "--target", "glb", "--round-trip", "b.fbx"], "not available in a batch"),
        (&["--import", "a", "--export", "b.glb", "--overwrite"], "need --target"),
        (&["--import", "a", "--export", "b.glb", "--out-dir", "o"], "need --target"),
        (&["--import", "a", "--target", "gl.b"], "not a file extension"),
        (&["--import", "a", "--target", "glb", "--name-pattern", "{nom}.{ext}"], "unknown placeholder"),
        (&["--import", "a", "--target", "glb", "--export-profile", "a", "--export-profile", "b"], "twice for --target glb"),
        (&["--import", "a", "--target", "glb", "--export-options", "[1]"], "JSON object"),
        (&["--target", "glb", "--out-dir", "o"], "--import"),
        (&["--list-plugins", "--target", "glb", "--out-dir", "o"], "need an --import"),
        (&["--import", "a", "--targets", "x", "--targets", "y"], "more than once"),
    ];
    for (args, want) in errs {
        let e = p(args).unwrap_err();
        assert!(e.contains(want), "{args:?}: {e}");
    }
}

#[test]
fn usage_errors() {
    assert!(p(&[]).unwrap_err().contains("--import"));
    assert!(p(&["--import"]).unwrap_err().contains("needs a value"));
    assert!(p(&["--import", "--export"]).unwrap_err().contains("needs a value"));
    // Several inputs without a target: batch inspection (import + report).
    let a = p(&["--import", "a", "--import", "b"]).unwrap();
    assert!(a.is_batch() && a.is_inspection());
    assert!(p(&["--import", "a", "--import", "b", "--out-dir", "o"]).unwrap_err().contains("need --target"));
    assert!(p(&["--import", "a", "--import", "b", "--profile", "godot"]).unwrap_err().contains("--profile needs"));
    assert!(p(&["--import", "a", "--import", "b", "--export", "x.glb"]).unwrap_err().contains("--export writes one file"));
    // --zip-entry: one .zip or .rar input only.
    assert_eq!(p(&["--import", "m.zip", "--zip-entry", "source/x.fbx"]).unwrap().zip_entry.as_deref(), Some("source/x.fbx"));
    assert_eq!(p(&["--import", "m.RAR", "--zip-entry", "source/x.fbx"]).unwrap().zip_entry.as_deref(), Some("source/x.fbx"));
    assert!(p(&["--import", "m.glb", "--zip-entry", "x.fbx"]).unwrap_err().contains("needs a .zip or .rar --import"));
    assert!(p(&["--import", "a.zip", "--import", "b.zip", "--zip-entry", "x.fbx"]).unwrap_err().contains("one .zip --import"));
    assert!(p(&["--import", "a.zip", "--zip-entry", "x", "--zip-entry", "y"]).unwrap_err().contains("more than once"));
    assert!(p(&["--import", "a", "--template", "humanoid"]).unwrap_err().contains("unknown argument"));
    assert!(p(&["--import", "a", "--report", "xml"]).unwrap_err().contains("text or json"));
    assert!(p(&["--import", "a", "--allow", "nocolon"]).unwrap_err().contains("<plugin-id>:<capability>"));
    assert!(p(&["--import", "a", "--allow", ":read_files"]).is_err());
    assert!(p(&["--list-plugins", "--export", "x"]).unwrap_err().contains("needs an --import"));
}

#[test]
fn info_commands_need_no_import() {
    assert!(p(&["--help"]).unwrap().help);
    assert!(p(&["-V"]).unwrap().version);
    let a = p(&["--list-plugins", "--plugin-dir", "d", "--allow", "a.b:read_files", "--report", "json"]).unwrap();
    assert!(a.list_plugins);
    assert_eq!(a.allow, [("a.b".to_string(), "read_files".to_string())]);
    assert_eq!(a.report, ReportFormat::Json);
}

#[test]
fn usage_names_the_product_binary() {
    let u = usage();
    assert!(u.contains(CLI_BINARY) && u.contains(PROJECT_EXTENSION));
}

#[test]
fn run_reports_usage_errors_on_stderr() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(["--bogus".to_string()], &mut out, &mut err);
    assert_eq!(code, EXIT_USAGE);
    assert!(out.is_empty());
    assert!(String::from_utf8(err).unwrap().contains("unknown argument '--bogus'"));
}

#[test]
fn builtins_register_cleanly() {
    let (reg, failed) = registry(&Args::default());
    assert!(failed.is_empty(), "{failed:?}");
    assert!(reg.get(fmt_gltf::PLUGIN_ID).is_some_and(|p| p.has_importer() && p.has_exporter()));
}

#[test]
fn round_trip_flag_parses_and_needs_an_import() {
    let a = p(&["--import", "in.glb", "--round-trip", "x.fbx", "--round-trip", "y.bonewrite"]).unwrap();
    assert_eq!(a.round_trips, [PathBuf::from("x.fbx"), PathBuf::from("y.bonewrite")]);
    assert!(p(&["--list-plugins", "--round-trip", "x.fbx"]).unwrap_err().contains("--round-trip needs an --import"));
    assert!(usage().contains("--round-trip"));
}

#[test]
fn round_trips_report_differences_per_format() {
    let dir = std::env::temp_dir().join(format!("bw_cli_rt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/chain_3bone.glb");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let args = [
        "--import".into(),
        s(&fixture),
        "--round-trip".into(),
        s(&dir.join("a.glb")),
        "--round-trip".into(),
        s(&dir.join(format!("a.{PROJECT_EXTENSION}"))),
        "--round-trip".into(),
        s(&dir.join("a.fbx")),
        "--round-trip".into(),
        s(&dir.join("a.nosuchformat")),
        "--report".into(),
        "json".into(),
    ];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(args, &mut out, &mut err);
    let _ = std::fs::remove_dir_all(&dir);
    let err = String::from_utf8(err).unwrap();
    assert_eq!(code, EXIT_EXPORT, "{err}");
    let doc: Value = serde_json::from_slice(&out).unwrap();
    let rt = doc["round_trips"].as_array().unwrap();
    assert_eq!(rt.len(), 4);
    assert_eq!(rt[0]["lossless"], true, "{}", rt[0]);
    assert_eq!(rt[1]["lossless"], true, "{}", rt[1]);
    assert_eq!(rt[1]["exporter"], PROJECT_FORMAT_ID);
    assert_eq!(rt[2]["silent_loss"], false, "{}", rt[2]);
    assert_eq!(rt[3]["ok"], false);
    assert!(err.contains("a.nosuchformat"), "{err}");
}
/// A panic in the CLI writes a local, anonymous crash report (ADR-0034).
/// Panic hooks are global: serialize with the other hook users.
#[test]
fn panic_hook_writes_a_local_crash_report() {
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("bw_cli_crash_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let installed = bw_crash::install(CLI_BINARY, "0.0.1", &dir);
    let r = std::panic::catch_unwind(|| std::panic::panic_any("cli boom"));
    assert!(r.is_err());
    installed.restore();
    let reports = bw_crash::pending(&dir);
    assert_eq!(reports.len(), 1, "{:?}", reports);
    assert_eq!(reports[0].app, CLI_BINARY);
    assert_eq!(reports[0].product, PRODUCT);
    assert_eq!(reports[0].message, "cli boom");
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn animate_bakes_clips_and_refuses_bad_input() {
    use bw_ir::{BoneRole, IrBone, IrSkeleton};
    use bw_math::Trs;
    assert_eq!(p(&["--import", "a.glb", "--animate", "auto"]).unwrap().animate, Some(vec![]));
    let a = p(&["--import", "a.glb", "--animate", "walk, Tail-Sway", "--fps", "12", "--loops", "2"]).unwrap();
    assert_eq!(a.animate.unwrap().len(), 2);
    assert_eq!((a.fps, a.loops), (Some(12.0), Some(2)));
    assert!(p(&["--import", "a.glb", "--animate", "moonwalk"]).unwrap_err().contains("unknown motion"));
    assert!(p(&["--import", "a.glb", "--animate", "walk,walk"]).unwrap_err().contains("twice"));
    assert!(p(&["--import", "a.glb", "--animate", "rest_check"]).is_err());
    assert!(p(&["--import", "a.glb", "--animate", "idle", "--fps", "0"]).is_err());
    assert!(p(&["--import", "a.glb", "--fps", "24"]).unwrap_err().contains("need --animate"));
    assert!(p(&["--list-plugins", "--animate", "idle"]).unwrap_err().contains("needs an --import"));

    let dir = std::env::temp_dir().join(format!("bw_cli_anim_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let t = |y: f64| Trs { t: [0.0, y, 0.0], ..Trs::IDENTITY };
    let mut bones = vec![IrBone::new(1, -1, "root", t(1.0), 0.2), IrBone::new(2, 0, "spine", t(0.2), 0.3), IrBone::new(3, 1, "tail", t(0.3), 0.3)];
    bones[0].role = BoneRole::Root;
    bones[1].role = BoneRole::Spine;
    bones[2].role = BoneRole::Spine;
    let mut sk = IrSkeleton { id: 4, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    let input = dir.join(format!("in.{PROJECT_EXTENSION}"));
    bw_project::save(&IrScene { skeletons: vec![sk], ..Default::default() }, &input).unwrap();
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let out_file = dir.join("out.glb");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run([s(&input), s(&out_file)].iter().enumerate().flat_map(|(i, v)| [if i == 0 { "--import" } else { "--export" }.to_string(), v.clone()]).chain(["--animate".into(), "idle".into(), "--report".into(), "json".into()]), &mut out, &mut err);
    assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
    let doc: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(doc["animation"]["clips"][0]["name"], "Idle", "{doc}");
    let back = bw_ir::IrScene::default();
    let _ = back;
    // Unrigged input: exit 10 and nothing animated.
    let raw = dir.join(format!("raw.{PROJECT_EXTENSION}"));
    bw_project::save(&IrScene::default(), &raw).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(["--import".to_string(), s(&raw), "--animate".into(), "auto".into()], &mut out, &mut err);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, EXIT_AUTOMATION);
    assert!(String::from_utf8_lossy(&err).contains("rig it first"));
}

#[test]
fn transplant_flag_parses_and_needs_an_import() {
    let a = p(&["--import", "in.glb", "--transplant", "src.glb"]).unwrap();
    assert_eq!(a.transplant.as_deref(), Some(Path::new("src.glb")));
    assert!(p(&["--transplant", "src.glb"]).unwrap_err().contains("--import"));
    assert!(p(&["--import", "a", "--transplant", "x", "--transplant", "y"]).unwrap_err().contains("more than once"));
    assert!(usage().contains("--transplant"));
}

/// `--add-ribcage` through the CLI: a torso whose skeleton material has one
/// rib per side and a sternum gets `rib_01_l/_r` and `sternum` bones, the
/// collarbone roots hang on the sternum, the export carries them and the
/// asset's extras say what changed (CC BY adaptations must).
#[test]
fn add_ribcage_builds_ribs_from_the_bone_pieces_and_exports_them() {
    use bw_ir::{Influence, IrBone, IrMaterial, IrMesh, IrNode, IrSkeleton, IrSkinBinding, Submesh};
    use bw_math::Trs;
    let dir = std::env::temp_dir().join(format!("bw_cli_rib_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let t = |x: f64, y: f64, z: f64| Trs { t: [x, y, z], ..Trs::IDENTITY };
    let bones = vec![
        IrBone::new(0, -1, "pelvis", t(0.0, 0.9, 0.0), 0.1),
        IrBone::new(1, 0, "spine_01", t(0.0, 0.2, 0.0), 0.2),
        IrBone::new(2, 1, "spine_02", t(0.0, 0.25, 0.0), 0.2),
        IrBone::new(3, 2, "neck_01", t(0.0, 0.2, 0.0), 0.1),
        IrBone::new(4, 2, "girdle_l", t(0.02, 0.15, 0.13), 0.05),
        IrBone::new(5, 4, "clavicle_l", t(0.0, 0.0, 0.0), 0.12),
        IrBone::new(6, 2, "girdle_r", t(-0.02, 0.15, 0.13), 0.05),
        IrBone::new(7, 6, "clavicle_r", t(0.0, 0.0, 0.0), 0.12),
    ];
    let mut sk = IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    let ibms: Vec<_> = sk.world_bind_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    type Buf = (Vec<[f32; 3]>, Vec<u32>, Vec<Vec<Influence>>);
    let mut buf: Buf = (Vec::new(), Vec::new(), Vec::new());
    fn strip_into((pos, idx, infl): &mut Buf, pts: &[[f64; 3]], w: f64, bone: u32) {
        let base = pos.len() as u32;
        for p in pts {
            pos.push([p[0] as f32, p[1] as f32, p[2] as f32]);
            pos.push([p[0] as f32, (p[1] + w) as f32, p[2] as f32]);
            infl.extend([vec![Influence { bone_index: bone, weight: 1.0 }], vec![Influence { bone_index: bone, weight: 1.0 }]]);
        }
        for i in 0..pts.len() as u32 - 1 {
            let (a, b, c, d) = (base + 2 * i, base + 2 * i + 1, base + 2 * i + 2, base + 2 * i + 3);
            idx.extend([a, b, c, b, d, c]);
        }
    }
    for s in [1.0, -1.0] {
        let arc: Vec<[f64; 3]> = (0..=8).map(|i| { let a = 2.5 * i as f64 / 8.0; [s * (0.01 + 0.11 * a.sin()), 1.3 - 0.003 * i as f64, -0.02 + 0.07 * (1.0 - a.cos())] }).collect();
        strip_into(&mut buf, &arc, 0.006, 2);
    }
    strip_into(&mut buf, &[[0.0, 1.42, 0.145], [0.0, 1.36, 0.148], [0.0, 1.3, 0.15], [0.0, 1.24, 0.146], [0.0, 1.18, 0.14]], 0.004, 2);
    let bone_tris = buf.1.len() as u32;
    strip_into(&mut buf, &[[0.0, 0.0, 0.0], [0.05, 0.0, 0.0]], 1.6, 0);
    let (pos, idx, infl) = buf;
    let all = idx.len() as u32;
    let n = pos.len();
    let mesh = IrMesh {
        id: 0,
        name: "body".into(),
        positions: pos,
        indices: idx,
        submeshes: vec![Submesh { start: 0, count: bone_tris, material: Some(0) }, Submesh { start: bone_tris, count: all - bone_tris, material: Some(1) }],
        skin: Some(IrSkinBinding { skeleton: 0, influences_per_vertex: infl, inverse_bind_matrices: ibms }),
        ..Default::default()
    };
    assert_eq!(mesh.skin.as_ref().unwrap().influences_per_vertex.len(), n);
    let nodes = vec![
        IrNode { id: 0, name: "rig_node".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(0), tags: vec![], visible: true },
        IrNode { id: 1, name: "body_node".into(), parent: None, local: Trs::IDENTITY, mesh: Some(0), skeleton: None, tags: vec![], visible: true },
    ];
    let materials = vec![IrMaterial { name: "bones".into(), ..IrMaterial::default() }, IrMaterial { name: "skin".into(), ..IrMaterial::default() }];
    let scene = IrScene { skeletons: vec![sk], meshes: vec![mesh], nodes, materials, ..Default::default() };
    bw_project::save(&scene, &dir.join("torso.bonewrite")).unwrap();

    let out_file = dir.join("ribs.glb");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let args: Vec<String> = vec!["--import".into(), s(&dir.join("torso.bonewrite")), "--add-ribcage".into(), "--export".into(), s(&out_file), "--report".into(), "json".into()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(args, &mut out, &mut err);
    assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
    let doc: Value = serde_json::from_slice(&out).unwrap();
    let r = &doc["add_ribcage"];
    assert_eq!(r["ok"], true, "{r}");
    let names: Vec<&str> = r["ribs"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["rib_01_l", "rib_01_r"], "{r}");
    for b in r["ribs"].as_array().unwrap() {
        assert_eq!(b["parent"], "spine_02", "{r}");
        assert_eq!(b["vertices"], 18, "{r}");
        // Head beside the spine, on its own side.
        let sign = if b["name"].as_str().unwrap().ends_with("_l") { 1.0 } else { -1.0 };
        assert!((b["head"][0].as_f64().unwrap() - 0.01 * sign).abs() < 1e-4 && (b["head"][2].as_f64().unwrap() + 0.02).abs() < 1e-4, "{b}");
    }
    assert_eq!(r["sternum"]["parent"], "spine_02", "{r}");
    assert_eq!(r["reparented"], json!(["girdle_l", "girdle_r"]), "{r}");

    // The export has the bones and the change notice next to the credit.
    let (reg, _) = registry(&Args::default());
    let back = reg.import(&out_file, bw_plugin_host::OpOptions::default()).unwrap().scene;
    let sk = &back.skeletons[0];
    let at = |n: &str| sk.bones.iter().position(|b| b.name == n).unwrap_or_else(|| panic!("export lacks {n}"));
    assert_eq!(sk.bones[at("girdle_l")].parent_index, at("sternum") as i32);
    assert_eq!(sk.bones[at("rib_01_r")].parent_index, at("spine_02") as i32);
    let notes = &back.extensions.data["gltf:asset"]["extras"]["modifications"];
    assert!(notes[0].as_str().is_some_and(|n| n.contains("added a ribcage") && n.contains("2 rib bones")), "{notes}");

    // The same file again: it already has ribs.
    let args: Vec<String> = vec!["--import".into(), s(&out_file), "--add-ribcage".into(), "--report".into(), "json".into()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(args, &mut out, &mut err), EXIT_AUTOMATION);
    assert!(String::from_utf8_lossy(&err).contains("already has rib bones"));
    assert!(usage().contains("--add-ribcage"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--add-soft-tissue` through the CLI (ADR-0082): a skinned trunk with
/// breasts, glutes and a belly, bouncing; the export carries the five jiggle
/// bones under the trunk bones and their springs baked into the clip.
#[test]
fn add_soft_tissue_adds_jiggle_bones_and_exports_their_motion_baked() {
    use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrNode};
    use bw_math::Trs;
    let dir = std::env::temp_dir().join(format!("bw_cli_soft_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut scene = bw_skinning::testbody::body(1.0, 1.0);
    scene.nodes = vec![
        IrNode { id: 0, name: "rig_node".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(3), tags: vec![], visible: true },
        IrNode { id: 1, name: "body_node".into(), parent: None, local: Trs::IDENTITY, mesh: Some(0), skeleton: None, tags: vec![], visible: true },
    ];
    // The pelvis bounces 5 cm four times a second.
    let times: Vec<f32> = (0..=40).map(|i| i as f32 * 0.025).collect();
    let values = times.iter().flat_map(|t| [0.0, 1.0 + 0.05 * (t * 4.0 * std::f32::consts::TAU).sin().abs(), 0.0]).collect();
    let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: 3, bone_id: 10 }, path: AnimPath::Translation, interpolation: Interpolation::Linear, times, values };
    scene.animations.push(IrAnimationClip { name: "bounce".into(), channels: vec![ch] });
    bw_project::save(&scene, &dir.join("trunk.bonewrite")).unwrap();

    let out_file = dir.join("soft.glb");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let args: Vec<String> = vec!["--import".into(), s(&dir.join("trunk.bonewrite")), "--add-soft-tissue".into(), "--export".into(), s(&out_file), "--report".into(), "json".into()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(args, &mut out, &mut err);
    assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
    let doc: Value = serde_json::from_slice(&out).unwrap();
    let r = &doc["add_soft_tissue"];
    assert_eq!(r["ok"], true, "{r}");
    let got: Vec<(&str, &str)> = r["bones"].as_array().unwrap().iter().map(|b| (b["name"].as_str().unwrap(), b["parent"].as_str().unwrap())).collect();
    assert_eq!(got, [("breast_l", "spine_04"), ("breast_r", "spine_04"), ("glute_l", "pelvis"), ("glute_r", "pelvis"), ("belly", "spine_01")], "{r}");

    // The export: the bones under their trunk bones, and the clip keys them
    // (the bake), swinging as the pelvis bounces.
    let (reg, _) = registry(&Args::default());
    let back = reg.import(&out_file, bw_plugin_host::OpOptions::default()).unwrap().scene;
    let sk = &back.skeletons[0];
    let at = |n: &str| sk.bones.iter().position(|b| b.name == n).unwrap_or_else(|| panic!("export lacks {n}"));
    assert_eq!(sk.bones[at("breast_l")].parent_index, at("spine_04") as i32);
    assert_eq!(sk.bones[at("glute_r")].parent_index, at("pelvis") as i32);
    let clip = back.animations.iter().find(|a| a.name == "bounce").expect("clip");
    let id = sk.bones[at("breast_l")].id;
    let rot = clip
        .channels
        .iter()
        .find(|c| matches!(c.target, AnimTarget::Bone { bone_id, .. } if bone_id == id) && c.path == AnimPath::Rotation)
        .expect("the spring is baked into the clip");
    let rest = sk.bones[at("breast_l")].rest_local.r;
    let swing = rot.values.chunks(4).map(|q| 2.0 * (q.iter().zip(rest).map(|(a, b)| *a as f64 * b).sum::<f64>().abs().min(1.0)).acos()).fold(0.0, f64::max);
    assert!(swing > 1f64.to_radians() && swing < 0.5, "the breast swings with the bounce, within its limit: {swing} rad");
    // The tags survive the GLB: the same file again already has them.
    let args: Vec<String> = vec!["--import".into(), s(&out_file), "--add-soft-tissue".into(), "--report".into(), "json".into()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(args, &mut out, &mut err), EXIT_AUTOMATION);
    assert!(String::from_utf8_lossy(&err).contains("already has soft-tissue bones"));
    assert!(usage().contains("--add-soft-tissue"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Run-15 through the CLI: a muscle-rig-style source (+Z toes, muscle and
/// ease bones, one clip) replaces the scene's skeleton, every mesh is
/// rebound, the clip is carried over and the export names the new bones.
#[test]
fn transplant_replaces_skeleton_rebinds_and_carries_clips() {
    use bw_ir::{AnimPath, AnimTarget, BoneRole, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrMesh, IrNode, IrSkeleton, IrSkinBinding};
    use bw_math::Trs;
    let dir = std::env::temp_dir().join(format!("bw_cli_tp_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Target: an old 3-bone rig bound to a box mesh standing on the grid.
    let t = |y: f64| Trs { t: [0.0, y, 0.0], ..Trs::IDENTITY };
    let mut old_bones = vec![IrBone::new(1, -1, "root", t(0.0), 0.1), IrBone::new(2, 0, "spine", t(0.1), 0.5), IrBone::new(3, 1, "head", t(0.6), 0.3)];
    old_bones[0].role = BoneRole::Root;
    let mut old_sk = IrSkeleton { id: 0, name: "old_rig".into(), bones: old_bones, root_count: 0 };
    old_sk.recount_roots();
    let ibms = old_sk.world_bind_matrices();
    let positions: Vec<[f32; 3]> = vec![
        [-0.2, 0.0, -0.15], [0.2, 0.0, -0.15], [0.2, 0.0, 0.15], [-0.2, 0.0, 0.15],
        [-0.2, 1.0, -0.15], [0.2, 1.0, -0.15], [0.2, 1.0, 0.15], [-0.2, 1.0, 0.15],
    ];
    let indices: Vec<u32> = vec![0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7, 6, 3, 0, 4, 3, 4, 7];
    let mesh = IrMesh {
        id: 0,
        name: "body".into(),
        positions,
        indices,
        skin: Some(IrSkinBinding { skeleton: 0, influences_per_vertex: vec![vec![]; 8], inverse_bind_matrices: ibms }),
        ..Default::default()
    };
    let nodes = vec![
        IrNode { id: 0, name: "rig_node".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(0), tags: vec![], visible: true },
        IrNode { id: 1, name: "body_node".into(), parent: None, local: Trs::IDENTITY, mesh: Some(0), skeleton: None, tags: vec![], visible: true },
    ];
    let target = IrScene { skeletons: vec![old_sk], meshes: vec![mesh], nodes, ..Default::default() };
    bw_project::save(&target, &dir.join("target.bonewrite")).unwrap();

    // Source: muscle-rig style, +Z toes, one muscle + one ease bone, squat clip.
    let st = |x: f64, y: f64, z: f64| Trs { t: [x, y, z], ..Trs::IDENTITY };
    let src_bones = vec![
        IrBone::new(10, -1, "root", st(0.0, 0.0, 0.0), 0.1),
        IrBone::new(11, 0, "pelvis", st(0.0, 0.9, 0.0), 0.15),
        IrBone::new(12, 1, "thigh_r", st(0.09, -0.45, 0.0), 0.45),
        IrBone::new(13, 2, "shin_r", st(0.0, -0.45, 0.0), 0.45),
        IrBone::new(14, 3, "foot_r", st(0.0, -0.45, 0.0), 0.06),
        IrBone::new(15, 4, "toes_r", st(0.0, 0.0, 0.09), 0.12),
        IrBone::new(16, 1, "pectoral_inner_r", st(0.05, 0.35, -0.1), 0.15),
        IrBone::new(17, 2, "thigh_ease1_r", st(0.0, -0.2, 0.0), 0.1),
    ];
    let mut src_sk = IrSkeleton { id: 5, name: "muscle_rig".into(), bones: src_bones, root_count: 0 };
    src_sk.recount_roots();
    let clip = IrAnimationClip {
        name: "squat".into(),
        channels: vec![IrAnimChannel {
            target: AnimTarget::Bone { skeleton: 5, bone_id: 11 },
            path: AnimPath::Translation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0, 2.0],
            values: vec![0.0, 0.9, 0.0, 0.0, 0.4, -0.2, 0.0, 0.9, 0.0],
        }],
    };
    let src = IrScene { skeletons: vec![src_sk], animations: vec![clip], ..Default::default() };
    bw_project::save(&src, &dir.join("source.bonewrite")).unwrap();

    let out_file = dir.join("out.glb");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let args: Vec<String> = vec![
        "--import".into(),
        s(&dir.join("target.bonewrite")).into(),
        "--transplant".into(),
        s(&dir.join("source.bonewrite")).into(),
        "--export".into(),
        s(&out_file).into(),
        "--report".into(),
        "json".into(),
    ];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(args, &mut out, &mut err);
    let err_text = String::from_utf8_lossy(&err).into_owned();
    assert_eq!(code, EXIT_OK, "{err_text}");
    let doc: Value = serde_json::from_slice(&out).unwrap();
    let tp = &doc["transplant"];
    assert_eq!(tp["ok"], true, "{tp}");
    // A box has no feet and the old rig no toes: the facing falls back to
    // -Z, reported as such, and the +Z source is mirrored onto it.
    assert_eq!(tp["facing"]["evidence"], "assumed -Z", "{tp}");
    // The fixture has no fingers and no hand mesh: nothing to roll.
    assert!(tp["hands"].as_array().is_some_and(|h| h.iter().all(|t| t["degrees"] == 0.0)), "{tp}");
    assert_eq!(tp["facing"]["sign"], -1.0, "{tp}");
    assert_eq!(tp["flipped"], true, "+Z source must flip onto the -Z target");
    assert_eq!(tp["bones"], 8);
    assert_eq!(tp["muscle_bones"], 1, "{tp}");
    assert_eq!(tp["ease_bones"], 1, "{tp}");
    assert!(tp["scale"].as_f64().is_some_and(|s| s > 0.0), "{tp}");
    assert_eq!(tp["meshes_rebound"], 1);
    assert_eq!(tp["unweighted_vertices"], 0, "{tp}");
    assert_eq!(tp["clips"][0]["name"], "squat", "{tp}");
    assert_eq!(tp["clips"][0]["ok"], true, "{tp}");

    // The export carries the new skeleton, its muscle/ease bones and the clip.
    let raw = String::from_utf8_lossy(&std::fs::read(&out_file).unwrap()).into_owned();
    assert!(raw.contains("pectoral_inner_r"), "muscle bone missing from the export");
    assert!(raw.contains("thigh_ease1_r"), "ease bone missing from the export");
    assert!(raw.contains("toes_r"), "toe bone missing from the export");
    assert!(raw.contains("squat"), "clip missing from the export");
    assert!(!raw.contains("old_rig"), "the old skeleton must be gone");
    let _ = std::fs::remove_dir_all(&dir);
}