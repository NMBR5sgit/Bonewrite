//! The worker side: `bonewrite-worker --package <dir> [--approve <cap>]...`.
//!
//! Loads exactly one native package through the ordinary
//! [`Registry::load_package`] (so the capability gate, option validation,
//! provenance and the RigHost scene API are the editor's own code) and
//! serves [`Request`]s from stdin until `shutdown` or end of input.
//!
//! * `import` / `export` run through [`Registry::import`] /
//!   [`Registry::export`] with the plugin forced. The editor's registry
//!   post-processes the result again (provenance, `bw_ir::validate`), so
//!   the worker removes its own validation entries from an import report
//!   (they are re-added by the editor; see [`strip_validation`]). Export
//!   pre-flight entries are de-duplicated on the editor side.
//! * `can_read` / `probe` call the importer vtable directly: they are pure
//!   functions of their arguments (no `RigHost`), and `bw_plugin_host`
//!   does not expose them on a registered plugin. The library is opened a
//!   second time, which returns the module the registry already loaded and
//!   initialised.
//! * `suggest` (ABI v4, ADR-0066 slice 2) runs through
//!   [`Registry::run_suggester`]. This is the only process that loads a
//!   suggester ([`Registry::allow_in_process_suggesters`]).
//! * A reader thread owns stdin: `cancel` frames set the running
//!   operation's flag while the main thread is inside the plugin.

use std::ffi::OsString;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use bw_core::FidelityReport;
use bw_ir::{IrScene, IssueLevel};
use bw_plugin_abi::sdk::c_string;
use bw_plugin_abi::*;
use bw_plugin_host::manifest::{self, KNOWN_CAPABILITIES};
use bw_plugin_host::{HostError, OpOptions, PluginManifest, ProgressCallback, Registry, Trust};

use crate::protocol::{Event, FailKind, Noise, PROTOCOL_VERSION, Request, WireGranted, read_frame, write_frame};

pub const USAGE: &str = "usage: bonewrite-worker --package <dir> [--approve read_files] [--approve write_files]";

/// Exit codes of the worker binary.
pub const EXIT_OK: i32 = 0;
pub const EXIT_LOAD_FAILED: i32 = 2;
pub const EXIT_EDITOR_GONE: i32 = 3;
pub const EXIT_USAGE: i32 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub package: PathBuf,
    pub approve: Vec<String>,
}

pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut it = args.into_iter();
    let (mut package, mut approve) = (None, Vec::new());
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--package") => package = Some(PathBuf::from(it.next().ok_or("--package needs a directory")?)),
            Some("--approve") => {
                let cap = it.next().ok_or("--approve needs a capability")?;
                let cap = cap.to_str().ok_or("capability is not UTF-8")?.to_string();
                if !KNOWN_CAPABILITIES.contains(&cap.as_str()) {
                    return Err(format!("unknown capability '{cap}' (known: {})", KNOWN_CAPABILITIES.join(", ")));
                }
                approve.push(cap);
            }
            _ => return Err(format!("unexpected argument '{}'", a.to_string_lossy())),
        }
    }
    Ok(Args { package: package.ok_or("--package is required")?, approve })
}

type Out = Arc<Mutex<std::io::Stdout>>;

fn send(out: &Out, ev: &Event, body: &[u8]) -> bool {
    let mut g = out.lock().unwrap_or_else(|e| e.into_inner());
    write_frame(&mut *g, ev, body).is_ok()
}

/// Direct access to the importer's pure entry points.
struct Sniffer {
    importer: Option<*const RigImporterV1>,
    // Dropped after the registry (field of `Served`, declared last).
    _lib: Option<libloading::Library>,
}

impl Sniffer {
    fn open(pkg: &Path, m: &PluginManifest) -> Result<Self, String> {
        if m.kind_mask() & RIG_KIND_IMPORTER == 0 {
            return Ok(Self { importer: None, _lib: None });
        }
        let path = manifest::locate_library(pkg, m).map_err(|e| e.0)?;
        // SAFETY: the registry has already loaded (and initialised) this
        // very library; opening it again only adds a reference.
        let lib = unsafe { libloading::Library::new(&path) }.map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: symbol type per the ABI; the library outlives the pointer.
        let get = unsafe { lib.get::<FnGetImporter>(SYM_GET_IMPORTER) }.map_err(|e| format!("rig_get_importer: {e}"))?;
        let p = catch_unwind(AssertUnwindSafe(|| get())).unwrap_or(std::ptr::null());
        Ok(Self { importer: (!p.is_null()).then_some(p), _lib: Some(lib) })
    }

