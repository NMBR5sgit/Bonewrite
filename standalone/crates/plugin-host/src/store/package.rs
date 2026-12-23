//! Package files for the plugin store: safe listing of a package directory
//! or a `.rigplugin` zip, staging copies/extraction, backend detection and
//! the deterministic bundle writer.
//!
//! Entry names are relative, `/`-separated UTF-8. Anything that could land
//! outside the target directory is rejected (absolute paths, `..`, drive
//! prefixes, backslashes, symlinks), and so are names Windows would alter
//! (reserved device names, trailing dots/spaces). Hidden entries (a path
//! component starting with `.`, e.g. `.git`, `.store`) are never packaged
//! or installed; they are listed in `skipped` so the caller can say so.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Limits, StoreError, io_err};
use crate::adapter::DATA_KINDS;
use crate::manifest::{self, PluginManifest};

pub(crate) const MANIFEST_FILE: &str = "plugin.toml";
pub(crate) const WASM_MODULE: &str = "module.wasm";
/// A manifest larger than this is not a manifest.
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// Native library suffixes of every platform (for the per-platform report).
const LIB_SUFFIXES: &[&str] = &[".dll", ".so", ".dylib"];

/// How the running host would execute a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// A native library in `bin/<this platform>/`.
    Native,
    /// A portable `module.wasm` (needs a WASM loader in the registry).
    Wasm,
    /// Data-only kinds; no code.
    Data,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Native => "native",
            Backend::Wasm => "wasm",
            Backend::Data => "data",
        }
    }
}

/// What a package carries, independent of the running platform.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PackageContents {
    /// `bin/<platform>/` directories that hold a native library, sorted.
    pub platforms: Vec<String>,
    pub wasm: bool,
    /// Every declared kind is a data kind (no code needed).
    pub data_only: bool,
}

/// A package's files (relative path → size), the skipped hidden entries
/// and the manifest text.
#[derive(Debug, Clone)]
pub(crate) struct Listing {
    pub files: BTreeMap<String, u64>,
    pub skipped: Vec<String>,
    pub manifest_text: String,
}

fn invalid(m: impl Into<String>) -> StoreError {
    StoreError::Invalid(m.into())
}

fn reserved_windows_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
}

/// Validate a relative entry name and split it into components (a
/// trailing `/` marks a directory and is ignored).
pub(crate) fn check_entry_name(name: &str) -> Result<Vec<&str>, String> {
    if name.is_empty() {
        return Err("empty entry name".into());
    }
    if name.contains('\0') {
        return Err(format!("entry name {name:?} contains NUL"));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(format!("entry '{name}' has an absolute path"));
    }
    if name.contains('\\') {
        return Err(format!("entry '{name}' uses '\\' (bundle names use '/' only)"));
    }
    if name.contains(':') {
        return Err(format!("entry '{name}' contains ':' (drive prefix or alternate stream)"));
    }
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    let parts: Vec<&str> = trimmed.split('/').collect();
    for p in &parts {
        if p.is_empty() || *p == "." || *p == ".." {
            return Err(format!("entry '{name}' has an empty, '.' or '..' path component"));
        }
        if p.ends_with(' ') || p.ends_with('.') {
            return Err(format!("entry '{name}': component '{p}' ends with a dot or space"));
        }
        if reserved_windows_name(p) {
            return Err(format!("entry '{name}': '{p}' is a reserved device name"));
        }
    }
    Ok(parts)
}

fn is_hidden(parts: &[&str]) -> bool {
    parts.iter().any(|p| p.starts_with('.'))
}

/// Size and count guard shared by every listing.
struct Budget<'a> {
    limits: &'a Limits,
    entries: usize,
    bytes: u64,
}

impl Budget<'_> {
    fn add(&mut self, name: &str, size: u64) -> Result<(), StoreError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(invalid(format!("package has more than {} entries", self.limits.max_entries)));
        }
        self.bytes = self.bytes.saturating_add(size);
        if self.bytes > self.limits.max_total_bytes {
            return Err(invalid(format!("package expands beyond {} bytes (at '{name}')", self.limits.max_total_bytes)));
        }
        Ok(())
    }
}

