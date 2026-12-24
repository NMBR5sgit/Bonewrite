//! Plugin store (spec §9.9, ADR-0026): install, update, uninstall,
//! enable/disable, rollback and capability approvals for package plugins,
//! all without restarting the application, plus the deterministic
//! `.rigplugin` bundle writer ([`pack`]).
//!
//! Layout under the plugins root (the directory the app already scans):
//!
//! ```text
//! <root>/<plugin id>/                  active package (spec §9.5 layout)
//! <root>/.store/state.json             disabled ids, approvals, history
//! <root>/.store/versions/<id>/<ver>/   archived versions (rollback)
//! <root>/.store/staging/               extraction/copy area (transient)
//! ```
//!
//! `.store` has no `plugin.toml`, so [`Registry::load_dir`] never treats it
//! as a package. Every mutating operation validates the incoming package
//! completely in `staging/` before the active directory is touched, and a
//! package that fails to load after an update is rolled back automatically.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::PluginManifest;
use crate::{HostError, Origin, Registry, Trust};

mod package;
#[cfg(test)]
mod tests;

pub use package::{Backend, PackageContents};

/// Store metadata directory inside the plugins root.
pub const STORE_DIR: &str = ".store";
pub const STATE_FILE: &str = "state.json";
/// `format` value of `state.json`.
pub const STATE_FORMAT: &str = "bonewrite.plugin-store";
pub const STATE_FORMAT_VERSION: u32 = 1;

/// Size limits applied to every package listing, copy and extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_total_bytes: u64,
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_total_bytes: 1 << 30, max_entries: 10_000 }
    }
}

#[derive(Debug)]
pub enum StoreError {
    /// The package (or a request about it) is invalid; nothing was changed.
    Invalid(String),
    Io { path: PathBuf, message: String },
    /// The id is taken by something the store does not manage (a built-in,
    /// a package loaded from another directory) or the request contradicts
    /// the current state.
    Conflict(String),
    NotInstalled(String),
    /// Rollback has no archived version to go to.
    NoArchive(String),
    /// The plugin did not load; `recovery` says what the store did about it.
    LoadFailed { id: String, message: String, recovery: String },
    /// `state.json` is unreadable or written by a newer store format.
    State(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid plugin package: {m}"),
            Self::Io { path, message } => write!(f, "i/o error at {}: {message}", path.display()),
            Self::Conflict(m) => write!(f, "conflict: {m}"),
            Self::NotInstalled(id) => write!(f, "plugin '{id}' is not installed"),
            Self::NoArchive(m) => write!(f, "cannot roll back: {m}"),
            Self::LoadFailed { id, message, recovery } => write!(f, "plugin '{id}' failed to load: {message}; {recovery}"),
            Self::State(m) => write!(f, "plugin store state: {m}"),
        }
    }
}
impl std::error::Error for StoreError {}

pub(crate) fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> StoreError + '_ {
    move |e| StoreError::Io { path: path.to_path_buf(), message: e.to_string() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Install,
    Update,
    Uninstall,
    Rollback,
    Enable,
    Disable,
    Approve,
    Revoke,
}

