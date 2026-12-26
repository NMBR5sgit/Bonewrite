//! The checks behind [`run`]. Every plugin call goes through [`Suite::guarded`]:
//! forced plugin id, watchdog-driven cancellation and panic capture.

use crate::{Check, ConformanceOptions, ConformanceReport, GOLDEN_FORMAT};
use bw_core::{Category, FidelityReport};
use bw_ir::{IrScene, IssueLevel};
use bw_plugin_host::manifest::{PluginManifest, locate_library};
use bw_plugin_host::{DATA_KINDS, HostError, OpOptions, Registry, options::validate_options};
use bw_roundtrip::{DiffOptions, RoundTrip, diff_scenes};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

/// Differences listed per failing check before "... and N more".
const MAX_LISTED: usize = 12;

/// Suffix of a suggester sample (its options for one run).
const SUGGEST_SAMPLE: &str = ".suggest.json";

/// IR id of the mesh suggesters run on: ABI handle 0, a different number,
/// so a suggester that answers with the id instead of the handle fails.
const SUGGEST_MESH: bw_ir::MeshId = 7;

/// The scene every suggester sample runs on: a 0.2 x 2 x 0.2 box column
/// standing on y = 0 (12 triangles), mesh id [`SUGGEST_MESH`].
fn suggest_scene() -> IrScene {
    let (a, b) = (0.1f32, 2.0f32);
    let positions = vec![[-a, 0.0, -a], [a, 0.0, -a], [a, 0.0, a], [-a, 0.0, a], [-a, b, -a], [a, b, -a], [a, b, a], [-a, b, a]];
    let indices = vec![0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7, 6, 3, 0, 4, 3, 4, 7];
    let mut s = IrScene::default();
    s.meshes.push(bw_ir::IrMesh { id: SUGGEST_MESH, name: "column".into(), positions, indices, ..Default::default() });
    s
}