/// List a package directory recursively (sorted). Symlinks are rejected.
pub(crate) fn list_dir(dir: &Path, limits: &Limits) -> Result<Listing, StoreError> {
    fn walk(dir: &Path, rel: &str, budget: &mut Budget<'_>, files: &mut BTreeMap<String, u64>, skipped: &mut Vec<String>) -> Result<(), StoreError> {
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        for e in std::fs::read_dir(dir).map_err(io_err(dir))? {
            let e = e.map_err(io_err(dir))?;
            let name = e.file_name().into_string().map_err(|n| invalid(format!("file name {n:?} in {} is not UTF-8", dir.display())))?;
            entries.push((name, e.path()));
        }
        entries.sort();
        for (name, path) in entries {
            let rel_name = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let meta = std::fs::symlink_metadata(&path).map_err(io_err(&path))?;
            if name.starts_with('.') {
                skipped.push(if meta.is_dir() { format!("{rel_name}/") } else { rel_name });
                continue;
            }
            if meta.file_type().is_symlink() {
                return Err(invalid(format!("'{rel_name}' is a symbolic link; packages may not contain links")));
            }
            check_entry_name(&rel_name).map_err(invalid)?;
            if meta.is_dir() {
                walk(&path, &rel_name, budget, files, skipped)?;
            } else if meta.is_file() {
                budget.add(&rel_name, meta.len())?;
                files.insert(rel_name, meta.len());
            } else {
                return Err(invalid(format!("'{rel_name}' is neither a file nor a directory")));
            }
        }
        Ok(())
    }
    let mut budget = Budget { limits, entries: 0, bytes: 0 };
    let (mut files, mut skipped) = (BTreeMap::new(), Vec::new());
    walk(dir, "", &mut budget, &mut files, &mut skipped)?;
    if !files.contains_key(MANIFEST_FILE) {
        return Err(invalid(format!("no {MANIFEST_FILE} at the root of {}", dir.display())));
    }
    let mpath = dir.join(MANIFEST_FILE);
    if files[MANIFEST_FILE] > MAX_MANIFEST_BYTES {
        return Err(invalid(format!("{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes")));
    }
    let manifest_text = std::fs::read_to_string(&mpath).map_err(io_err(&mpath))?;
    Ok(Listing { files, skipped, manifest_text })
}

fn open_zip(file: &Path) -> Result<zip::ZipArchive<std::fs::File>, StoreError> {
    let f = std::fs::File::open(file).map_err(io_err(file))?;
    zip::ZipArchive::new(f).map_err(|e| invalid(format!("{} is not a .{} (zip) bundle: {e}", file.display(), bw_core::naming::PLUGIN_BUNDLE_EXTENSION)))
}

fn zip_name(f: &zip::read::ZipFile<'_, std::fs::File>, i: usize) -> Result<String, StoreError> {
    f.name().map(|n| n.into_owned()).map_err(|e| invalid(format!("entry #{i} has an unreadable name: {e}")))
}