    fn imp(&self) -> Option<&RigImporterV1> {
        // SAFETY: non-null static vtable of a library kept loaded by `_lib`.
        self.importer.map(|p| unsafe { &*p })
    }

    fn can_read(&self, head: &[u8], ext: &str) -> bool {
        let Some(imp) = self.imp() else { return false };
        let ext_c = c_string(ext);
        catch_unwind(AssertUnwindSafe(|| (imp.can_read)(head.as_ptr(), head.len(), ext_c.as_ptr()))).unwrap_or(0) > 0
    }

    fn probe(&self, path: &Path, head: &[u8]) -> u32 {
        let Some(imp) = self.imp() else { return 0 };
        let pc = c_string(&display_path(path).to_string_lossy());
        catch_unwind(AssertUnwindSafe(|| (imp.probe)(pc.as_ptr(), head.as_ptr(), head.len()))).unwrap_or(0).clamp(0, 100) as u32
    }
}

/// Strip the Windows verbatim prefix, as the plugin host does for paths
/// handed to plugins.
fn display_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

struct Served {
    reg: Registry,
    id: String,
    sniff: Sniffer,
}

fn load(args: &Args) -> Result<Served, String> {
    let text = std::fs::read_to_string(args.package.join("plugin.toml")).map_err(|e| format!("{}: plugin.toml: {e}", args.package.display()))?;
    let m = PluginManifest::parse(&text).map_err(|e| format!("{}: {e}", args.package.display()))?;
    let mut trust = Trust::default();
    for cap in &args.approve {
        trust.approve(&m.id, cap);
    }
    let mut reg = Registry::new(trust);
    // This process is the isolation boundary suggesters must run behind.
    reg.allow_in_process_suggesters();
    let p = reg.load_package(&args.package).map_err(|e| e.to_string())?;
    if p.backend() == "data" {
        return Err(format!("{}: a data-only package has no code to run in a worker", m.id));
    }
    let sniff = Sniffer::open(&args.package, &m)?;
    Ok(Served { reg, id: m.id, sniff })
}

enum Job {
    Run(Request, Vec<u8>, Arc<AtomicBool>),
    Bad { id: u64, message: String },
    Shutdown,
}

/// Owns stdin: forwards requests, applies `cancel` immediately.
fn reader(tx: mpsc::Sender<Job>) {
    let stdin = std::io::stdin();
    let mut r = stdin.lock();
    let mut noise = Noise::default();
    let mut current: (u64, Arc<AtomicBool>) = (u64::MAX, Arc::default());
    loop {
        let f = match read_frame(&mut r, &mut noise) {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                eprintln!("bonewrite-worker: bad request stream: {e}");
                break;
            }
        };
        let job = match serde_json::from_slice::<Request>(&f.header) {
            Ok(Request::Cancel { id }) => {
                if current.0 == id {
                    current.1.store(true, Ordering::Relaxed);
                }
                continue;
            }
            Ok(Request::Shutdown) => break,
            Ok(req) => {
                let flag = Arc::new(AtomicBool::new(false));
                current = (req.id().unwrap_or(0), flag.clone());
                Job::Run(req, f.body, flag)
            }
            Err(e) => {
                let id = serde_json::from_slice::<serde_json::Value>(&f.header).ok().and_then(|v| v.get("id")?.as_u64()).unwrap_or(0);
                Job::Bad { id, message: format!("request could not be decoded: {e}") }
            }
        };
        if tx.send(job).is_err() {
            return;
        }
    }
    if !noise.is_empty() {
        eprintln!("bonewrite-worker: ignored {} stray input byte(s)", noise.total);
    }
    let _ = tx.send(Job::Shutdown);
}

