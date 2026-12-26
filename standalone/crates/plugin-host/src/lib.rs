//! Bonewrite plugin host (spec §9.5–9.9, ADR-0010/0011).
//!
//! Lifecycle per spec §9.8: discover manifest → verify API/permissions →
//! load → register extensions/capabilities → probe (magic bytes first, then
//! extension) → validate options against the plugin schema → execute with
//! progress/cancellation → return scene/output + fidelity report → record
//! adapter provenance in the scene.
//!
//! Built-in formats go through exactly the same path (`register_builtin`);
//! this crate never names a concrete format (spec §9.1).
//!
//! Backends (ADR-0025): plugin code runs behind [`Adapter`]. Native
//! libraries run in-process ([`native`]); their capability gate covers
//! host-mediated I/O only (a native library can still call the OS
//! directly). Other backends (the WASM sandbox, the worker process) plug
//! in through [`PackageLoader`]. Data-only packages (templates, presets)
//! have no code at all.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bw_core::FidelityReport;
use bw_ir::{IrScene, IssueLevel};
use bw_plugin_abi::*;
use serde::{Deserialize, Serialize};

pub mod adapter;
pub mod manifest;
mod native;
pub mod options;
pub mod rig_json;
mod scene_api;
mod services;
pub mod store;

pub use adapter::{Adapter, DATA_KINDS, Done, ExportCall, Failure, ImportCall, OpContext, PackageLoader, SuggestCall, absorb_logs};
pub use manifest::PluginManifest;
pub use services::{Granted, ProgressCallback};

use native::{NativeAdapter, NativeLoader};

#[derive(Debug)]
pub enum HostError {
    Manifest(String),
    Load { path: PathBuf, message: String },
    Abi(String),
    Duplicate(String),
    NoImporter(String),
    NoExporter(String),
    /// v4: the plugin is not registered or has no runnable suggester.
    NoSuggester(String),
    Options(String),
    Io(String),
    /// The plugin returned a negative code. Everything it reported so far
    /// is kept (never silently discarded).
    Plugin { plugin_id: String, code: i32, report: FidelityReport },
    Cancelled,
    /// Pre-flight found errors and `force` was not set.
    ExportBlocked { report: FidelityReport },
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(m) => write!(f, "{m}"),
            Self::Load { path, message } => write!(f, "cannot load plugin {}: {message}", path.display()),
            Self::Abi(m) => write!(f, "plugin ABI error: {m}"),
            Self::Duplicate(id) => write!(f, "plugin '{id}' is already registered"),
            Self::NoImporter(m) => write!(f, "no importer for {m}"),
            Self::NoExporter(m) => write!(f, "no exporter for {m}"),
            Self::NoSuggester(m) => write!(f, "no suggester: {m}"),
            Self::Options(m) => write!(f, "{m}"),
            Self::Io(m) => write!(f, "io: {m}"),
            Self::Plugin { plugin_id, code, report } => {
                write!(f, "plugin '{plugin_id}' failed ({}): ", code_name(*code))?;
                match report.entries.iter().rev().find(|e| e.category == bw_core::Category::Error) {
                    Some(e) => write!(f, "{}: {}", e.code, e.message),
                    None => write!(f, "no details reported"),
                }
            }
            Self::Cancelled => write!(f, "cancelled"),
            Self::ExportBlocked { report } => {
                write!(f, "export blocked by pre-flight errors: ")?;
                let errs: Vec<String> =
                    report.prominent().filter(|e| e.category == bw_core::Category::Error).map(|e| format!("{}: {}", e.code, e.message)).collect();
                write!(f, "{}", errs.join("; "))
            }
        }
    }
}
impl std::error::Error for HostError {}

pub fn code_name(code: i32) -> &'static str {
    match code {
        RIG_OK => "RIG_OK",
        RIG_ERR_INVALID => "RIG_ERR_INVALID",
        RIG_ERR_NOT_FOUND => "RIG_ERR_NOT_FOUND",
        RIG_ERR_IO => "RIG_ERR_IO",
        RIG_ERR_PERMISSION => "RIG_ERR_PERMISSION",
        RIG_ERR_CANCELLED => "RIG_ERR_CANCELLED",
        RIG_ERR_FORMAT => "RIG_ERR_FORMAT",
        RIG_ERR_INTERNAL => "RIG_ERR_INTERNAL",
        RIG_ERR_UNSUPPORTED => "RIG_ERR_UNSUPPORTED",
        _ => "unknown error code",
    }
}

/// User capability approvals per plugin id (spec §9.9, persisted by the app).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trust {
    pub approvals: BTreeMap<String, BTreeSet<String>>,
}