/// List a `.rigplugin` zip without extracting it. Declared sizes are
/// checked here; [`extract_zip`] re-checks the actual bytes.
pub(crate) fn list_zip(file: &Path, limits: &Limits) -> Result<Listing, StoreError> {
    let mut zip = open_zip(file)?;
    if zip.len() > limits.max_entries {
        return Err(invalid(format!("bundle has {} entries (limit {})", zip.len(), limits.max_entries)));
    }
    let mut budget = Budget { limits, entries: 0, bytes: 0 };
    let (mut files, mut skipped, mut dirs) = (BTreeMap::new(), Vec::new(), BTreeSet::new());
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(|e| invalid(format!("entry #{i}: {e}")))?;
        let name = zip_name(&f, i)?;
        if f.is_symlink() {
            return Err(invalid(format!("entry '{name}' is a symbolic link; bundles may not contain links")));
        }
        let parts = check_entry_name(&name).map_err(invalid)?;
        let key = parts.join("/");
        if is_hidden(&parts) {
            skipped.push(name);
            continue;
        }
        if f.is_dir() {
            dirs.insert(key);
            continue;
        }
        budget.add(&name, f.size())?;
        if files.insert(key.clone(), f.size()).is_some() {
            return Err(invalid(format!("entry '{key}' appears more than once")));
        }
    }
    // Names that collide on a case-insensitive file system would overwrite
    // each other; a file and a directory of the same name cannot coexist.
    let mut folded = BTreeSet::new();
    for f in files.keys() {
        if !folded.insert(f.to_lowercase()) {
            return Err(invalid(format!("entry '{f}' differs from another entry only in letter case")));
        }
    }
    for f in files.keys() {
        let below = format!("{f}/");
        if dirs.contains(f) || files.range(below.clone()..).next().is_some_and(|(g, _)| g.starts_with(&below)) {
            return Err(invalid(format!("entry '{f}' is both a file and a directory")));
        }
    }
    let size = *files.get(MANIFEST_FILE).ok_or_else(|| invalid(format!("no {MANIFEST_FILE} at the root of {}", file.display())))?;
    if size > MAX_MANIFEST_BYTES {
        return Err(invalid(format!("{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes")));
    }
    let mut text = String::new();
    zip.by_name(MANIFEST_FILE)
        .map_err(|e| invalid(format!("{MANIFEST_FILE}: {e}")))?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| invalid(format!("{MANIFEST_FILE} in {}: {e}", file.display())))?;
    Ok(Listing { files, skipped, manifest_text: text })
}

/// Extract the listed files of a zip into the (new) directory `dest`.
pub(crate) fn extract_zip(file: &Path, listing: &Listing, dest: &Path, limits: &Limits) -> Result<(), StoreError> {
    let mut zip = open_zip(file)?;
    std::fs::create_dir_all(dest).map_err(io_err(dest))?;
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| invalid(format!("entry #{i}: {e}")))?;
        let name = zip_name(&f, i)?;
        let parts = check_entry_name(&name).map_err(invalid)?;
        let key = parts.join("/");
        let Some(&declared) = listing.files.get(&key) else { continue };
        if f.is_dir() || f.is_symlink() {
            continue;
        }
        let target = parts.iter().fold(dest.to_path_buf(), |p, c| p.join(c));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let mut out = std::fs::File::create(&target).map_err(io_err(&target))?;
        let remaining = limits.max_total_bytes.saturating_sub(total);
        let cap = declared.min(remaining);
        let n = std::io::copy(&mut (&mut f).take(cap + 1), &mut out).map_err(|e| invalid(format!("entry '{key}': {e}")))?;
        if n > declared {
            return Err(invalid(format!("entry '{key}' expands beyond its declared size of {declared} bytes")));
        }
        if n > cap {
            return Err(invalid(format!("bundle expands beyond {} bytes (at '{key}')", limits.max_total_bytes)));
        }
        if n != declared {
            return Err(invalid(format!("entry '{key}' holds {n} bytes, but declares {declared}")));
        }
        total += n;
        out.sync_all().map_err(io_err(&target))?;
    }
    Ok(())
}

/// Copy the listed files of a package directory into the (new) directory `dest`.
pub(crate) fn copy_dir(src: &Path, listing: &Listing, dest: &Path) -> Result<(), StoreError> {
    std::fs::create_dir_all(dest).map_err(io_err(dest))?;
    for (rel, &size) in &listing.files {
        let from = rel.split('/').fold(src.to_path_buf(), |p, c| p.join(c));
        let to = rel.split('/').fold(dest.to_path_buf(), |p, c| p.join(c));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let n = std::fs::copy(&from, &to).map_err(io_err(&from))?;
        if n != size {
            return Err(invalid(format!("'{rel}' changed while it was copied ({size} → {n} bytes)")));
        }
    }
    Ok(())
}