/// Run the worker; returns the process exit code.
pub fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(m) => {
            eprintln!("bonewrite-worker: {m}\n{USAGE}");
            return EXIT_USAGE;
        }
    };
    let served = match load(&args) {
        Ok(s) => s,
        Err(message) => {
            eprintln!("bonewrite-worker: {message}");
            send(&out, &Event::LoadFailed { message }, &[]);
            return EXIT_LOAD_FAILED;
        }
    };
    let version = served.reg.get(&served.id).map(|p| p.manifest.version.clone()).unwrap_or_default();
    if !send(&out, &Event::Ready { protocol: PROTOCOL_VERSION, plugin_id: served.id.clone(), version }, &[]) {
        return EXIT_EDITOR_GONE;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || reader(tx));
    for job in rx {
        let ok = match job {
            Job::Shutdown => break,
            Job::Bad { id, message } => send(&out, &failed(id, FailKind::Request, RIG_ERR_INVALID, message, None), &[]),
            Job::Run(req, body, cancel) => serve_one(&served, &out, req, body, cancel),
        };
        if !ok {
            return EXIT_EDITOR_GONE;
        }
    }
    let _ = std::io::stderr().flush();
    drop(served);
    EXIT_OK
}

fn failed(id: u64, kind: FailKind, code: i32, message: String, report: Option<FidelityReport>) -> Event {
    Event::Failed { id, kind, code, message, report }
}

fn failed_from(id: u64, e: HostError) -> Event {
    let message = e.to_string();
    match e {
        HostError::Plugin { code, report, .. } => failed(id, FailKind::Plugin, code, message, Some(report)),
        HostError::Cancelled => failed(id, FailKind::Cancelled, RIG_ERR_CANCELLED, message, None),
        HostError::ExportBlocked { report } => failed(id, FailKind::Blocked, RIG_ERR_INVALID, message, Some(report)),
        HostError::Io(_) => failed(id, FailKind::Host, RIG_ERR_IO, message, None),
        HostError::Options(_) => failed(id, FailKind::Host, RIG_ERR_INVALID, message, None),
        HostError::NoImporter(_) | HostError::NoExporter(_) | HostError::NoSuggester(_) => failed(id, FailKind::Host, RIG_ERR_UNSUPPORTED, message, None),
        _ => failed(id, FailKind::Host, RIG_ERR_INTERNAL, message, None),
    }
}

/// Remove the `bw_ir::validate` entries [`Registry::import`] appended to
/// the end of the report; the editor's registry validates the same scene
/// again. Returns false (and keeps the report whole: duplicates are better
/// than loss) when the tail does not match exactly.
pub fn strip_validation(report: &mut FidelityReport, scene: &IrScene) -> bool {
    let mut expected = FidelityReport::default();
    for issue in bw_ir::validate(scene) {
        match issue.level {
            IssueLevel::Error => expected.error(issue.code, issue.message),
            IssueLevel::Warning => expected.warning(issue.code, issue.message),
            IssueLevel::Info => expected.read(issue.code, issue.message),
        }
    }
    if !report.entries.ends_with(&expected.entries) {
        return false;
    }
    report.entries.truncate(report.entries.len() - expected.entries.len());
    true
}

fn progress_to(out: &Out, id: u64) -> ProgressCallback {
    let out = out.clone();
    Box::new(move |fraction, message| {
        send(&out, &Event::Progress { id, fraction, message: message.to_string() }, &[]);
    })
}

fn send_logs(out: &Out, id: u64, logs: &[(i32, String)]) -> bool {
    logs.iter().all(|(level, message)| send(out, &Event::Log { id, level: *level, message: message.clone() }, &[]))
}

fn check_grants(s: &Served, id: u64, granted: WireGranted) -> Result<(), Event> {
    let have = s.reg.get(&s.id).map(|p| WireGranted::from(&p.granted)).unwrap_or_default();
    if have == granted {
        return Ok(());
    }
    Err(failed(
        id,
        FailKind::Request,
        RIG_ERR_PERMISSION,
        format!("the worker runs with grants {have:?} but the operation asks for {granted:?}; restart the worker with matching approvals"),
        None,
    ))
}

fn roots_mismatch(id: u64, what: &str, want: &[PathBuf], got: &[PathBuf]) -> Event {
    failed(
        id,
        FailKind::Request,
        RIG_ERR_UNSUPPORTED,
        format!("the worker can only give the plugin {what} {want:?} (the registry's roots for this file), but the operation asks for {got:?}"),
        None,
    )
}