impl Trust {
    pub fn approve(&mut self, plugin_id: &str, capability: &str) {
        self.approvals.entry(plugin_id.to_string()).or_default().insert(capability.to_string());
    }
    pub fn approve_declared(&mut self, m: &PluginManifest) {
        for c in &m.capabilities {
            self.approve(&m.id, c);
        }
    }
    pub fn is_approved(&self, plugin_id: &str, capability: &str) -> bool {
        self.approvals.get(plugin_id).is_some_and(|s| s.contains(capability))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Builtin,
    /// Loaded from a package; the path is the file that holds the code
    /// (native library, `module.wasm`) or, for a data-only package, its
    /// directory.
    Dynamic(PathBuf),
}

pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub origin: Origin,
    pub granted: Granted,
    /// Package directory (None for built-ins). Data kinds read their files
    /// from here (for example `templates/` of a template pack).
    pub package: Option<PathBuf>,
    /// Non-fatal registration notes (unknown manifest keys, unapproved
    /// capabilities) — surfaced in the plugin manager.
    pub notes: Vec<String>,
    /// None for a data-only package.
    adapter: Option<Box<dyn Adapter>>,
}

impl LoadedPlugin {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }
    pub fn adapter(&self) -> String {
        format!("{}@{}", self.manifest.id, self.manifest.version)
    }
    /// "native", "wasm", "worker", ... or "data" for a data-only package.
    pub fn backend(&self) -> &'static str {
        self.adapter.as_ref().map_or("data", |a| a.backend())
    }
    pub fn has_importer(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.has_importer())
    }
    pub fn has_exporter(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.has_exporter())
    }
    pub fn import_schema(&self) -> Option<String> {
        self.adapter.as_ref().and_then(|a| a.import_schema())
    }
    pub fn export_schema(&self) -> Option<String> {
        self.adapter.as_ref().and_then(|a| a.export_schema())
    }
    /// v4: a suggester that [`Registry::suggest`] can run.
    pub fn has_suggester(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.has_suggester())
    }
    pub fn suggest_schema(&self) -> Option<String> {
        self.adapter.as_ref().and_then(|a| a.suggest_schema())
    }
    /// True when the manifest declares `kind` (e.g. "template_pack").
    pub fn has_kind(&self, kind: &str) -> bool {
        manifest::kind_bit(kind).is_some_and(|b| self.manifest.kind_mask() & b != 0)
    }
}

/// Per-operation options.
#[derive(Default)]
pub struct OpOptions {
    /// Force a specific plugin instead of probing.
    pub plugin_id: Option<String>,
    pub options_json: Option<String>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<ProgressCallback>,
    /// Export even when the pre-flight report contains errors.
    pub force: bool,
}

#[derive(Debug)]
pub struct ImportOutcome {
    pub scene: IrScene,
    pub report: FidelityReport,
    pub logs: Vec<(i32, String)>,
    pub plugin_id: String,
}

#[derive(Debug)]
pub struct ExportOutcome {
    pub report: FidelityReport,
    pub logs: Vec<(i32, String)>,
    pub plugin_id: String,
}

/// A suggester's result (ADR-0066 slice 2): `json` is its
/// `bonewrite.suggestion/1` text for the autorig intake, the only parser.
#[derive(Debug)]
pub struct SuggestOutcome {
    pub json: String,
    pub report: FidelityReport,
    pub logs: Vec<(i32, String)>,
    pub plugin_id: String,
}

pub struct Registry {
    plugins: Vec<LoadedPlugin>,
    trust: Trust,
    /// Package loaders tried in order before the native one.
    loaders: Vec<Box<dyn PackageLoader>>,
    /// Whether the native loader may load a v4 suggester into this
    /// process. Only `bonewrite-worker` and the conformance suite set it.
    in_process_suggesters: bool,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new(Trust::default())
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        // Shut down in reverse registration order (each adapter's Drop
        // shuts its plugin down before unloading the library).
        while let Some(p) = self.plugins.pop() {
            drop(p);
        }
    }
}

/// Strip the Windows verbatim prefix for paths handed to plugins/users.
pub(crate) fn display_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn failure(plugin_id: &str, f: Failure) -> HostError {
    match f {
        Failure::Cancelled => HostError::Cancelled,
        Failure::Plugin { code, report } => HostError::Plugin { plugin_id: plugin_id.to_string(), code, report },
        Failure::Blocked { report } => HostError::ExportBlocked { report },
    }
}

impl Registry {
    pub fn new(trust: Trust) -> Self {
        Self { plugins: Vec::new(), trust, loaders: Vec::new(), in_process_suggesters: false }
    }