/// Run the conformance suite on the package at `package_dir`.
///
/// The package is loaded into `registry` (with its declared capabilities
/// approved, unless [`ConformanceOptions::approve_declared_capabilities`]
/// is false) and unloaded again at the end. If a plugin with the same id is
/// already registered, the `load` check fails and the existing plugin is
/// left alone. Never panics because of the plugin under test.
pub fn run(registry: &mut Registry, package_dir: &Path, opts: &ConformanceOptions) -> ConformanceReport {
    let package = package_dir.file_name().map_or_else(|| package_dir.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut report = ConformanceReport { package, plugin_id: None, plugin_version: None, backend: None, checks: Vec::new() };
    let samples = opts.samples_dir.clone().unwrap_or_else(|| package_dir.join("samples"));
    let work = Scratch::new(opts.work_dir.as_deref());
    let scrub = Scrub::new(&[(package_dir, "<pkg>"), (&samples, "<samples>"), (&work.0, "<work>")]);

    // manifest
    let manifest = match manifest_check(package_dir) {
        Ok((m, details)) => {
            report.plugin_id = Some(m.id.clone());
            report.plugin_version = Some(m.version.clone());
            report.checks.push(Check::pass("manifest", scrub.all(details)));
            m
        }
        Err(details) => {
            report.checks.push(Check::fail("manifest", scrub.all(details)));
            report.checks.push(Check::skip("load", "the manifest is invalid"));
            return report;
        }
    };

    // load
    let saved_trust = registry.trust().clone();
    if opts.approve_declared_capabilities {
        let mut t = saved_trust.clone();
        t.approve_declared(&manifest);
        registry.set_trust(t);
    }
    let loaded = registry.load_package(package_dir).map(|p| (p.backend().to_string(), p.notes.clone()));
    registry.set_trust(saved_trust);
    match loaded {
        Ok((backend, notes)) => {
            let mut d = vec![format!("loaded as {} backend", backend)];
            d.extend(notes.into_iter().map(|n| format!("note: {n}")));
            report.backend = Some(backend);
            report.checks.push(Check::pass("load", scrub.all(d)));
        }
        Err(e) => {
            let why = match &e {
                HostError::Duplicate(id) => format!("a plugin with id '{id}' is already registered; unload it first"),
                e => e.to_string(),
            };
            report.checks.push(Check::fail("load", vec![scrub.one(&why)]));
            return report;
        }
    }

    let suite = Suite { reg: registry, id: manifest.id.clone(), m: &manifest, opts, work: &work.0, scrub: &scrub };
    let mut checks = Vec::new();
    suite.options_checks(&mut checks);
    if suite.has_importer() {
        suite.sample_checks(&samples, &mut checks);
    }
    if suite.has_exporter() {
        checks.push(suite.export_empty());
    }
    if suite.has_kind("template_pack") {
        suite.template_checks(package_dir, &mut checks);
    }
    if suite.has_suggester() {
        suite.suggest_checks(&samples, &mut checks);
    }
    report.checks.extend(checks);
    registry.unload(&manifest.id);
    report
}

// ---------------------------------------------------------------- helpers

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(base: Option<&Path>) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let base = base.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let dir = base.join(format!("bw_conformance_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Replaces machine-specific paths in messages with placeholders.
struct Scrub(Vec<(String, &'static str)>);

impl Scrub {
    fn new(paths: &[(&Path, &'static str)]) -> Self {
        let mut v = Vec::new();
        for (p, tag) in paths {
            let mut forms = vec![p.display().to_string()];
            if let Ok(c) = std::fs::canonicalize(p) {
                let c = c.display().to_string();
                forms.push(c.strip_prefix(r"\\?\").unwrap_or(&c).to_string());
                forms.push(c);
            }
            for f in forms {
                if !f.is_empty() && !v.iter().any(|(x, _)| *x == f) {
                    v.push((f, *tag));
                }
            }
        }
        // Longest first, so a path is replaced before any prefix of it.
        v.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
        Self(v)
    }
    fn one(&self, s: &str) -> String {
        let mut s = s.to_string();
        for (p, tag) in &self.0 {
            s = s.replace(p.as_str(), tag);
        }
        s
    }
    fn all(&self, v: Vec<String>) -> Vec<String> {
        v.iter().map(|s| self.one(s)).collect()
    }
}

fn manifest_check(pkg: &Path) -> Result<(PluginManifest, Vec<String>), Vec<String>> {
    let path = pkg.join("plugin.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| vec![format!("cannot read plugin.toml: {e}")])?;
    let m = PluginManifest::parse(&text).map_err(|e| vec![format!("plugin.toml is invalid: {e}")])?;
    let mut d = vec![format!("{} {} kinds [{}]", m.id, m.version, m.kinds.join(", "))];
    if !m.capabilities.is_empty() {
        d.push(format!("capabilities: {}", m.capabilities.join(", ")));
    }
    for k in m.unknown_keys() {
        d.push(format!("note: unknown key '{k}' (ignored by the host)"));
    }
    let data_only = m.kinds.iter().all(|k| DATA_KINDS.contains(&k.as_str()));
    if !data_only && pkg.join("module.wasm").is_file() {
        d.push("code: module.wasm".into());
    } else if !data_only {
        match locate_library(pkg, &m) {
            Ok(lib) => {
                // Package-relative with '/', so the report reads the same on every OS.
                let rel = lib.strip_prefix(pkg).map_or_else(|_| lib.display().to_string(), |r| r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"));
                d.push(format!("library: {rel}"));
            }
            Err(e) => {
                d[0] = format!("no library for this platform ({}): {e}", bw_plugin_host::manifest::platform_dir());
                return Err(d);
            }
        }
    }
    Ok((m, d))
}

/// Deterministic xorshift64* bytes.
pub(crate) fn random_bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed.max(1);
    (0..n)
        .map(|_| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect()
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "non-string panic payload".into())
}

/// Report entries as `category CODE` lines.
fn entry_lines(r: &FidelityReport) -> Vec<String> {
    r.entries.iter().map(|e| format!("{:?} {}: {}", e.category, e.code, e.message)).collect()
}

fn codes(r: &FidelityReport) -> Value {
    Value::Array(r.entries.iter().map(|e| json!({ "category": serde_json::to_value(e.category).unwrap_or(Value::Null), "code": e.code })).collect())
}

/// A failure explains itself when its report holds an error or warning.
fn explained(r: &FidelityReport) -> bool {
    r.entries.iter().any(|e| matches!(e.category, Category::Error | Category::Warning))
}

/// `arm_chain.bvh` -> `arm_chain`.
fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

fn limited(mut v: Vec<String>) -> Vec<String> {
    if v.len() > MAX_LISTED {
        let more = v.len() - MAX_LISTED;
        v.truncate(MAX_LISTED);
        v.push(format!("... and {more} more"));
    }
    v
}

/// How a guarded call ended.
enum Run<T> {
    Done(Result<T, HostError>),
    TimedOut,
    Panicked(String),
}

struct Suite<'a> {
    reg: &'a Registry,
    id: String,
    m: &'a PluginManifest,
    opts: &'a ConformanceOptions,
    work: &'a Path,
    scrub: &'a Scrub,
}

impl Suite<'_> {
    fn plugin(&self) -> Option<&bw_plugin_host::LoadedPlugin> {
        self.reg.get(&self.id)
    }
    fn has_importer(&self) -> bool {
        self.plugin().is_some_and(|p| p.has_importer())
    }
    fn has_exporter(&self) -> bool {
        self.plugin().is_some_and(|p| p.has_exporter())
    }
    fn has_kind(&self, k: &str) -> bool {
        self.plugin().is_some_and(|p| p.has_kind(k))
    }
    fn has_suggester(&self) -> bool {
        self.plugin().is_some_and(|p| p.has_suggester())
    }
    fn import_exts(&self) -> Vec<String> {
        self.m.importer.as_ref().map(|s| s.extensions.iter().map(|e| e.to_ascii_lowercase()).collect()).unwrap_or_default()
    }
    fn export_ext(&self) -> String {
        self.m.exporter.as_ref().and_then(|s| s.extensions.first()).map_or_else(|| "out".into(), |e| e.to_ascii_lowercase())
    }

    /// Run `f` with a cancel flag the watchdog sets when the time budget
    /// runs out; panics are caught.
    fn guarded<T>(&self, pre_cancelled: bool, f: impl FnOnce(OpOptions) -> Result<T, HostError>) -> Run<T> {
        let cancel = Arc::new(AtomicBool::new(pre_cancelled));
        let fired = Arc::new(AtomicBool::new(false));
        let (stop, wait) = mpsc::channel::<()>();
        let (c2, f2, budget) = (cancel.clone(), fired.clone(), self.opts.time_budget);
        let dog = std::thread::spawn(move || {
            if wait.recv_timeout(budget) == Err(mpsc::RecvTimeoutError::Timeout) {
                f2.store(true, Ordering::SeqCst);
                c2.store(true, Ordering::SeqCst);
            }
        });
        let op = OpOptions { plugin_id: Some(self.id.clone()), cancel: Some(cancel), ..OpOptions::default() };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(op)));
        let _ = stop.send(());
        let _ = dog.join();
        match r {
            Err(p) => Run::Panicked(panic_text(p.as_ref())),
            Ok(_) if fired.load(Ordering::SeqCst) => Run::TimedOut,
            Ok(r) => Run::Done(r),
        }
    }

    fn import(&self, path: &Path) -> Run<bw_plugin_host::ImportOutcome> {
        self.guarded(false, |op| self.reg.import(path, op))
    }
    fn export(&self, scene: &IrScene, path: &Path) -> Run<bw_plugin_host::ExportOutcome> {
        self.guarded(false, |op| self.reg.export(scene, path, op))
    }
    fn budget(&self) -> String {
        format!("did not finish within the time budget of {:?} (cancel flag set by the watchdog)", self.opts.time_budget)
    }
    fn err(&self, e: &HostError) -> String {
        self.scrub.one(&e.to_string())
    }

    // ------------------------------------------------------------ options

    fn options_checks(&self, out: &mut Vec<Check>) {
        let Some(p) = self.plugin() else { return };
        for (id, has, schema) in [("options.import", p.has_importer(), p.import_schema()), ("options.export", p.has_exporter(), p.export_schema())] {
            if !has {
                let what = if id == "options.import" { "importer" } else { "exporter" };
                out.push(Check::skip(id, format!("the plugin has no {what}")));
                continue;
            }
            let schema = schema.unwrap_or_default();
            if schema.trim().is_empty() {
                out.push(Check::pass(id, vec!["no options schema (any object accepted)".into()]));
                continue;
            }
            match serde_json::from_str::<Value>(&schema) {
                Err(e) => out.push(Check::fail(id, vec![format!("the options schema is not JSON: {e}")])),
                Ok(s) if s.get("type").and_then(Value::as_str) != Some("object") => out.push(Check::fail(id, vec!["the options schema root must be {\"type\":\"object\"}".into()])),
                Ok(_) => match validate_options(&schema, "{}") {
                    Ok(defaults) => out.push(Check::pass(id, vec![format!("'{{}}' accepted; defaults {defaults}")])),
                    Err(e) => out.push(Check::fail(id, vec![format!("'{{}}' rejected: {e} (every option needs a default)")])),
                },
            }
        }
    }

    // ------------------------------------------------------------ samples

    fn sample_checks(&self, dir: &Path, out: &mut Vec<Check>) {
        let exts = self.import_exts();
        let mut samples: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file() && p.extension().is_some_and(|e| exts.contains(&e.to_string_lossy().to_ascii_lowercase()))).collect())
            .unwrap_or_default();
        samples.sort();
        if samples.is_empty() {
            out.push(Check::fail("samples", vec![format!("no sample files with extension(s) {} in <samples>; ship at least one", exts.join(", "))]));
        }
        let mut first_scene = None;
        for s in &samples {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match self.import(s) {
                Run::Done(Ok(a)) => {
                    let errors: Vec<String> = a.report.entries.iter().filter(|e| e.category == Category::Error).map(|e| format!("{}: {}", e.code, e.message)).collect();
                    let summary = format!("{} skeleton(s), {} mesh(es), {} report entr(ies)", a.scene.skeletons.len(), a.scene.meshes.len(), a.report.entries.len());
                    if errors.is_empty() {
                        out.push(Check::pass(format!("import:{name}"), self.scrub.all(limited([vec![summary], entry_lines(&a.report)].concat()))));
                    } else {
                        out.push(Check::fail(format!("import:{name}"), self.scrub.all(limited([vec![format!("{} error entr(ies)", errors.len())], errors].concat()))));
                    }
                    out.push(self.golden(s, &name, &a));
                    out.push(self.determinism(s, &name, &a));
                    out.push(self.roundtrip(&name, &a));
                    if first_scene.is_none() {
                        first_scene = Some(a.scene);
                    }
                }
                other => {
                    out.push(self.outcome_fail(format!("import:{name}"), other));
                    for k in ["golden", "determinism", "roundtrip"] {
                        out.push(Check::skip(format!("{k}:{name}"), "the sample did not import"));
                    }
                }
            }
            let bytes = std::fs::read(s).unwrap_or_default();
            out.push(self.robust(&format!("robust.truncated:{name}"), &format!("trunc_{name}"), &bytes[..bytes.len() / 2]));
        }
        let ext = exts.first().cloned().unwrap_or_else(|| "bin".into());
        out.push(self.robust("robust.empty", &format!("empty.{ext}"), &[]));
        out.push(self.robust_random(&ext, samples.first()));
        match samples.first() {
            Some(s) => out.push(self.cancel_import(s)),
            None => out.push(Check::skip("cancel.import", "no sample to import")),
        }
        if self.has_exporter() {
            match &first_scene {
                Some(scene) => out.push(self.cancel_export(scene)),
                None => out.push(Check::skip("cancel.export", "no imported sample to export")),
            }
        }
    }

    fn outcome_fail<T>(&self, id: String, r: Run<T>) -> Check {
        let why = match r {
            Run::Done(Err(HostError::Plugin { code, report, .. })) => {
                let mut v = vec![format!("the plugin failed with {}", bw_plugin_host::code_name(code))];
                v.extend(entry_lines(&report));
                return Check::fail(id, self.scrub.all(limited(v)));
            }
            Run::Done(Err(e)) => self.err(&e),
            Run::Done(Ok(_)) => "unexpected success".into(),
            Run::TimedOut => self.budget(),
            Run::Panicked(p) => format!("panicked: {p}"),
        };
        Check::fail(id, vec![self.scrub.one(&why)])
    }

    fn golden_doc(a: &bw_plugin_host::ImportOutcome) -> Value {
        let mut scene = a.scene.clone();
        scene.source_metadata.source_path = None;
        json!({ "format": GOLDEN_FORMAT, "scene": serde_json::to_value(&scene).unwrap_or(Value::Null), "report": codes(&a.report) })
    }

    fn golden(&self, sample: &Path, name: &str, a: &bw_plugin_host::ImportOutcome) -> Check {
        let id = format!("golden:{name}");
        let path = sample.with_file_name(format!("{name}.expected.json"));
        let doc = Self::golden_doc(a);
        if self.opts.bless {
            let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
            text.push('\n');
            return match std::fs::write(&path, text) {
                Ok(()) => Check::pass(id, vec![format!("blessed <samples>/{name}.expected.json")]),
                Err(e) => Check::fail(id, vec![format!("cannot write the golden: {e}")]),
            };
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Check::fail(id, vec![format!("no golden <samples>/{name}.expected.json; run with BW_BLESS=1 to create it")]);
        };
        let want: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return Check::fail(id, vec![format!("the golden is not JSON: {e}")]),
        };
        if want.get("format").and_then(Value::as_str) != Some(GOLDEN_FORMAT) {
            return Check::fail(id, vec![format!("the golden's format is not '{GOLDEN_FORMAT}'")]);
        }
        let want_scene: IrScene = match want.get("scene").cloned().map(serde_json::from_value) {
            Some(Ok(s)) => s,
            Some(Err(e)) => return Check::fail(id, vec![format!("the golden scene does not parse: {e}")]),
            None => return Check::fail(id, vec!["the golden has no scene".into()]),
        };
        let mut got_scene = a.scene.clone();
        got_scene.source_metadata.source_path = None;
        // Everything is compared, provenance included.
        let diffs = diff_scenes(&want_scene, &got_scene, &DiffOptions { ignore: Vec::new(), ..DiffOptions::default() });
        let mut d: Vec<String> = diffs.iter().map(|x| format!("{:?} {}: {} -> {}", x.kind, x.path, x.left, x.right)).collect();
        let want_codes = want.get("report").cloned().unwrap_or(Value::Null);
        let got_codes = doc["report"].clone();
        if want_codes != got_codes {
            d.push(format!("report codes differ: expected {want_codes}, got {got_codes}"));
        }
        if d.is_empty() {
            Check::pass(id, vec![format!("matches <samples>/{name}.expected.json")])
        } else {
            let head = format!("{} difference(s) from <samples>/{name}.expected.json (BW_BLESS=1 rewrites it)", d.len());
            Check::fail(id, limited([vec![head], d].concat()))
        }
    }

    fn determinism(&self, sample: &Path, name: &str, a: &bw_plugin_host::ImportOutcome) -> Check {
        let id = format!("determinism:{name}");
        let b = match self.import(sample) {
            Run::Done(Ok(b)) => b,
            other => return self.outcome_fail(id, other),
        };
        let mut d = Vec::new();
        let (sa, sb) = (serde_json::to_string(&a.scene).unwrap_or_default(), serde_json::to_string(&b.scene).unwrap_or_default());
        if sa != sb {
            let n = diff_scenes(&a.scene, &b.scene, &DiffOptions { abs_tol: 0.0, rel_tol: 0.0, ignore: Vec::new() }).len();
            d.push(format!("two imports gave different scenes ({n} difference(s))"));
        }
        if a.report != b.report {
            d.push("two imports gave different reports".into());
        }
        let mut summary = "two imports are identical".to_string();
        if self.has_exporter() {
            let ext = self.export_ext();
            let (p1, p2) = (self.work.join(format!("det1_{}.{ext}", stem(name))), self.work.join(format!("det2_{}.{ext}", stem(name))));
            match (self.export(&a.scene, &p1), self.export(&a.scene, &p2)) {
                (Run::Done(Ok(r1)), Run::Done(Ok(r2))) => {
                    if std::fs::read(&p1).ok() != std::fs::read(&p2).ok() {
                        d.push("two exports wrote different bytes".into());
                    }
                    if r1.report != r2.report {
                        d.push("two exports gave different reports".into());
                    }
                    summary.push_str("; two exports are byte-identical");
                }
                (Run::Done(Err(e)), _) | (_, Run::Done(Err(e))) => summary.push_str(&format!("; export not compared ({})", self.err(&e))),
                (Run::TimedOut, _) | (_, Run::TimedOut) => d.push(format!("export {}", self.budget())),
                (Run::Panicked(p), _) | (_, Run::Panicked(p)) => d.push(format!("export panicked: {p}")),
            }
        }
        if d.is_empty() { Check::pass(id, vec![summary]) } else { Check::fail(id, self.scrub.all(d)) }
    }

    fn roundtrip(&self, name: &str, a: &bw_plugin_host::ImportOutcome) -> Check {
        let id = format!("roundtrip:{name}");
        if !self.has_exporter() {
            return Check::skip(id, "the plugin has no exporter");
        }
        let ext = self.export_ext();
        if !self.import_exts().contains(&ext) {
            return Check::skip(id, format!("the plugin does not import its export format '.{ext}'"));
        }
        let file = format!("rt_{}.{ext}", stem(name));
        let out = self.work.join(&file);
        let e = match self.export(&a.scene, &out) {
            Run::Done(Ok(e)) => e,
            Run::Done(Err(HostError::ExportBlocked { report })) => {
                let mut v = vec!["the plugin's pre-flight blocks exporting its own import".to_string()];
                v.extend(entry_lines(&report));
                return Check::fail(id, self.scrub.all(limited(v)));
            }
            other => return self.outcome_fail(id, other),
        };
        let i = match self.import(&out) {
            Run::Done(Ok(i)) => i,
            other => return self.outcome_fail(id, other),
        };
        let rt = RoundTrip { file, exporter: e.plugin_id, importer: i.plugin_id, differences: diff_scenes(&a.scene, &i.scene, &DiffOptions::default()), export: e.report, import: i.report };
        let lines: Vec<String> = rt.to_text().lines().map(str::to_string).collect();
        if rt.is_silent_loss() { Check::fail(id, self.scrub.all(limited(lines))) } else { Check::pass(id, self.scrub.all(limited(lines))) }
    }

    // ------------------------------------------------------------ robustness

    /// Import broken bytes: any clean outcome passes; a panic, a timeout, a
    /// spurious cancel or an unexplained plugin failure fails.
    fn robust_one(&self, file: &str, bytes: &[u8]) -> Result<String, String> {
        let path = self.work.join(file);
        std::fs::write(&path, bytes).map_err(|e| format!("cannot write the input: {e}"))?;
        match self.import(&path) {
            Run::Done(Ok(o)) => Ok(format!("{} bytes: imported ({} report entr(ies))", bytes.len(), o.report.entries.len())),
            Run::Done(Err(HostError::Plugin { code, report, .. })) => {
                let name = bw_plugin_host::code_name(code);
                match report.entries.iter().find(|e| matches!(e.category, Category::Error | Category::Warning)) {
                    Some(e) if explained(&report) => Ok(format!("{} bytes: rejected with {name}, {}", bytes.len(), e.code)),
                    _ => Err(format!("{} bytes: failed with {name} without a report entry saying why", bytes.len())),
                }
            }
            Run::Done(Err(HostError::Cancelled)) => Err(format!("{} bytes: returned cancelled without being cancelled", bytes.len())),
            Run::Done(Err(e)) => Ok(format!("{} bytes: rejected by the host: {}", bytes.len(), self.err(&e))),
            Run::TimedOut => Err(format!("{} bytes: {}", bytes.len(), self.budget())),
            Run::Panicked(p) => Err(format!("{} bytes: panicked: {p}", bytes.len())),
        }
    }

    fn robust(&self, id: &str, file: &str, bytes: &[u8]) -> Check {
        match self.robust_one(file, bytes) {
            Ok(d) => Check::pass(id, vec![self.scrub.one(&d)]),
            Err(d) => Check::fail(id, vec![self.scrub.one(&d)]),
        }
    }

    fn robust_random(&self, ext: &str, sample: Option<&PathBuf>) -> Check {
        let seed = self.opts.seed;
        let mut inputs = vec![("random bytes".to_string(), random_bytes(seed, 4096))];
        if let Some(s) = sample {
            // A valid start with garbage after it reaches deeper into the parser.
            let mut b = std::fs::read(s).unwrap_or_default();
            b.truncate(b.len().min(96));
            b.extend(random_bytes(seed ^ 0x9E37_79B9_7F4A_7C15, 2048));
            inputs.push(("sample head + random bytes".into(), b));
        }
        let (mut ok, mut bad) = (vec![format!("seed {seed:#x}")], Vec::new());
        for (k, (what, bytes)) in inputs.iter().enumerate() {
            match self.robust_one(&format!("random{k}.{ext}"), bytes) {
                Ok(d) => ok.push(format!("{what}, {d}")),
                Err(d) => bad.push(format!("{what}, {d}")),
            }
        }
        if bad.is_empty() { Check::pass("robust.random", self.scrub.all(ok)) } else { Check::fail("robust.random", self.scrub.all([ok, bad].concat())) }
    }

    fn export_empty(&self) -> Check {
        let id = "robust.export_empty";
        let out = self.work.join(format!("empty_scene.{}", self.export_ext()));
        let d = match self.export(&IrScene::default(), &out) {
            Run::Done(Ok(e)) => Ok(format!("exported ({} report entr(ies))", e.report.entries.len())),
            Run::Done(Err(HostError::ExportBlocked { report })) => {
                let errors: Vec<&str> = report.entries.iter().filter(|e| e.category == Category::Error).map(|e| e.code.as_str()).collect();
                Ok(format!("blocked by pre-flight: {}", errors.join(", ")))
            }
            Run::Done(Err(HostError::Plugin { code, report, .. })) if explained(&report) => Ok(format!("rejected with {}", bw_plugin_host::code_name(code))),
            Run::Done(Err(HostError::Plugin { code, .. })) => Err(format!("failed with {} without a report entry saying why", bw_plugin_host::code_name(code))),
            Run::Done(Err(HostError::Cancelled)) => Err("returned cancelled without being cancelled".into()),
            Run::Done(Err(e)) => Ok(format!("rejected by the host: {}", self.err(&e))),
            Run::TimedOut => Err(self.budget()),
            Run::Panicked(p) => Err(format!("panicked: {p}")),
        };
        match d {
            Ok(d) => Check::pass(id, vec![self.scrub.one(&d)]),
            Err(d) => Check::fail(id, vec![self.scrub.one(&d)]),
        }
    }

    // ------------------------------------------------------------ suggest (ABI v4)

    /// Suggester checks (ADR-0066 slice 2). Each `<samples>/<name>.suggest.json`
    /// holds the options of one run; relative values of the manifest's
    /// `[suggester] path_options` are resolved against `<samples>`. Every
    /// run is on [`suggest_scene`]; the text must pass the autorig intake
    /// (the only parser of suggestions) and equal its golden.
    fn suggest_checks(&self, dir: &Path, out: &mut Vec<Check>) {
        let Some(p) = self.plugin() else { return };
        out.push(match p.suggest_schema().filter(|s| !s.trim().is_empty()) {
            None => Check::pass("options.suggest", vec!["no options schema (any object accepted)".into()]),
            Some(schema) => match serde_json::from_str::<Value>(&schema) {
                Err(e) => Check::fail("options.suggest", vec![format!("the options schema is not JSON: {e}")]),
                Ok(s) if s.get("type").and_then(Value::as_str) != Some("object") => Check::fail("options.suggest", vec!["the options schema root must be {\"type\":\"object\"}".into()]),
                // Suggesters may require options (a model or input file), so '{}' need not be valid.
                Ok(_) => Check::pass("options.suggest", vec![match validate_options(&schema, "{}") {
                    Ok(d) => format!("'{{}}' accepted; defaults {d}"),
                    Err(e) => format!("'{{}}' rejected ({e}); the samples give the options"),
                }]),
            },
        });
        let mut samples: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(SUGGEST_SAMPLE))).collect())
            .unwrap_or_default();
        samples.sort();
        if samples.is_empty() {
            out.push(Check::fail("samples", vec![format!("no <name>{SUGGEST_SAMPLE} options files in <samples>; ship at least one")]));
            out.push(Check::skip("cancel.suggest", "no sample to run"));
            return;
        }
        let scene = suggest_scene();
        for s in &samples {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let opts = match self.sample_options(s, dir) {
                Ok(o) => o,
                Err(e) => {
                    out.push(Check::fail(format!("suggest:{name}"), vec![self.scrub.one(&e)]));
                    for k in ["intake", "golden", "determinism"] {
                        out.push(Check::skip(format!("{k}:{name}"), "the sample options are unusable"));
                    }
                    continue;
                }
            };
            let first = self.suggest(&scene, &opts, false);
            let a = match first {
                Run::Done(Ok(a)) => a,
                other => {
                    out.push(self.outcome_fail(format!("suggest:{name}"), other));
                    for k in ["intake", "golden", "determinism"] {
                        out.push(Check::skip(format!("{k}:{name}"), "the suggester failed"));
                    }
                    continue;
                }
            };
            let errors: Vec<String> = a.report.entries.iter().filter(|e| e.category == Category::Error).map(|e| format!("{}: {}", e.code, e.message)).collect();
            let summary = format!("{} byte(s) of suggestion, {} report entr(ies)", a.json.len(), a.report.entries.len());
            out.push(if errors.is_empty() {
                Check::pass(format!("suggest:{name}"), self.scrub.all(limited([vec![summary], entry_lines(&a.report)].concat())))
            } else {
                Check::fail(format!("suggest:{name}"), self.scrub.all(limited([vec![format!("{} error entr(ies)", errors.len())], errors].concat())))
            });
            out.push(match bw_autorig::learned::intake(&scene, Some(SUGGEST_MESH), &a.json, &Default::default(), &Default::default()) {
                Ok(p) => Check::pass(format!("intake:{name}"), vec![format!("accepted: {} ({:.0}% measured)", p.label, p.confidence * 100.0)]),
                Err(e) => Check::fail(format!("intake:{name}"), vec![self.scrub.one(&format!("the intake refuses the suggestion: {e}"))]),
            });
            out.push(self.suggest_golden(s, &name, &a));
            out.push(match self.suggest(&scene, &opts, false) {
                Run::Done(Ok(b)) if b.json == a.json && b.report == a.report => Check::pass(format!("determinism:{name}"), vec!["two runs are identical".into()]),
                Run::Done(Ok(b)) => {
                    let mut d = Vec::new();
                    if b.json != a.json {
                        d.push("two runs gave different suggestions".to_string());
                    }
                    if b.report != a.report {
                        d.push("two runs gave different reports".into());
                    }
                    Check::fail(format!("determinism:{name}"), d)
                }
                other => self.outcome_fail(format!("determinism:{name}"), other),
            });
        }
        let opts = self.sample_options(&samples[0], dir).unwrap_or_default();
        out.push(match self.suggest(&scene, &opts, true) {
            Run::Done(Err(HostError::Cancelled)) => Check::pass("cancel.suggest", vec!["a pre-set cancel flag ends the suggestion as cancelled".into()]),
            Run::Done(Ok(_)) => Check::fail("cancel.suggest", vec!["the suggestion succeeded although the cancel flag was set".into()]),
            other => self.outcome_fail("cancel.suggest".into(), other),
        });
    }

    fn suggest(&self, scene: &IrScene, options: &str, pre_cancelled: bool) -> Run<bw_plugin_host::SuggestOutcome> {
        self.guarded(pre_cancelled, |op| self.reg.suggest(scene, SUGGEST_MESH, OpOptions { options_json: Some(options.to_string()), ..op }))
    }

    /// A sample's options with its relative file options made absolute.
    fn sample_options(&self, sample: &Path, dir: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(sample).map_err(|e| format!("cannot read the sample: {e}"))?;
        let mut v: Value = serde_json::from_str(&text).map_err(|e| format!("the sample options are not JSON: {e}"))?;
        let Some(map) = v.as_object_mut() else { return Err("the sample options are not a JSON object".into()) };
        for key in self.m.suggester.as_ref().map(|s| s.path_options.as_slice()).unwrap_or_default() {
            if let Some(Value::String(p)) = map.get_mut(key.as_str())
                && !p.is_empty()
                && Path::new(p.as_str()).is_relative()
            {
                *p = dir.join(&*p).display().to_string();
            }
        }
        Ok(v.to_string())
    }

    fn suggest_golden(&self, sample: &Path, name: &str, a: &bw_plugin_host::SuggestOutcome) -> Check {
        let id = format!("golden:{name}");
        let path = sample.with_file_name(format!("{name}.expected.json"));
        let suggestion = serde_json::from_str::<Value>(&a.json).unwrap_or_else(|_| Value::String(a.json.clone()));
        let doc = json!({ "format": GOLDEN_FORMAT, "suggestion": suggestion, "report": codes(&a.report) });
        if self.opts.bless {
            let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
            text.push('\n');
            return match std::fs::write(&path, text) {
                Ok(()) => Check::pass(id, vec![format!("blessed <samples>/{name}.expected.json")]),
                Err(e) => Check::fail(id, vec![format!("cannot write the golden: {e}")]),
            };
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Check::fail(id, vec![format!("no golden <samples>/{name}.expected.json; run with BW_BLESS=1 to create it")]);
        };
        match serde_json::from_str::<Value>(&text) {
            Err(e) => Check::fail(id, vec![format!("the golden is not JSON: {e}")]),
            Ok(want) if want == doc => Check::pass(id, vec![format!("matches <samples>/{name}.expected.json")]),
            Ok(want) => {
                let mut d = vec![format!("differs from <samples>/{name}.expected.json (BW_BLESS=1 rewrites it)")];
                if want.get("suggestion") != doc.get("suggestion") {
                    d.push("the suggestion differs".into());
                }
                if want.get("report") != doc.get("report") {
                    d.push(format!("report codes differ: expected {}, got {}", want.get("report").unwrap_or(&Value::Null), doc["report"]));
                }
                if want.get("format") != doc.get("format") {
                    d.push(format!("the golden's format is not '{GOLDEN_FORMAT}'"));
                }
                Check::fail(id, d)
            }
        }
    }

    // ------------------------------------------------------------ cancel

    fn cancel_import(&self, sample: &Path) -> Check {
        match self.guarded(true, |op| self.reg.import(sample, op)) {
            Run::Done(Err(HostError::Cancelled)) => Check::pass("cancel.import", vec!["a pre-set cancel flag ends the import as cancelled".into()]),
            Run::Done(Ok(_)) => Check::fail("cancel.import", vec!["the import succeeded although the cancel flag was set".into()]),
            other => self.outcome_fail("cancel.import".into(), other),
        }
    }

    fn cancel_export(&self, scene: &IrScene) -> Check {
        let out = self.work.join(format!("cancel.{}", self.export_ext()));
        match self.guarded(true, |op| self.reg.export(scene, &out, op)) {
            Run::Done(Err(HostError::Cancelled)) => Check::pass("cancel.export", vec!["a pre-set cancel flag ends the export as cancelled".into()]),
            Run::Done(Err(HostError::ExportBlocked { .. })) => Check::skip("cancel.export", "the pre-flight blocks exporting the first sample"),
            Run::Done(Ok(_)) => Check::fail("cancel.export", vec!["the export succeeded although the cancel flag was set".into()]),
            other => self.outcome_fail("cancel.export".into(), other),
        }
    }

    // ------------------------------------------------------------ templates

    fn template_checks(&self, pkg: &Path, out: &mut Vec<Check>) {
        let dir = pkg.join("templates");
        let lr = match bw_templates::load_dir(&dir) {
            Ok(r) => r,
            Err(e) => {
                out.push(Check::fail("templates", vec![format!("cannot read <pkg>/templates: {e}")]));
                return;
            }
        };
        let file_of = |label: &str| Path::new(label).file_name().map_or_else(|| label.to_string(), |n| n.to_string_lossy().into_owned());
        let total = lr.templates.len() + lr.errors.len();
        if total == 0 {
            out.push(Check::fail("templates", vec!["<pkg>/templates holds no *.toml template".into()]));
            return;
        }
        out.push(Check::pass("templates", vec![format!("{} template file(s), {} loaded", total, lr.templates.len())]));
        // `load_dir` decides (errors, duplicate ids); each loaded file is
        // parsed again on its own to tie its template to the file name.
        let mut rows: Vec<(String, Check)> = Vec::new();
        for e in &lr.errors {
            let f = file_of(&e.file);
            rows.push((f.clone(), Check::fail(format!("templates:{f}"), vec![self.scrub.one(&e.error.to_string())])));
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))).collect())
            .unwrap_or_default();
        files.sort();
        for p in files {
            let f = file_of(&p.display().to_string());
            if rows.iter().any(|(r, _)| *r == f) {
                continue;
            }
            let parsed = std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| bw_templates::Template::parse(&t, &f).map_err(|e| e.to_string()));
            let check = match parsed {
                Ok(t) if lr.find(&t.id).is_some() => self.template_one(&f, &t),
                Ok(t) => Check::fail(format!("templates:{f}"), vec![format!("'{}' was not loaded by the template library", t.id)]),
                Err(e) => Check::fail(format!("templates:{f}"), vec![self.scrub.one(&e)]),
            };
            rows.push((f, check));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        out.extend(rows.into_iter().map(|(_, c)| c));
    }

    fn template_one(&self, file: &str, t: &bw_templates::Template) -> Check {
        let id = format!("templates:{file}");
        let target = bw_templates::Target::NewSkeleton { name: "Rig".into() };
        let g = match std::panic::catch_unwind(|| bw_templates::generate(&IrScene::default(), t, &bw_templates::ParamValues::new(), &bw_templates::LandmarkPositions::new(), target)) {
            Ok(Ok(g)) => g,
            Ok(Err(e)) => return Check::fail(id, vec![format!("'{}' does not generate with default parameters: {e}", t.id)]),
            Err(p) => return Check::fail(id, vec![format!("generation panicked: {}", panic_text(p.as_ref()))]),
        };
        let mut scene = IrScene::default();
        if let Err(e) = bw_core::History::new().execute(&mut scene, g.cmd.clone()) {
            return Check::fail(id, vec![format!("the generated command does not apply: {e}")]);
        }
        let errors: Vec<String> = bw_ir::validate(&scene).into_iter().filter(|i| i.level == IssueLevel::Error).map(|i| format!("{}: {}", i.code, i.message)).collect();
        if !errors.is_empty() {
            return Check::fail(id, limited([vec![format!("'{}' generates an invalid scene", t.id)], errors].concat()));
        }
        let skipped: Vec<String> = g.modules.iter().filter_map(|m| m.skipped.as_ref().map(|s| format!("module '{}' skipped: {s}", m.module))).collect();
        let head = format!("'{}' ({}): {} bone(s) from {} module(s)", t.id, t.name, g.created.len(), g.modules.len());
        Check::pass(id, [vec![head], skipped, g.notes.clone()].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_are_seeded() {
        assert_eq!(random_bytes(7, 64), random_bytes(7, 64));
        assert_ne!(random_bytes(7, 64), random_bytes(8, 64));
        assert_eq!(random_bytes(0, 4).len(), 4);
        // Not degenerate.
        let b = random_bytes(1, 4096);
        let distinct: std::collections::BTreeSet<u8> = b.iter().copied().collect();
        assert!(distinct.len() > 200);
    }

    #[test]
    fn scrub_replaces_longest_paths_first() {
        let s = Scrub::new(&[(Path::new("/a/b"), "<pkg>"), (Path::new("/a/b/samples"), "<samples>")]);
        assert_eq!(s.one("x /a/b/samples/f.bvh and /a/b/plugin.toml"), "x <samples>/f.bvh and <pkg>/plugin.toml");
    }

    #[test]
    fn limited_caps_lists() {
        let v: Vec<String> = (0..20).map(|i| i.to_string()).collect();
        let l = limited(v);
        assert_eq!(l.len(), MAX_LISTED + 1);
        assert_eq!(l.last().unwrap(), "... and 8 more");
    }

    #[test]
    fn missing_package_fails_without_panicking() {
        let mut reg = Registry::default();
        let r = run(&mut reg, Path::new("does/not/exist"), &ConformanceOptions::default());
        assert_eq!(r.failures(), ["manifest"]);
        assert!(matches!(r.get("load").unwrap().status, crate::Status::Skip(_)));
        assert_eq!(r.exit_code(), 1);
    }
}