fn data_only(m: &PluginManifest) -> bool {
    let data_mask = DATA_KINDS.iter().filter_map(|k| manifest::kind_bit(k)).fold(0, |a, b| a | b);
    m.kind_mask() & !data_mask == 0
}

/// What the package carries for every platform.
pub(crate) fn contents(m: &PluginManifest, files: &BTreeMap<String, u64>) -> PackageContents {
    let mut platforms = BTreeSet::new();
    for f in files.keys() {
        let parts: Vec<&str> = f.split('/').collect();
        if let [bin, plat, lib] = parts.as_slice()
            && *bin == "bin"
            && LIB_SUFFIXES.iter().any(|s| lib.ends_with(s))
        {
            platforms.insert(plat.to_string());
        }
    }
    PackageContents { platforms: platforms.into_iter().collect(), wasm: files.contains_key(WASM_MODULE), data_only: data_only(m) }
}

/// The backend this host would use, mirroring `manifest::locate_library`.
pub(crate) fn backend_here(m: &PluginManifest, files: &BTreeMap<String, u64>) -> Result<Backend, String> {
    if data_only(m) {
        return Ok(Backend::Data);
    }
    let plat = manifest::platform_dir();
    let prefix = format!("bin/{plat}/");
    let (pre, suf) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let libs: Vec<&str> = files.keys().filter_map(|f| f.strip_prefix(&prefix)).filter(|f| !f.contains('/') && f.ends_with(suf)).collect();
    let native = match &m.library {
        Some(stem) => libs.contains(&format!("{pre}{stem}{suf}").as_str()),
        None => libs.len() == 1,
    };
    if native {
        return Ok(Backend::Native);
    }
    if files.contains_key(WASM_MODULE) {
        return Ok(Backend::Wasm);
    }
    let c = contents(m, files);
    let why = match (&m.library, libs.len()) {
        (Some(stem), _) => format!("bin/{plat}/{pre}{stem}{suf} is missing"),
        (None, 0) => format!("bin/{plat}/ has no {suf} library"),
        (None, n) => format!("bin/{plat}/ has {n} libraries and plugin.toml sets no `library`"),
    };
    let have = if c.platforms.is_empty() { "none".to_string() } else { c.platforms.join(", ") };
    Err(format!("no code for this platform ({plat}): {why}, and there is no {WASM_MODULE} (native binaries in the package: {have})"))
}

/// Write the listed files of `src` as a deterministic zip at `out` (temp
/// file + rename): sorted names, fixed timestamps and permissions, deflate.
pub(crate) fn write_zip(src: &Path, listing: &Listing, out: &Path) -> Result<u64, StoreError> {
    let name = out.file_name().ok_or_else(|| invalid(format!("{} has no file name", out.display())))?;
    let tmp = out.with_file_name(format!("{}.tmp", name.to_string_lossy()));
    let result = (|| -> Result<u64, StoreError> {
        let file = std::fs::File::create(&tmp).map_err(io_err(&tmp))?;
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        let zerr = |e: zip::result::ZipError| StoreError::Io { path: tmp.clone(), message: e.to_string() };
        for rel in listing.files.keys() {
            let from = rel.split('/').fold(src.to_path_buf(), |p, c| p.join(c));
            let mut f = std::fs::File::open(&from).map_err(io_err(&from))?;
            zw.start_file(rel.as_str(), opts).map_err(zerr)?;
            std::io::copy(&mut f, &mut zw).map_err(io_err(&from))?;
        }
        let mut file = zw.finish().map_err(zerr)?;
        file.flush().map_err(io_err(&tmp))?;
        file.sync_all().map_err(io_err(&tmp))?;
        let len = file.metadata().map_err(io_err(&tmp))?.len();
        drop(file);
        std::fs::rename(&tmp, out).map_err(io_err(out))?;
        Ok(len)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