    /// Let the native loader load v4 suggesters into this process. Editor
    /// processes never call this: there a suggester package loads only
    /// through the worker loader (ADR-0029, ADR-0066 slice 2). The worker
    /// itself and the conformance suite (which runs any plugin in-process)
    /// do.
    pub fn allow_in_process_suggesters(&mut self) {
        self.in_process_suggesters = true;
    }

    pub fn plugins(&self) -> &[LoadedPlugin] {
        &self.plugins
    }
    pub fn get(&self, id: &str) -> Option<&LoadedPlugin> {
        self.plugins.iter().find(|p| p.manifest.id == id)
    }
    pub fn trust(&self) -> &Trust {
        &self.trust
    }
    /// Replace the user's approvals. Grants of plugins that are already
    /// registered change on their next load ([`Registry::reload`]).
    pub fn set_trust(&mut self, trust: Trust) {
        self.trust = trust;
    }

    /// Add a loader for another package format (WASM, worker process ...).
    /// Loaders are tried in the order added, before the native loader.
    pub fn add_loader(&mut self, loader: Box<dyn PackageLoader>) {
        self.loaders.push(loader);
    }

    /// Register a statically linked plugin. Built-ins are trusted with the
    /// capabilities they declare.
    pub fn register_builtin(&mut self, entry: PluginEntry) -> Result<&LoadedPlugin, HostError> {
        self.register_static(entry, true)
    }

    /// Register a statically linked plugin; `trusted` auto-approves its
    /// declared capabilities, otherwise the user's `Trust` decides.
    pub fn register_static(&mut self, entry: PluginEntry, trusted: bool) -> Result<&LoadedPlugin, HostError> {
        let manifest = PluginManifest::parse(entry.manifest_toml).map_err(|e| HostError::Manifest(e.to_string()))?;
        self.check_new(&manifest)?;
        if trusted {
            self.trust.approve_declared(&manifest);
        }
        let adapter = NativeAdapter::new(&manifest, entry.into(), None)?;
        Ok(self.register_adapter(manifest, Origin::Builtin, None, Some(Box::new(adapter))))
    }

    fn check_new(&self, manifest: &PluginManifest) -> Result<(), HostError> {
        if self.get(&manifest.id).is_some() {
            return Err(HostError::Duplicate(manifest.id.clone()));
        }
        let major = manifest.api_version.major().unwrap_or(0);
        if !api_version_supported(major) {
            return Err(HostError::Abi(format!("{} manifest api_version {major}, host supports {RIG_API_VERSION_MIN} to {RIG_API_VERSION}", manifest.id)));
        }
        Ok(())
    }

    /// Load a plugin package directory (spec §9.5 layout): a native
    /// library, any format an added loader accepts, or — for data kinds
    /// only — no code at all.
    pub fn load_package(&mut self, pkg: &Path) -> Result<&LoadedPlugin, HostError> {
        let load_err = |message: String| HostError::Load { path: pkg.to_path_buf(), message };
        let text = std::fs::read_to_string(pkg.join("plugin.toml")).map_err(|e| load_err(format!("plugin.toml: {e}")))?;
        let manifest = PluginManifest::parse(&text).map_err(|e| HostError::Manifest(format!("{}: {e}", pkg.display())))?;
        self.check_new(&manifest)?;
        let data_mask = DATA_KINDS.iter().filter_map(|k| manifest::kind_bit(k)).fold(0, |a, b| a | b);
        let package = Some(pkg.to_path_buf());
        if manifest.kind_mask() & !data_mask == 0 {
            return Ok(self.register_adapter(manifest, Origin::Dynamic(pkg.to_path_buf()), package, None));
        }
        let native = NativeLoader;
        let loader = self.loaders.iter().map(|l| l.as_ref()).chain(std::iter::once(&native as &dyn PackageLoader)).find(|l| l.accepts(pkg, &manifest));
        let Some(loader) = loader else {
            return Err(load_err(format!("no code for this platform: expected bin/{}/ or a format another loader understands", manifest::platform_dir())));
        };
        if loader.name() == "native" && manifest.runs_suggester() && !self.in_process_suggesters {
            return Err(load_err(format!(
                "{} is a suggester; suggesters run only in bonewrite-worker, never in the editor process, and the worker is not available (or isolation is off)",
                manifest.id
            )));
        }
        let adapter = loader.load(pkg, &manifest)?;
        let code = match loader.name() {
            // A worker runs the same library in another process.
            "native" | "worker" => manifest::locate_library(pkg, &manifest).unwrap_or_else(|_| pkg.to_path_buf()),
            _ => pkg.to_path_buf(),
        };
        Ok(self.register_adapter(manifest, Origin::Dynamic(code), package, Some(adapter)))
    }

