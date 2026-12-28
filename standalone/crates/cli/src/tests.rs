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