use super::*;

fn p(v: &[&str]) -> Result<Args, String> {
    parse_args(v.iter().map(|s| s.to_string()))
}

#[test]
fn spec_style_invocation_parses() {
    let a = p(&["--headless", "--import", "in.glb", "--export", "a.glb", "--export", "b.gltf", "--exporter", "x.y", "--export-options", "{}"]).unwrap();
    assert_eq!(a.import.as_deref(), Some(Path::new("in.glb")));
    assert_eq!(a.exports.len(), 2);
    assert_eq!(a.exports[0], ExportTarget { path: "a.glb".into(), plugin_id: None, options_json: None });
    assert_eq!(a.exports[1].plugin_id.as_deref(), Some("x.y"));
    assert_eq!(a.exports[1].options_json.as_deref(), Some("{}"));
}

#[test]
fn per_export_options_must_follow_an_export() {
    assert!(p(&["--import", "a", "--exporter", "x"]).unwrap_err().contains("must follow"));
    assert!(p(&["--import", "a", "--export", "b", "--exporter", "x", "--exporter", "y"]).unwrap_err().contains("twice"));
}

#[test]
fn usage_errors() {
    assert!(p(&[]).unwrap_err().contains("--import"));
    assert!(p(&["--import"]).unwrap_err().contains("needs a value"));
    assert!(p(&["--import", "--export"]).unwrap_err().contains("needs a value"));
    assert!(p(&["--import", "a", "--import", "b"]).unwrap_err().contains("more than once"));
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