    /// Load every package under `dir` (sorted, deterministic). Returns one
    /// result per package; failures do not stop the others.
    pub fn load_dir(&mut self, dir: &Path) -> Vec<(PathBuf, Result<String, HostError>)> {
        self.load_dir_filtered(dir, |_| true)
    }

    /// [`Registry::load_dir`] for the package directories `keep` accepts
    /// (the plugin store uses it to skip disabled plugins).
    pub fn load_dir_filtered(&mut self, dir: &Path, keep: impl Fn(&Path) -> bool) -> Vec<(PathBuf, Result<String, HostError>)> {
        let mut pkgs: Vec<PathBuf> = match std::fs::read_dir(dir) {
            Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.join("plugin.toml").is_file() && keep(p)).collect(),
            Err(_) => return Vec::new(),
        };
        pkgs.sort();
        pkgs.into_iter()
            .map(|p| {
                let r = self.load_package(&p).map(|lp| lp.manifest.id.clone());
                (p, r)
            })
            .collect()
    }

    /// Unregister a plugin and unload its code, without restarting the
    /// application (spec §9.9). Built-ins can be unloaded too. Returns
    /// false when no plugin has this id.
    pub fn unload(&mut self, id: &str) -> bool {
        match self.plugins.iter().position(|p| p.manifest.id == id) {
            Some(i) => {
                drop(self.plugins.remove(i));
                true
            }
            None => false,
        }
    }

    /// Unload a package plugin and load it again from its directory (for
    /// example after an update or a change of approvals).
    pub fn reload(&mut self, id: &str) -> Result<&LoadedPlugin, HostError> {
        let pkg = self.get(id).and_then(|p| p.package.clone()).ok_or_else(|| HostError::NoImporter(format!("plugin id '{id}' (not a loaded package)")))?;
        self.unload(id);
        self.load_package(&pkg)
    }

    /// Register code run by any backend under `manifest`. The grants come
    /// from the manifest's declarations and the user's approvals.
    pub fn register_adapter(&mut self, manifest: PluginManifest, origin: Origin, package: Option<PathBuf>, adapter: Option<Box<dyn Adapter>>) -> &LoadedPlugin {
        let mut notes: Vec<String> = manifest.unknown_keys().into_iter().map(|k| format!("unknown manifest key '{k}' ignored")).collect();
        let grant = |cap: &str, notes: &mut Vec<String>| {
            let declared = manifest.declares(cap);
            let ok = declared && self.trust.is_approved(&manifest.id, cap);
            if declared && !ok {
                notes.push(format!("capability '{cap}' declared but not approved by the user"));
            }
            ok
        };
        let granted = Granted { read_files: grant("read_files", &mut notes), write_files: grant("write_files", &mut notes) };
        for cap in ["network", "spawn_processes"] {
            if manifest.declares(cap) {
                notes.push(format!("capability '{cap}' is not provided by this host version"));
            }
        }
        if manifest.kind_mask() & RIG_KIND_SUGGESTER != 0 && !manifest.runs_suggester() {
            notes.push(format!(
                "kind 'suggester' needs api_version {RIG_API_V4}; this plugin declares {}, so its suggester is not used",
                manifest.api_version.major().unwrap_or(0)
            ));
        }
        self.plugins.push(LoadedPlugin { manifest, origin, granted, package, notes, adapter });
        self.plugins.last().expect("just pushed")
    }

    // ------------------------------------------------------------ selection

    fn sniff(&self, path: &Path) -> Result<Vec<u8>, HostError> {
        let want = self.plugins.iter().map(|p| p.manifest.sniff_bytes()).max().unwrap_or(manifest::DEFAULT_SNIFF_BYTES as usize);
        let f = std::fs::File::open(path).map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
        let mut head = Vec::with_capacity(want);
        f.take(want as u64).read_to_end(&mut head).map_err(|e| HostError::Io(e.to_string()))?;
        Ok(head)
    }

    /// Pick the importer for a file: content sniffing ranks first, then a
    /// matching extension, then the plugin's probe confidence; ties go to
    /// the earlier registration.
    pub fn select_importer(&self, path: &Path) -> Result<&LoadedPlugin, HostError> {
        let head = self.sniff(path)?;
        let ext = ext_of(path);
        let mut best: Option<(u32, &LoadedPlugin)> = None;
        for p in self.plugins.iter() {
            let Some(a) = p.adapter.as_ref().filter(|a| a.has_importer()) else { continue };
            let n = head.len().min(p.manifest.sniff_bytes());
            let can = a.can_read(&head[..n], &ext);
            let by_ext = p.manifest.imports_ext(&ext);
            if !can && !by_ext {
                continue;
            }
            let probe = a.probe(path, &head[..n]).min(100);
            let rank = (can as u32) * 1000 + (by_ext as u32) * 200 + probe;
            if best.is_none_or(|(r, _)| rank > r) {
                best = Some((rank, p));
            }
        }
        best.map(|(_, p)| p).ok_or_else(|| HostError::NoImporter(format!("'{}' (extension '{ext}')", path.display())))
    }

    pub fn select_exporter(&self, path: &Path) -> Result<&LoadedPlugin, HostError> {
        let ext = ext_of(path);
        self.plugins
            .iter()
            .find(|p| p.has_exporter() && p.manifest.exports_ext(&ext))
            .ok_or_else(|| HostError::NoExporter(format!("extension '{ext}'")))
    }

    fn by_id(&self, id: &str) -> Result<&LoadedPlugin, HostError> {
        self.get(id).ok_or_else(|| HostError::NoImporter(format!("plugin id '{id}' (not registered)")))
    }

    // ------------------------------------------------------------ import

    pub fn import(&self, path: &Path, op: OpOptions) -> Result<ImportOutcome, HostError> {
        let canon = std::fs::canonicalize(path).map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
        if !canon.is_file() {
            return Err(HostError::Io(format!("{} is not a file", path.display())));
        }
        let plugin = match &op.plugin_id {
            Some(id) => self.by_id(id)?,
            None => self.select_importer(&canon)?,
        };
        let adapter = plugin.adapter.as_ref().filter(|a| a.has_importer()).ok_or_else(|| HostError::NoImporter(format!("plugin '{}' has no importer", plugin.id())))?;
        let schema = plugin.import_schema().unwrap_or_default();
        let opts = options::validate_options(&schema, op.options_json.as_deref().unwrap_or("")).map_err(|e| HostError::Options(e.to_string()))?;
        let root = canon.parent().map(Path::to_path_buf).unwrap_or_default();
        let ctx = OpContext { granted: plugin.granted.clone(), read_roots: vec![root], write_roots: vec![], cancel: op.cancel.clone().unwrap_or_default(), progress: op.progress };
        let call = ImportCall { path: &canon, options_json: &opts, report: FidelityReport::new("import", plugin.adapter()), ctx };
        let Done { value: mut scene, mut report, logs } = adapter.import(call).map_err(|f| failure(plugin.id(), f))?;
        let md = &mut scene.source_metadata;
        md.adapter_id = Some(plugin.id().to_string());
        md.adapter_version = Some(plugin.manifest.version.clone());
        md.source_path = Some(display_path(&canon).to_string_lossy().into_owned());
        if md.format.is_none() {
            md.format = Some(ext_of(&canon));
        }
        if let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(&opts) {
            for (k, v) in o {
                md.import_options.entry(k).or_insert(v);
            }
        }
        for issue in bw_ir::validate(&scene) {
            match issue.level {
                IssueLevel::Error => report.error(issue.code, issue.message),
                IssueLevel::Warning => report.warning(issue.code, issue.message),
                IssueLevel::Info => report.read(issue.code, issue.message),
            }
        }
        Ok(ImportOutcome { scene, report, logs, plugin_id: plugin.id().to_string() })
    }

    // ------------------------------------------------------------ export

    pub fn export(&self, scene: &IrScene, path: &Path, op: OpOptions) -> Result<ExportOutcome, HostError> {
        let plugin = match &op.plugin_id {
            Some(id) => self.get(id).ok_or_else(|| HostError::NoExporter(format!("plugin id '{id}' (not registered)")))?,
            None => self.select_exporter(path)?,
        };
        let adapter = plugin.adapter.as_ref().filter(|a| a.has_exporter()).ok_or_else(|| HostError::NoExporter(format!("plugin '{}' has no exporter", plugin.id())))?;
        let schema = plugin.export_schema().unwrap_or_default();
        let opts = options::validate_options(&schema, op.options_json.as_deref().unwrap_or("")).map_err(|e| HostError::Options(e.to_string()))?;

        let name = path.file_name().ok_or_else(|| HostError::Io(format!("{} has no file name", path.display())))?;
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let parent = std::fs::canonicalize(parent).map_err(|e| HostError::Io(format!("{}: {e}", parent.display())))?;
        let target = parent.join(name);

        let mut report = FidelityReport::new("export", plugin.adapter());
        preflight_requirements(plugin, scene, &mut report);
        report_unexposed_for(scene, plugin.manifest.api_version.major().unwrap_or(RIG_API_V1), &mut report);
        let ctx = OpContext { granted: plugin.granted.clone(), read_roots: vec![], write_roots: vec![parent], cancel: op.cancel.clone().unwrap_or_default(), progress: op.progress };
        let call = ExportCall { path: &target, options_json: &opts, force: op.force, report, ctx };
        let Done { report, logs, .. } = adapter.export(scene, call).map_err(|f| failure(plugin.id(), f))?;
        Ok(ExportOutcome { report, logs, plugin_id: plugin.id().to_string() })
    }

    // ------------------------------------------------------------ suggest (v4)

    /// The registered plugin `id` and its runnable suggester.
    fn suggester(&self, id: &str) -> Result<(&LoadedPlugin, &dyn Adapter), HostError> {
        let p = self.get(id).ok_or_else(|| HostError::NoSuggester(format!("plugin id '{id}' is not registered (install and approve it first)")))?;
        match p.adapter.as_deref().filter(|a| a.has_suggester()) {
            Some(a) => Ok((p, a)),
            None if p.has_kind("suggester") && !p.manifest.runs_suggester() => Err(HostError::NoSuggester(format!(
                "plugin '{id}' declares api_version {}; suggesters need api_version {RIG_API_V4}",
                p.manifest.api_version.major().unwrap_or(0)
            ))),
            None => Err(HostError::NoSuggester(format!("plugin '{id}' has no suggester"))),
        }
    }

    /// Validate suggest options against the plugin's schema and resolve the
    /// manifest's `path_options`: each named file is canonicalised, its
    /// value replaced by the canonical path (so the worker sees the same
    /// file whatever its working directory) and its directory becomes a
    /// read root. Returns (options JSON, read roots).
    pub fn suggest_inputs(&self, plugin_id: &str, options_json: Option<&str>) -> Result<(String, Vec<PathBuf>), HostError> {
        let (plugin, _) = self.suggester(plugin_id)?;
        let schema = plugin.suggest_schema().unwrap_or_default();
        let opts = options::validate_options(&schema, options_json.unwrap_or("")).map_err(|e| HostError::Options(e.to_string()))?;
        let path_options = plugin.manifest.suggester.as_ref().map(|s| s.path_options.as_slice()).unwrap_or_default();
        if path_options.is_empty() {
            return Ok((opts, vec![]));
        }
        let mut v: serde_json::Value = serde_json::from_str(&opts).map_err(|e| HostError::Options(format!("options: {e}")))?;
        let mut roots: Vec<PathBuf> = Vec::new();
        for key in path_options {
            let Some(slot) = v.get_mut(key.as_str()) else { continue };
            let Some(text) = slot.as_str().filter(|s| !s.is_empty()) else { continue };
            let canon = std::fs::canonicalize(text).map_err(|e| HostError::Io(format!("option '{key}': {text}: {e}")))?;
            if !canon.is_file() {
                return Err(HostError::Io(format!("option '{key}': {text} is not a file")));
            }
            let root = canon.parent().map(Path::to_path_buf).unwrap_or_default();
            *slot = serde_json::Value::String(display_path(&canon).to_string_lossy().into_owned());
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        Ok((v.to_string(), roots))
    }

    /// Run the suggester of `op.plugin_id` (required: suggesters are never
    /// picked by probing) on the mesh with ABI handle `mesh`, returning its
    /// text unchanged. `bonewrite-worker` serves `suggest` with this; the
    /// editor uses [`Registry::suggest`].
    pub fn run_suggester(&self, scene: &IrScene, mesh: i32, op: OpOptions) -> Result<SuggestOutcome, HostError> {
        let id = op.plugin_id.as_deref().ok_or_else(|| HostError::NoSuggester("no plugin id given (choose an installed suggester)".into()))?;
        let (plugin, adapter) = self.suggester(id)?;
        if usize::try_from(mesh).map_or(true, |m| m >= scene.meshes.len()) {
            return Err(HostError::Options(format!("mesh handle {mesh} is out of range (the scene has {} mesh(es))", scene.meshes.len())));
        }
        let (opts, read_roots) = self.suggest_inputs(id, op.options_json.as_deref())?;
        let ctx = OpContext { granted: plugin.granted.clone(), read_roots, write_roots: vec![], cancel: op.cancel.clone().unwrap_or_default(), progress: op.progress };
        let call = SuggestCall { mesh, options_json: &opts, report: FidelityReport::new("suggest", plugin.adapter()), ctx };
        let Done { value, report, logs } = adapter.suggest(scene, call).map_err(|f| failure(plugin.id(), f))?;
        Ok(SuggestOutcome { json: value, report, logs, plugin_id: plugin.id().to_string() })
    }

    /// Run a suggester on the IR mesh `mesh` and return text ready for the
    /// autorig intake: the plugin answers in ABI terms, so its `"mesh"`
    /// handle is mapped to the IR mesh id here ([`map_suggestion_mesh`]).
    /// Nothing else in the document is touched.
    pub fn suggest(&self, scene: &IrScene, mesh: bw_ir::MeshId, op: OpOptions) -> Result<SuggestOutcome, HostError> {
        let handle = scene.meshes.iter().position(|m| m.id == mesh).ok_or_else(|| HostError::Options(format!("no mesh has id {mesh}")))?;
        let plugin_id = op.plugin_id.clone().unwrap_or_default();
        let mut o = self.run_suggester(scene, i32::try_from(handle).map_err(|_| HostError::Options("too many meshes".into()))?, op)?;
        match map_suggestion_mesh(&o.json, scene, handle, &mut o.report) {
            Some(json) => o.json = json,
            None => return Err(HostError::Plugin { plugin_id, code: RIG_ERR_INVALID, report: o.report }),
        }
        Ok(o)
    }
}