fn serve_one(s: &Served, out: &Out, req: Request, body: Vec<u8>, cancel: Arc<AtomicBool>) -> bool {
    let p = s.reg.get(&s.id).expect("the served plugin stays registered");
    let reply = match req {
        Request::Info { id } => Event::Info {
            id,
            has_importer: p.has_importer(),
            has_exporter: p.has_exporter(),
            import_schema: p.import_schema(),
            export_schema: p.export_schema(),
            has_suggester: p.has_suggester(),
            suggest_schema: p.suggest_schema(),
        },
        Request::CanRead { id, ext } => Event::CanRead { id, value: s.sniff.can_read(&body, &ext) },
        Request::Probe { id, path } => Event::Probe { id, value: s.sniff.probe(&path, &body) },
        Request::Import { id, path, options_json, granted, read_roots, write_roots } => {
            match import(s, out, id, &path, options_json, granted, &read_roots, &write_roots, cancel) {
                Ok((report, scene_json, logs)) => {
                    if !send_logs(out, id, &logs) {
                        return false;
                    }
                    return send(out, &Event::Imported { id, report }, &scene_json);
                }
                Err(ev) => ev,
            }
        }
        Request::Export { id, path, options_json, force, granted, read_roots, write_roots } => {
            match export(s, out, id, &path, options_json, force, granted, &read_roots, &write_roots, &body, cancel) {
                Ok((report, logs)) => {
                    if !send_logs(out, id, &logs) {
                        return false;
                    }
                    Event::Exported { id, report }
                }
                Err(ev) => ev,
            }
        }
        Request::Suggest { id, mesh, options_json, granted, read_roots } => match suggest(s, out, id, mesh, options_json, granted, &read_roots, &body, cancel) {
            Ok((report, json, logs)) => {
                if !send_logs(out, id, &logs) {
                    return false;
                }
                return send(out, &Event::Suggested { id, report }, json.as_bytes());
            }
            Err(ev) => ev,
        },
        // Handled by the reader thread.
        Request::Cancel { .. } | Request::Shutdown => return true,
    };
    send(out, &reply, &[])
}

type Imported = (FidelityReport, Vec<u8>, Vec<(i32, String)>);

#[allow(clippy::too_many_arguments)]
fn import(
    s: &Served,
    out: &Out,
    id: u64,
    path: &Path,
    options_json: String,
    granted: WireGranted,
    read_roots: &[PathBuf],
    write_roots: &[PathBuf],
    cancel: Arc<AtomicBool>,
) -> Result<Imported, Event> {
    check_grants(s, id, granted)?;
    let canon = std::fs::canonicalize(path).map_err(|e| failed(id, FailKind::Host, RIG_ERR_IO, format!("io: {}: {e}", path.display()), None))?;
    let want: Vec<PathBuf> = canon.parent().map(Path::to_path_buf).into_iter().collect();
    if read_roots != want.as_slice() {
        return Err(roots_mismatch(id, "read roots", &want, read_roots));
    }
    if !write_roots.is_empty() {
        return Err(roots_mismatch(id, "write roots", &[], write_roots));
    }
    let op = OpOptions { plugin_id: Some(s.id.clone()), options_json: Some(options_json), cancel: Some(cancel), progress: Some(progress_to(out, id)), force: false };
    let mut o = s.reg.import(&canon, op).map_err(|e| failed_from(id, e))?;
    if !strip_validation(&mut o.report, &o.scene) {
        eprintln!("bonewrite-worker: validation entries not found at the end of the import report; kept as they are");
    }
    let scene_json = serde_json::to_vec(&o.scene).map_err(|e| failed(id, FailKind::Host, RIG_ERR_INTERNAL, format!("the imported scene cannot be encoded: {e}"), Some(o.report.clone())))?;
    Ok((o.report, scene_json, o.logs))
}

#[allow(clippy::too_many_arguments)]
fn export(
    s: &Served,
    out: &Out,
    id: u64,
    path: &Path,
    options_json: String,
    force: bool,
    granted: WireGranted,
    read_roots: &[PathBuf],
    write_roots: &[PathBuf],
    scene_json: &[u8],
    cancel: Arc<AtomicBool>,
) -> Result<(FidelityReport, Vec<(i32, String)>), Event> {
    check_grants(s, id, granted)?;
    let scene: IrScene = serde_json::from_slice(scene_json)
        .map_err(|e| failed(id, FailKind::Request, RIG_ERR_INVALID, format!(
            "the scene could not be decoded in the worker ({e}); NaN or infinite numbers cannot cross the worker protocol (JSON): fix them or export with the plugin in-process"
        ), None))?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let canon_parent = std::fs::canonicalize(parent).map_err(|e| failed(id, FailKind::Host, RIG_ERR_IO, format!("io: {}: {e}", parent.display()), None))?;
    if write_roots != [canon_parent.clone()] {
        return Err(roots_mismatch(id, "write roots", &[canon_parent], write_roots));
    }
    if !read_roots.is_empty() {
        return Err(roots_mismatch(id, "read roots", &[], read_roots));
    }
    let op = OpOptions { plugin_id: Some(s.id.clone()), options_json: Some(options_json), cancel: Some(cancel), progress: Some(progress_to(out, id)), force };
    let o = s.reg.export(&scene, path, op).map_err(|e| failed_from(id, e))?;
    Ok((o.report, o.logs))
}