/// One store operation. `seq` increases by one per entry (no clock time,
/// so the state is deterministic).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub seq: u64,
    pub action: Action,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `state.json`. Unknown top-level keys are kept and written back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreState {
    pub format: String,
    pub format_version: u32,
    #[serde(default)]
    pub disabled: BTreeSet<String>,
    /// Capability approvals of store-managed plugins.
    #[serde(default)]
    pub trust: Trust,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for StoreState {
    fn default() -> Self {
        Self {
            format: STATE_FORMAT.into(),
            format_version: STATE_FORMAT_VERSION,
            disabled: BTreeSet::new(),
            trust: Trust::default(),
            history: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// What [`PluginStore::inspect`] found; nothing was changed.
#[derive(Debug, Clone)]
pub struct InstallPreview {
    pub manifest: PluginManifest,
    pub capabilities: Vec<String>,
    pub kinds: Vec<String>,
    /// How this host would run it.
    pub backend: Backend,
    pub contents: PackageContents,
    /// Version currently installed under this id (update vs fresh install).
    pub installed_version: Option<String>,
    pub archived_versions: Vec<String>,
    /// Package files (relative path, size), sorted.
    pub files: Vec<(String, u64)>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub id: String,
    pub version: String,
    /// Set for an update: the version that was archived.
    pub previous_version: Option<String>,
    pub backend: Backend,
    /// Capabilities granted after the install.
    pub approved: Vec<String>,
    /// Declared but not approved.
    pub unapproved: Vec<String>,
    /// False when the plugin is disabled (it is installed but not loaded).
    pub loaded: bool,
    pub notes: Vec<String>,
}

/// Result of uninstall, enable, disable, rollback and approval changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreChange {
    pub id: String,
    pub action: Action,
    /// Active version afterwards (for uninstall: the version archived).
    pub version: Option<String>,
    pub previous_version: Option<String>,
    /// Whether the plugin is loaded in the registry afterwards.
    pub loaded: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreEntry {
    pub id: String,
    pub name: Option<String>,
    /// Active version (None when only archived versions exist).
    pub version: Option<String>,
    pub installed: bool,
    pub enabled: bool,
    /// Archived versions, oldest first.
    pub archived: Vec<String>,
    /// Active package directory.
    pub path: Option<PathBuf>,
    pub capabilities: Vec<String>,
    pub approved: Vec<String>,
    /// The active package's manifest could not be read.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackReport {
    pub id: String,
    pub version: String,
    pub out: PathBuf,
    /// Packed files (relative path, size), in archive order.
    pub files: Vec<(String, u64)>,
    pub contents: PackageContents,
    /// Hidden entries left out (`.git/`, `.store/`, ...).
    pub skipped: Vec<String>,
    pub archive_bytes: u64,
}

/// Order versions by dot-separated parts: numeric parts numerically,
/// others (and mixed pairs) as strings; a shorter equal prefix sorts first.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.split('.'), b.split('.'));
    loop {
        match (x.next(), y.next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    _ => p.cmp(q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

/// Versions become directory names under `.store/versions/<id>/`.
fn check_version(v: &str) -> Result<(), StoreError> {
    let ok = !v.is_empty() && v.len() <= 64 && !v.starts_with('.') && !v.contains("..") && v.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    if ok { Ok(()) } else { Err(StoreError::Invalid(format!("version '{v}' must be 1-64 characters of [A-Za-z0-9._+-] (it names the archive directory)"))) }
}

fn parse_manifest(text: &str, what: &str) -> Result<PluginManifest, StoreError> {
    let m = PluginManifest::parse(text).map_err(|e| StoreError::Invalid(format!("{what}: {e}")))?;
    let major = m.api_version.major().unwrap_or(0);
    if !bw_plugin_abi::api_version_supported(major) {
        return Err(StoreError::Invalid(format!(
            "{} needs plugin API {major}, this host supports {} to {}",
            m.id,
            bw_plugin_abi::RIG_API_VERSION_MIN,
            bw_plugin_abi::RIG_API_VERSION
        )));
    }
    check_version(&m.version)?;
    Ok(m)
}

fn read_manifest(dir: &Path) -> Result<PluginManifest, StoreError> {
    let p = dir.join(package::MANIFEST_FILE);
    let text = std::fs::read_to_string(&p).map_err(io_err(&p))?;
    parse_manifest(&text, &p.display().to_string())
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn rename(from: &Path, to: &Path) -> Result<(), StoreError> {
    std::fs::rename(from, to).map_err(|e| StoreError::Io { path: from.to_path_buf(), message: format!("cannot move to {}: {e}", to.display()) })
}

/// A staging directory removed on drop (every exit path).
struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

enum Source {
    Dir,
    Zip,
}

/// What [`PluginStore::swap_in`] did.
struct Swapped {
    previous: Option<String>,
    loaded: bool,
    notes: Vec<String>,
}

pub struct PluginStore {
    root: PathBuf,
    state: StoreState,
    limits: Limits,
}

impl PluginStore {
    /// Open the store over `root` (nothing is created until a change is
    /// made). Refuses a `state.json` it cannot read or that a newer store
    /// format wrote, rather than overwriting it.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        let path = root.join(STORE_DIR).join(STATE_FILE);
        let state = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let s: StoreState = serde_json::from_str(&text).map_err(|e| StoreError::State(format!("{}: {e}", path.display())))?;
                if s.format != STATE_FORMAT {
                    return Err(StoreError::State(format!("{}: format '{}' is not {STATE_FORMAT}", path.display(), s.format)));
                }
                if s.format_version > STATE_FORMAT_VERSION {
                    return Err(StoreError::State(format!(
                        "{}: format_version {} is newer than this host's {STATE_FORMAT_VERSION}; refusing to change it",
                        path.display(),
                        s.format_version
                    )));
                }
                s
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoreState::default(),
            Err(e) => return Err(io_err(&path)(e)),
        };
        Ok(Self { root, state, limits: Limits::default() })
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn state(&self) -> &StoreState {
        &self.state
    }
    /// Approvals of store-managed plugins.
    pub fn trust(&self) -> &Trust {
        &self.state.trust
    }
    pub fn is_enabled(&self, id: &str) -> bool {
        !self.state.disabled.contains(id)
    }
    /// Active package directory of `id` (whether or not it exists).
    pub fn active_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }
    fn store_dir(&self) -> PathBuf {
        self.root.join(STORE_DIR)
    }
    fn versions_dir(&self, id: &str) -> PathBuf {
        self.store_dir().join("versions").join(id)
    }
    fn staging_root(&self) -> PathBuf {
        self.store_dir().join("staging")
    }

    /// A fresh, not yet existing path under `staging/`.
    fn unique_staging(&self, tag: &str) -> Result<PathBuf, StoreError> {
        let root = self.staging_root();
        std::fs::create_dir_all(&root).map_err(io_err(&root))?;
        let mut n = 0u32;
        loop {
            let p = root.join(format!("{tag}-{n}"));
            if !p.exists() {
                return Ok(p);
            }
            n += 1;
        }
    }

    /// Write `state.json` (temp file + rename).
    fn save(&self) -> Result<(), StoreError> {
        let dir = self.store_dir();
        std::fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = dir.join(STATE_FILE);
        let tmp = dir.join(format!("{STATE_FILE}.tmp"));
        let text = serde_json::to_string_pretty(&self.state).map_err(|e| StoreError::State(e.to_string()))?;
        std::fs::write(&tmp, format!("{text}\n")).map_err(io_err(&tmp))?;
        std::fs::rename(&tmp, &path).map_err(io_err(&path))
    }

    fn record(&mut self, action: Action, id: &str, version: Option<String>, previous_version: Option<String>, detail: Option<String>) {
        let seq = self.state.history.last().map_or(1, |h| h.seq + 1);
        self.state.history.push(HistoryEntry { seq, action, id: id.to_string(), version, previous_version, detail });
    }

    /// Manifest of the active package of `id`.
    pub fn installed(&self, id: &str) -> Option<PluginManifest> {
        let dir = self.active_dir(id);
        if dir.join(package::MANIFEST_FILE).is_file() { read_manifest(&dir).ok() } else { None }
    }

    fn is_installed(&self, id: &str) -> bool {
        self.active_dir(id).join(package::MANIFEST_FILE).is_file()
    }

    /// Archive name of the active package: its version, or a placeholder
    /// when its manifest is unreadable (it is still archived, not deleted).
    fn active_version(&self, id: &str) -> Option<String> {
        if !self.active_dir(id).exists() {
            return None;
        }
        Some(self.installed(id).map(|m| m.version).unwrap_or_else(|| format!("unreadable-{}", self.state.history.len() + 1)))
    }

    /// Archived versions of `id`, oldest first.
    pub fn versions(&self, id: &str) -> Vec<String> {
        let mut v: Vec<String> = match std::fs::read_dir(self.versions_dir(id)) {
            Ok(rd) => rd.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()).filter_map(|e| e.file_name().into_string().ok()).collect(),
            Err(_) => Vec::new(),
        };
        v.sort_by(|a, b| compare_versions(a, b));
        v
    }

    /// Installed and archived plugins, sorted by id.
    pub fn list(&self) -> Vec<StoreEntry> {
        let mut ids = BTreeSet::new();
        for dir in [self.root.clone(), self.store_dir().join("versions")] {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    if let Ok(name) = e.file_name().into_string()
                        && !name.starts_with('.')
                        && e.path().is_dir()
                        && (dir != self.root || e.path().join(package::MANIFEST_FILE).is_file())
                    {
                        ids.insert(name);
                    }
                }
            }
        }
        ids.into_iter()
            .map(|id| {
                let dir = self.active_dir(&id);
                let installed = self.is_installed(&id);
                let manifest = installed.then(|| read_manifest(&dir));
                let (name, version, capabilities, error) = match &manifest {
                    Some(Ok(m)) => (Some(m.name.clone()), Some(m.version.clone()), m.capabilities.clone(), None),
                    Some(Err(e)) => (None, None, Vec::new(), Some(e.to_string())),
                    None => (None, None, Vec::new(), None),
                };
                StoreEntry {
                    approved: self.state.trust.approvals.get(&id).map(|s| s.iter().cloned().collect()).unwrap_or_default(),
                    enabled: self.is_enabled(&id),
                    archived: self.versions(&id),
                    path: installed.then_some(dir),
                    id,
                    name,
                    version,
                    installed,
                    capabilities,
                    error,
                }
            })
            .collect()
    }

    fn read_source(&self, source: &Path) -> Result<(package::Listing, Source), StoreError> {
        let meta = std::fs::metadata(source).map_err(io_err(source))?;
        if meta.is_dir() {
            if let (Ok(s), Ok(r)) = (std::fs::canonicalize(source), std::fs::canonicalize(&self.root))
                && s.starts_with(&r)
            {
                return Err(StoreError::Invalid(format!("{} is inside the plugin store; install from a copy elsewhere", source.display())));
            }
            Ok((package::list_dir(source, &self.limits)?, Source::Dir))
        } else {
            Ok((package::list_zip(source, &self.limits)?, Source::Zip))
        }
    }

    fn preview(&self, listing: &package::Listing, source: &Path) -> Result<InstallPreview, StoreError> {
        let manifest = parse_manifest(&listing.manifest_text, &format!("{} ({})", package::MANIFEST_FILE, source.display()))?;
        let backend = package::backend_here(&manifest, &listing.files).map_err(StoreError::Invalid)?;
        let contents = package::contents(&manifest, &listing.files);
        let installed_version = self.installed(&manifest.id).map(|m| m.version);
        let mut notes: Vec<String> = Vec::new();
        if source.is_file() && source.extension().is_none_or(|e| !e.eq_ignore_ascii_case(bw_core::naming::PLUGIN_BUNDLE_EXTENSION)) {
            notes.push(format!("{} has no .{} extension; read as a zip bundle", source.display(), bw_core::naming::PLUGIN_BUNDLE_EXTENSION));
        }
        for s in &listing.skipped {
            notes.push(format!("hidden entry '{s}' is not installed"));
        }
        notes.extend(manifest.unknown_keys().into_iter().map(|k| format!("unknown manifest key '{k}' ignored")));
        for cap in ["network", "spawn_processes"] {
            if manifest.declares(cap) {
                notes.push(format!("capability '{cap}' is not provided by this host version"));
            }
        }
        match backend {
            Backend::Native => notes.push("native code runs in-process with the user's rights; install only plugins you trust".into()),
            Backend::Wasm => notes.push(format!("runs from {}; loading needs the WASM tier", package::WASM_MODULE)),
            Backend::Data => {}
        }
        match &installed_version {
            Some(v) if *v == manifest.version => notes.push(format!("version {v} is already installed; installing replaces it")),
            Some(v) if compare_versions(&manifest.version, v) == Ordering::Less => notes.push(format!("downgrade: {v} is installed")),
            Some(v) => notes.push(format!("update from {v}")),
            None => {}
        }
        if self.state.disabled.contains(&manifest.id) {
            notes.push("this plugin is disabled; it stays disabled after the install".into());
        }
        Ok(InstallPreview {
            capabilities: manifest.capabilities.clone(),
            kinds: manifest.kinds.clone(),
            archived_versions: self.versions(&manifest.id),
            files: listing.files.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            manifest,
            backend,
            contents,
            installed_version,
            notes,
        })
    }

    /// Validate a package directory or `.rigplugin` file and describe what
    /// installing it would do. Changes nothing.
    pub fn inspect(&self, source: &Path) -> Result<InstallPreview, StoreError> {
        let (listing, _) = self.read_source(source)?;
        self.preview(&listing, source)
    }

    /// Whether the registry's plugin `id` is this store's active package.
    /// A built-in or a package from another directory is a conflict.
    fn loaded_here(&self, reg: &Registry, id: &str) -> Result<bool, StoreError> {
        let Some(p) = reg.get(id) else { return Ok(false) };
        match (&p.origin, &p.package) {
            (Origin::Builtin, _) => Err(StoreError::Conflict(format!("'{id}' is a built-in plugin; a package cannot replace it"))),
            (_, Some(pkg)) if same_path(pkg, &self.active_dir(id)) => Ok(true),
            (_, pkg) => Err(StoreError::Conflict(format!(
                "'{id}' is already loaded from {}, outside this store; remove it there first",
                pkg.as_deref().map_or_else(|| "an unknown location".to_string(), |p| p.display().to_string())
            ))),
        }
    }

    /// Copy the store's approvals for `id` into the registry (replacing
    /// whatever the registry had for that id).
    fn push_trust(&self, reg: &mut Registry, id: &str) {
        let mut t = reg.trust().clone();
        match self.state.trust.approvals.get(id) {
            Some(s) if !s.is_empty() => {
                t.approvals.insert(id.to_string(), s.clone());
            }
            _ => {
                t.approvals.remove(id);
            }
        }
        reg.set_trust(t);
    }

    fn set_approvals(&mut self, id: &str, caps: BTreeSet<String>) {
        if caps.is_empty() {
            self.state.trust.approvals.remove(id);
        } else {
            self.state.trust.approvals.insert(id.to_string(), caps);
        }
    }

    /// Make `incoming` the active package of `id`: unload the current one,
    /// archive it, move `incoming` into place and load it (when enabled).
    /// On a load failure everything is put back (`incoming` included) and
    /// the previous version is loaded again.
    fn swap_in(&mut self, reg: &mut Registry, id: &str, incoming: &Path, approvals: BTreeSet<String>) -> Result<Swapped, StoreError> {
        let active = self.active_dir(id);
        let was_loaded = self.loaded_here(reg, id)?;
        let previous = self.active_version(id);
        let mut notes = Vec::new();
        if was_loaded {
            reg.unload(id);
        }
        let reload_old = |store: &Self, reg: &mut Registry| -> String {
            if !was_loaded {
                return String::new();
            }
            store.push_trust(reg, id);
            match reg.load_package(&active) {
                Ok(_) => ", which is loaded again".into(),
                Err(e) => format!(", but it failed to load again: {e}"),
            }
        };

        // Archive the current version (an older archive of the same
        // version is moved aside until the swap has succeeded).
        let mut archived: Option<PathBuf> = None;
        let mut aside: Option<PathBuf> = None;
        if let Some(v) = &previous {
            let vdir = self.versions_dir(id);
            std::fs::create_dir_all(&vdir).map_err(io_err(&vdir))?;
            let dest = vdir.join(v);
            if dest.exists() {
                let moved = self.unique_staging("aside").and_then(|a| rename(&dest, &a).map(|()| a));
                match moved {
                    Ok(a) => aside = Some(a),
                    Err(e) => {
                        let tail = reload_old(self, reg);
                        return Err(StoreError::Io { path: dest, message: format!("{e}; nothing changed{tail}") });
                    }
                }
            }
            if let Err(e) = rename(&active, &dest) {
                if let Some(a) = &aside {
                    let _ = std::fs::rename(a, &dest);
                }
                let tail = reload_old(self, reg);
                return Err(StoreError::Io { path: active.clone(), message: format!("{e}; nothing changed{tail}") });
            }
            archived = Some(dest);
        }
        let undo_archive = |notes: &mut Vec<String>| {
            if let Some(dest) = &archived
                && let Err(e) = std::fs::rename(dest, &active)
            {
                notes.push(format!("ROLLBACK INCOMPLETE: could not move {} back to {}: {e}", dest.display(), active.display()));
            }
            if let (Some(a), Some(dest)) = (&aside, &archived)
                && let Err(e) = std::fs::rename(a, dest)
            {
                notes.push(format!("ROLLBACK INCOMPLETE: could not restore archive {} from {}: {e}", dest.display(), a.display()));
            }
        };

        if let Err(e) = rename(incoming, &active) {
            let mut problems = Vec::new();
            undo_archive(&mut problems);
            let tail = reload_old(self, reg);
            return Err(StoreError::Io { path: incoming.to_path_buf(), message: format!("{e}; previous state restored{tail} {}", problems.join("; ")).trim_end().to_string() });
        }

        let old_approvals = self.state.trust.approvals.get(id).cloned();
        self.set_approvals(id, approvals);
        self.push_trust(reg, id);
        let mut loaded = false;
        if self.is_enabled(id) {
            if let Err(e) = reg.load_package(&active) {
                let mut problems = Vec::new();
                if let Err(e2) = std::fs::rename(&active, incoming) {
                    problems.push(format!("ROLLBACK INCOMPLETE: could not move the failed package out of {}: {e2}", active.display()));
                }
                undo_archive(&mut problems);
                self.set_approvals(id, old_approvals.unwrap_or_default());
                self.push_trust(reg, id);
                let mut recovery = match &previous {
                    Some(v) => format!("rolled back to version {v}{}", reload_old(self, reg)),
                    None => "nothing was installed".to_string(),
                };
                if !problems.is_empty() {
                    recovery = format!("{recovery}; {}", problems.join("; "));
                }
                return Err(StoreError::LoadFailed { id: id.to_string(), message: e.to_string(), recovery });
            }
            loaded = true;
        } else {
            notes.push(format!("'{id}' is disabled: installed but not loaded (enable it to load)"));
        }
        if let Some(a) = aside {
            let v = previous.as_deref().unwrap_or_default();
            match std::fs::remove_dir_all(&a) {
                Ok(()) => notes.push(format!("replaced the previously archived copy of version {v}")),
                Err(e) => notes.push(format!("the previously archived copy of version {v} is left at {}: {e}", a.display())),
            }
        }
        Ok(Swapped { previous, loaded, notes })
    }

    /// Install or update a package directory or `.rigplugin` file. Only
    /// capabilities the manifest declares can be approved. An update keeps
    /// the earlier approvals the new manifest still declares, archives the
    /// old version and rolls back automatically when the new one fails to
    /// load.
    pub fn install(&mut self, reg: &mut Registry, source: &Path, approved: &[impl AsRef<str>]) -> Result<InstallOutcome, StoreError> {
        let (listing, kind) = self.read_source(source)?;
        let preview = self.preview(&listing, source)?;
        let id = preview.manifest.id.clone();
        let declared: BTreeSet<String> = preview.capabilities.iter().cloned().collect();
        let mut want = BTreeSet::new();
        for a in approved {
            let a = a.as_ref();
            if !declared.contains(a) {
                let list = if declared.is_empty() { "none".to_string() } else { declared.iter().cloned().collect::<Vec<_>>().join(", ") };
                return Err(StoreError::Invalid(format!("capability '{a}' is not declared by {id} (declared: {list})")));
            }
            want.insert(a.to_string());
        }
        self.loaded_here(reg, &id)?;

        let stage = Staging(self.unique_staging("install")?);
        match kind {
            Source::Dir => package::copy_dir(source, &listing, &stage.0)?,
            Source::Zip => package::extract_zip(source, &listing, &stage.0, &self.limits)?,
        }
        // The staged copy is what gets installed: validate it again.
        let staged = read_manifest(&stage.0)?;
        if staged != preview.manifest {
            return Err(StoreError::Invalid(format!("{} changed while it was being installed", source.display())));
        }
        package::backend_here(&staged, &package::list_dir(&stage.0, &self.limits)?.files).map_err(StoreError::Invalid)?;

        let mut notes = preview.notes.clone();
        let earlier = self.state.trust.approvals.get(&id).cloned().unwrap_or_default();
        for c in earlier.difference(&declared) {
            notes.push(format!("approval of '{c}' dropped: the new version no longer declares it"));
        }
        let kept: BTreeSet<String> = earlier.intersection(&declared).cloned().collect();
        let approvals: BTreeSet<String> = kept.union(&want).cloned().collect();

        let swapped = self.swap_in(reg, &id, &stage.0, approvals.clone())?;
        notes.extend(swapped.notes);
        let action = if swapped.previous.is_some() { Action::Update } else { Action::Install };
        let version = preview.manifest.version.clone();
        self.record(action, &id, Some(version.clone()), swapped.previous.clone(), None);
        self.save()?;
        Ok(InstallOutcome {
            unapproved: declared.difference(&approvals).cloned().collect(),
            approved: approvals.into_iter().collect(),
            id,
            version,
            previous_version: swapped.previous,
            backend: preview.backend,
            loaded: swapped.loaded,
            notes,
        })
    }

    /// Unload and remove the active package. Its files are archived (so
    /// [`PluginStore::rollback`] can reinstall them); approvals and the
    /// disabled flag are cleared.
    pub fn uninstall(&mut self, reg: &mut Registry, id: &str) -> Result<StoreChange, StoreError> {
        if !self.active_dir(id).exists() {
            return Err(StoreError::NotInstalled(id.to_string()));
        }
        let active = self.active_dir(id);
        let was_loaded = self.loaded_here(reg, id)?;
        let version = self.active_version(id).unwrap_or_default();
        let vdir = self.versions_dir(id);
        std::fs::create_dir_all(&vdir).map_err(io_err(&vdir))?;
        let dest = vdir.join(&version);
        let mut notes = Vec::new();
        let aside = if dest.exists() {
            let a = self.unique_staging("aside")?;
            rename(&dest, &a)?;
            Some(a)
        } else {
            None
        };
        if was_loaded {
            reg.unload(id);
        }
        if let Err(e) = rename(&active, &dest) {
            if let Some(a) = &aside {
                let _ = std::fs::rename(a, &dest);
            }
            let tail = match (was_loaded, was_loaded.then(|| reg.load_package(&active).map(|_| ()))) {
                (true, Some(Err(e2))) => format!("; it failed to load again: {e2}"),
                (true, _) => "; it is loaded again".to_string(),
                _ => String::new(),
            };
            return Err(StoreError::Io { path: active.clone(), message: format!("{e}; nothing was uninstalled{tail}") });
        }
        if let Some(a) = aside {
            match std::fs::remove_dir_all(&a) {
                Ok(()) => notes.push(format!("replaced the previously archived copy of version {version}")),
                Err(e) => notes.push(format!("the previously archived copy of version {version} is left at {}: {e}", a.display())),
            }
        }
        if let Some(caps) = self.state.trust.approvals.remove(id) {
            notes.push(format!("approvals cleared: {}", caps.into_iter().collect::<Vec<_>>().join(", ")));
        }
        self.state.disabled.remove(id);
        self.push_trust(reg, id);
        notes.push(format!("version {version} archived; `rollback` reinstalls it"));
        self.record(Action::Uninstall, id, Some(version.clone()), None, None);
        self.save()?;
        Ok(StoreChange { id: id.to_string(), action: Action::Uninstall, version: Some(version), previous_version: None, loaded: false, notes })
    }

    /// Unload now and keep it unloaded across restarts.
    pub fn disable(&mut self, reg: &mut Registry, id: &str) -> Result<StoreChange, StoreError> {
        if !self.is_installed(id) {
            return Err(StoreError::NotInstalled(id.to_string()));
        }
        let was_loaded = self.loaded_here(reg, id)?;
        let mut notes = Vec::new();
        if !self.state.disabled.insert(id.to_string()) {
            notes.push("already disabled".into());
        } else {
            self.record(Action::Disable, id, self.active_version(id), None, None);
            self.save()?;
        }
        if was_loaded {
            reg.unload(id);
            notes.push("unloaded".into());
        }
        Ok(StoreChange { id: id.to_string(), action: Action::Disable, version: self.active_version(id), previous_version: None, loaded: false, notes })
    }

    /// Load now and on every later start. When loading fails the plugin
    /// stays disabled.
    pub fn enable(&mut self, reg: &mut Registry, id: &str) -> Result<StoreChange, StoreError> {
        if !self.is_installed(id) {
            return Err(StoreError::NotInstalled(id.to_string()));
        }
        let was_loaded = self.loaded_here(reg, id)?;
        let was_disabled = self.state.disabled.remove(id);
        let mut notes = Vec::new();
        if !was_disabled {
            notes.push("already enabled".into());
        }
        if !was_loaded {
            self.push_trust(reg, id);
            if let Err(e) = reg.load_package(&self.active_dir(id)) {
                if was_disabled {
                    self.state.disabled.insert(id.to_string());
                }
                let recovery = if was_disabled { "it stays disabled" } else { "it is enabled but not loaded" };
                return Err(StoreError::LoadFailed { id: id.to_string(), message: e.to_string(), recovery: recovery.into() });
            }
            notes.push("loaded".into());
        }
        if was_disabled {
            self.record(Action::Enable, id, self.active_version(id), None, None);
            self.save()?;
        }
        Ok(StoreChange { id: id.to_string(), action: Action::Enable, version: self.active_version(id), previous_version: None, loaded: true, notes })
    }

    /// Swap the active version with the newest archived version older than
    /// it (or, when there is none, the newest archived one). For an
    /// uninstalled id this reinstalls the newest archive.
    pub fn rollback(&mut self, reg: &mut Registry, id: &str) -> Result<StoreChange, StoreError> {
        let archived = self.versions(id);
        let current = self.active_version(id);
        let candidates: Vec<&String> = archived.iter().filter(|v| Some(*v) != current.as_ref()).collect();
        let target = match &current {
            Some(c) => candidates.iter().rev().find(|v| compare_versions(v, c) == Ordering::Less).or(candidates.last()),
            None => candidates.last(),
        };
        let Some(target) = target else {
            return Err(StoreError::NoArchive(match current {
                Some(c) => format!("'{id}' has no archived version other than the active {c}"),
                None if !self.root.join(id).exists() && archived.is_empty() => format!("'{id}' is not installed and has no archived versions"),
                None => format!("'{id}' has no archived versions"),
            }));
        };
        let target = (*target).clone();
        self.rollback_to(reg, id, &target)
    }

    /// Make the archived `version` of `id` active (the active one is archived).
    pub fn rollback_to(&mut self, reg: &mut Registry, id: &str, version: &str) -> Result<StoreChange, StoreError> {
        check_version(version)?;
        let incoming = self.versions_dir(id).join(version);
        if !incoming.is_dir() {
            let have = self.versions(id);
            return Err(StoreError::NoArchive(format!("'{id}' has no archived version {version} (archived: {})", if have.is_empty() { "none".into() } else { have.join(", ") })));
        }
        let current = self.active_version(id);
        if current.as_deref() == Some(version) {
            return Err(StoreError::Conflict(format!("version {version} of '{id}' is already active")));
        }
        let m = read_manifest(&incoming)?;
        if m.id != id {
            return Err(StoreError::Invalid(format!("archive {} holds plugin '{}', not '{id}'", incoming.display(), m.id)));
        }
        let declared: BTreeSet<String> = m.capabilities.iter().cloned().collect();
        let approvals: BTreeSet<String> = self.state.trust.approvals.get(id).map(|s| s.intersection(&declared).cloned().collect()).unwrap_or_default();
        let swapped = self.swap_in(reg, id, &incoming, approvals)?;
        let mut notes = swapped.notes;
        if current.is_none() {
            notes.push(format!("reinstalled archived version {version}"));
        }
        let unapproved: Vec<&String> = declared.iter().filter(|c| !self.state.trust.is_approved(id, c)).collect();
        if !unapproved.is_empty() {
            notes.push(format!("declared but not approved: {}", unapproved.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        self.record(Action::Rollback, id, Some(version.to_string()), swapped.previous.clone(), None);
        self.save()?;
        Ok(StoreChange { id: id.to_string(), action: Action::Rollback, version: Some(version.to_string()), previous_version: swapped.previous, loaded: swapped.loaded, notes })
    }

    /// Approve or revoke a declared capability; persisted, and a loaded
    /// plugin is reloaded so the grant takes effect immediately.
    pub fn set_approval(&mut self, reg: &mut Registry, id: &str, capability: &str, approved: bool) -> Result<StoreChange, StoreError> {
        let m = self.installed(id).ok_or_else(|| StoreError::NotInstalled(id.to_string()))?;
        if approved && !m.declares(capability) {
            let list = if m.capabilities.is_empty() { "none".to_string() } else { m.capabilities.join(", ") };
            return Err(StoreError::Invalid(format!("capability '{capability}' is not declared by {id} (declared: {list})")));
        }
        let was_loaded = self.loaded_here(reg, id)?;
        let action = if approved { Action::Approve } else { Action::Revoke };
        let mut caps = self.state.trust.approvals.get(id).cloned().unwrap_or_default();
        let changed = if approved { caps.insert(capability.to_string()) } else { caps.remove(capability) };
        let mut notes = Vec::new();
        if !changed {
            notes.push(format!("'{capability}' was already {}", if approved { "approved" } else { "not approved" }));
        } else {
            self.set_approvals(id, caps);
            self.record(action, id, Some(m.version.clone()), None, Some(capability.to_string()));
            self.save()?;
        }
        self.push_trust(reg, id);
        if was_loaded && changed {
            if let Err(e) = reg.reload(id) {
                return Err(StoreError::LoadFailed { id: id.to_string(), message: e.to_string(), recovery: "the approval change is saved; the plugin is not loaded".into() });
            }
            notes.push("reloaded".into());
        }
        Ok(StoreChange { id: id.to_string(), action, version: Some(m.version), previous_version: None, loaded: was_loaded, notes })
    }

    /// Add the store's approvals to the registry's trust (keeping what it
    /// has, e.g. built-ins and command-line approvals) and load every
    /// enabled package. A package whose directory name differs from its
    /// manifest id is reported, not loaded.
    pub fn load_into(&self, reg: &mut Registry) -> Vec<(PathBuf, Result<String, HostError>)> {
        let mut t = reg.trust().clone();
        for (id, caps) in &self.state.trust.approvals {
            for c in caps {
                t.approve(id, c);
            }
        }
        reg.set_trust(t);
        let mut skip: BTreeSet<PathBuf> = BTreeSet::new();
        let mut errors = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let p = e.path();
                let Ok(name) = e.file_name().into_string() else { continue };
                if !p.join(package::MANIFEST_FILE).is_file() {
                    continue;
                }
                if self.state.disabled.contains(&name) {
                    skip.insert(p);
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(p.join(package::MANIFEST_FILE))
                    && let Ok(m) = PluginManifest::parse(&text)
                    && m.id != name
                {
                    errors.push((p.clone(), Err(HostError::Manifest(format!("{}: directory name '{name}' differs from manifest id '{}'", p.display(), m.id)))));
                    skip.insert(p);
                }
            }
        }
        let mut out = reg.load_dir_filtered(&self.root, |p| !skip.contains(p));
        out.extend(errors);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

/// Write a deterministic `.rigplugin` bundle of `package_dir` (see
/// [`pack_with_limits`]).
pub fn pack(package_dir: &Path, out_file: &Path) -> Result<PackReport, StoreError> {
    pack_with_limits(package_dir, out_file, Limits::default())
}

/// Validate the package and write it as a zip: entries sorted, `/`
/// separators, fixed timestamps and permissions, hidden entries left out.
/// The same input always gives the same bytes.
pub fn pack_with_limits(package_dir: &Path, out_file: &Path, limits: Limits) -> Result<PackReport, StoreError> {
    if !package_dir.is_dir() {
        return Err(StoreError::Invalid(format!("{} is not a package directory", package_dir.display())));
    }
    let listing = package::list_dir(package_dir, &limits)?;
    let manifest = parse_manifest(&listing.manifest_text, &package_dir.join(package::MANIFEST_FILE).display().to_string())?;
    let contents = package::contents(&manifest, &listing.files);
    if !(contents.data_only || contents.wasm || !contents.platforms.is_empty()) {
        return Err(StoreError::Invalid(format!(
            "{} has no code: expected bin/<platform>/<library>, {} or data-only kinds ({})",
            manifest.id,
            package::WASM_MODULE,
            crate::DATA_KINDS.join(", ")
        )));
    }
    let parent = match out_file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let (pkg_c, parent_c) = (std::fs::canonicalize(package_dir).map_err(io_err(package_dir))?, std::fs::canonicalize(parent).map_err(io_err(parent))?);
    if parent_c.starts_with(&pkg_c) {
        return Err(StoreError::Invalid(format!("the output {} is inside the package directory", out_file.display())));
    }
    let archive_bytes = package::write_zip(package_dir, &listing, out_file)?;
    Ok(PackReport {
        id: manifest.id,
        version: manifest.version,
        out: out_file.to_path_buf(),
        files: listing.files.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        contents,
        skipped: listing.skipped,
        archive_bytes,
    })
}