/// Map a suggester's `"mesh"` from ABI terms to IR terms: a number is a
/// mesh handle (index into `scene.meshes`) and becomes that mesh's id; no
/// `"mesh"` (or null) means the mesh asked for (`handle`); a name is kept.
/// Text that is not a JSON object is returned unchanged for the intake to
/// reject with its own JSON paths. A handle out of range is an error entry
/// in `report` (`SUGGESTION_MESH_INVALID`) and `None`, never guessed.
/// `handle` must be a mesh of `scene`.
pub fn map_suggestion_mesh(json: &str, scene: &IrScene, handle: usize, report: &mut FidelityReport) -> Option<String> {
    let Ok(serde_json::Value::Object(mut doc)) = serde_json::from_str::<serde_json::Value>(json) else { return Some(json.to_string()) };
    let id_of = |h: usize| scene.meshes.get(h).map(|m| m.id);
    match doc.get("mesh") {
        None | Some(serde_json::Value::Null) => {
            let id = id_of(handle)?;
            report.converted("SUGGESTION_MESH_SET", format!("the suggestion names no mesh; it is used for the selected mesh (id {id})"));
            doc.insert("mesh".into(), id.into());
        }
        Some(serde_json::Value::Number(n)) => match n.as_u64().and_then(|h| usize::try_from(h).ok()).and_then(id_of) {
            Some(id) => {
                doc.insert("mesh".into(), id.into());
            }
            None => {
                report.error("SUGGESTION_MESH_INVALID", format!("the suggestion's mesh handle {n} is not one of the scene's {} mesh(es)", scene.meshes.len()));
                return None;
            }
        },
        // A name, or a value the intake rejects with its JSON path.
        Some(_) => return Some(json.to_string()),
    }
    Some(serde_json::Value::Object(doc).to_string())
}