type Suggested = (FidelityReport, String, Vec<(i32, String)>);

/// `suggest`: the editor's registry has validated the options and resolved
/// the file options to read roots; the worker's registry does the same and
/// refuses roots that differ. The text goes back unchanged (the editor
/// maps its mesh handle).
#[allow(clippy::too_many_arguments)]
fn suggest(
    s: &Served,
    out: &Out,
    id: u64,
    mesh: i32,
    options_json: String,
    granted: WireGranted,
    read_roots: &[PathBuf],
    scene_json: &[u8],
    cancel: Arc<AtomicBool>,
) -> Result<Suggested, Event> {
    check_grants(s, id, granted)?;
    let scene: IrScene = serde_json::from_slice(scene_json).map_err(|e| {
        failed(id, FailKind::Request, RIG_ERR_INVALID, format!("the scene could not be decoded in the worker ({e}); NaN or infinite numbers cannot cross the worker protocol (JSON)"), None)
    })?;
    let (_, want) = s.reg.suggest_inputs(&s.id, Some(&options_json)).map_err(|e| failed_from(id, e))?;
    if read_roots != want.as_slice() {
        return Err(roots_mismatch(id, "read roots", &want, read_roots));
    }
    let op = OpOptions { plugin_id: Some(s.id.clone()), options_json: Some(options_json), cancel: Some(cancel), progress: Some(progress_to(out, id)), force: false };
    let o = s.reg.run_suggester(&scene, mesh, op).map_err(|e| failed_from(id, e))?;
    Ok((o.report, o.json, o.logs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn arguments() {
        let a = parse_args(os(&["--package", "p", "--approve", "read_files", "--approve", "write_files"])).unwrap();
        assert_eq!(a, Args { package: "p".into(), approve: vec!["read_files".into(), "write_files".into()] });
        assert!(parse_args(os(&[])).unwrap_err().contains("--package"));
        assert!(parse_args(os(&["--package"])).is_err());
        assert!(parse_args(os(&["--package", "p", "--approve", "root"])).unwrap_err().contains("unknown capability"));
        assert!(parse_args(os(&["--package", "p", "--bogus"])).unwrap_err().contains("unexpected"));
    }

    #[test]
    fn validation_tail_is_stripped_exactly() {
        let mut scene = IrScene::default();
        scene.meshes.push(bw_ir::IrMesh { positions: vec![[f32::NAN, 0.0, 0.0]], ..Default::default() });
        let issues = bw_ir::validate(&scene);
        assert!(!issues.is_empty());
        let mut report = FidelityReport::new("import", "x@1");
        report.read("PLUGIN", "own entry");
        let mut with = report.clone();
        for i in &issues {
            match i.level {
                IssueLevel::Error => with.error(i.code, i.message.clone()),
                IssueLevel::Warning => with.warning(i.code, i.message.clone()),
                IssueLevel::Info => with.read(i.code, i.message.clone()),
            }
        }
        let mut stripped = with.clone();
        assert!(strip_validation(&mut stripped, &scene));
        assert_eq!(stripped, report);
        // A report that does not end with the validation entries is kept.
        let mut odd = report.clone();
        assert!(!strip_validation(&mut odd, &scene));
        assert_eq!(odd, report);
        // A clean scene strips nothing.
        let mut clean = report.clone();
        assert!(strip_validation(&mut clean, &IrScene::default()));
        assert_eq!(clean, report);
    }

    #[test]
    fn verbatim_prefix_is_stripped_for_plugins() {
        assert_eq!(display_path(Path::new(r"\\?\C:\x\y.tri")), PathBuf::from(r"C:\x\y.tri"));
        assert_eq!(display_path(Path::new(r"\\?\UNC\srv\share")), PathBuf::from(r"\\?\UNC\srv\share"));
        assert_eq!(display_path(Path::new("rel/y.tri")), PathBuf::from("rel/y.tri"));
    }
}