/// [`report_unexposed_for`] a v1 exporter.
pub fn report_unexposed(scene: &IrScene, report: &mut FidelityReport) {
    report_unexposed_for(scene, RIG_API_V1, report);
}

/// Native data the C ABI of `api_version` does not carry to exporters
/// (ADR-0018, ADR-0049, ADR-0053): reported as dropped so export never
/// loses data silently. The native project keeps all of it. v2 carries
/// images, texture slots, material extras and animation clips; v3 also
/// carries the rig data (bone labels, limits, display, envelopes,
/// properties, constraints, attributes, selection sets, symmetry,
/// expressions, rigid attachments). A v2/v3 exporter that cannot write what
/// it receives reports that itself. Node tags, node visibility and stored
/// diagnostics reach no exporter and are reported for every version.
pub fn report_unexposed_for(scene: &IrScene, api_version: u32, report: &mut FidelityReport) {
    let v1 = api_version < RIG_API_V2;
    let rig_visible = api_version >= RIG_API_V3;
    let textured = scene.materials.iter().filter(|m| m.textures().next().is_some()).count();
    let extras = scene
        .materials
        .iter()
        .filter(|m| {
            let d = bw_ir::IrMaterial::default();
            m.emissive_factor != d.emissive_factor
                || m.normal_scale != d.normal_scale
                || m.occlusion_strength != d.occlusion_strength
                || m.alpha_mode != d.alpha_mode
                || m.alpha_cutoff != d.alpha_cutoff
                || m.double_sided
        })
        .count();
    let gated: [(&str, usize, &str); 4] = [
        ("EXPORT_ANIMATIONS_DROPPED", scene.animations.len(), "animation clip(s)"),
        ("EXPORT_IMAGES_DROPPED", scene.images.len(), "texture image(s)"),
        ("EXPORT_TEXTURES_DROPPED", textured, "textured material(s) (texture slots)"),
        ("EXPORT_MATERIAL_EXTRAS_DROPPED", extras, "material(s) with emissive, alpha, double-sided, normal-scale or occlusion settings"),
    ];
    if v1 {
        for (code, n, what) in gated {
            if n > 0 {
                report.dropped(code, format!("{n} {what}: not representable through plugin ABI v1 (the exporter is a v1 plugin)"));
            }
        }
    }
    let bones = || scene.skeletons.iter().flat_map(|s| s.bones.iter());
    let count = |f: &dyn Fn(&bw_ir::IrBone) -> bool| bones().filter(|b| f(b)).count();
    let rig = &scene.rig;
    let nodes = |f: &dyn Fn(&bw_ir::IrNode) -> bool| scene.nodes.iter().filter(|n| f(n)).count();
    // (code, count, what, carried by the v3 rig data JSON)
    let items: [(&str, usize, &str, bool); 17] = [
        ("EXPORT_EXPRESSIONS_DROPPED", rig.expressions.len(), "expression(s) (blend-shape and bone-pose sets; keep the native project or bake them in the target tool)", true),
        ("EXPORT_NODE_TAGS_DROPPED", nodes(&|n| !n.tags.is_empty()), "node(s) with tags", false),
        ("EXPORT_NODE_VISIBILITY_DROPPED", nodes(&|n| !n.visible), "hidden node(s) (they export visible)", false),
        ("EXPORT_BONE_ENVELOPES_DROPPED", count(&|b| b.envelope.is_some()), "bone envelope(s)", true),
        ("EXPORT_RIGID_ATTACHMENTS_DROPPED", rig.rigid.len(), "rigid attachment(s)", true),
        ("EXPORT_SYMMETRY_DROPPED", usize::from(rig.symmetry != bw_ir::SymmetrySettings::default()), "custom symmetry setting", true),
        ("EXPORT_DIAGNOSTICS_DROPPED", scene.diagnostics.len(), "stored diagnostic(s)", false),
        ("EXPORT_CONSTRAINTS_DROPPED", rig.constraints.len(), "constraint(s) (bake the pose in the target tool, or keep the native project)", true),
        ("EXPORT_OPAQUE_CONSTRAINTS_DROPPED", rig.opaque_constraints.len(), "opaque constraint record(s)", true),
        ("EXPORT_ATTRIBUTES_DROPPED", rig.attributes.len(), "rig attribute(s)", true),
        ("EXPORT_SELECTION_SETS_DROPPED", rig.selection_sets.len(), "selection set(s)", true),
        ("EXPORT_BONE_SIDE_DROPPED", count(&|b| b.side != bw_ir::BoneSide::None), "bone side label(s)", true),
        ("EXPORT_BONE_TAGS_DROPPED", count(&|b| !b.semantic_tags.is_empty() || !b.standard_map.is_empty()), "bone(s) with semantic tags or standard mappings", true),
        ("EXPORT_BONE_LIMITS_DROPPED", count(&|b| b.limits.is_some()), "bone joint limit(s)", true),
        ("EXPORT_BONE_PARTNERS_DROPPED", count(&|b| b.symmetry_partner.is_some()), "bone symmetry partner link(s)", true),
        ("EXPORT_BONE_DISPLAY_DROPPED", count(&|b| b.display != bw_ir::BoneDisplay::default()), "bone display setting(s) (control shapes, colours, collections)", true),
        ("EXPORT_BONE_PROPERTIES_DROPPED", count(&|b| !b.extensions.is_empty()), "bone(s) with plugin properties", true),
    ];
    for (code, n, what, rig_data) in items {
        if n > 0 && !(rig_data && rig_visible) {
            report.dropped(code, format!("{n} {what}: not representable through the plugin ABI (v{api_version})"));
        }
    }
    if rig_visible {
        // References the host cannot express in ABI terms never reach the
        // exporter, so the host reports them.
        rig_json::report_unresolved(scene, report);
    }
}

fn preflight_requirements(plugin: &LoadedPlugin, scene: &IrScene, report: &mut FidelityReport) {
    let Some(x) = &plugin.manifest.exporter else { return };
    for r in &x.requires {
        let ok = match r.as_str() {
            "mesh" => !scene.meshes.is_empty(),
            "skeleton" => !scene.skeletons.is_empty(),
            "skin" => scene.meshes.iter().any(|m| m.skin.is_some()),
            "materials" => !scene.materials.is_empty(),
            "morph_targets" => scene.meshes.iter().any(|m| !m.blend_shapes.is_empty()),
            _ => true,
        };
        if !ok {
            report.error("EXPORT_REQUIREMENT", format!("{} requires {r}, but the scene has none", plugin.id()));
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_v2;
#[cfg(test)]
mod tests_v3;
#[cfg(test)]
mod tests_v4;
