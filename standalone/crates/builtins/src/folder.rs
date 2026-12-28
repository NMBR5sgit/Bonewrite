//! Opening a folder like an unpacked download, and finding a model's
//! textures in folders near it (ADR-0076).
//!
//! * [`import_folder`] picks a model file in the folder by the archive rule
//!   ([`archive::rank`], or the caller's choice), imports it through the
//!   ordinary importer and gives images without pixels the bytes of an
//!   image anywhere in the folder with the same file name (ignoring case).
//! * [`fill_nearby`] does the same after an ordinary import of one model
//!   file, looking in the model's folder tree and in texture-like folders
//!   beside it (`X/source/model.fbx` + `X/textures/`).
//!
//! Walks are sorted (deterministic), never follow symbolic links or
//! junctions (nothing outside the walked folders is read), skip hidden and
//! system entries and stop at a depth and an entry budget. Only files with
//! an image extension are read, each and in total size-capped.

use crate::archive::{self, Candidate, Listing, SkipReason, Skipped};
use crate::batch::import_plain;
use bw_core::FidelityReport;
use bw_core::report::{Category, ReportEntry, Severity};
use bw_ir::{IrImage, IrScene};
use bw_plugin_host::Registry;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Adapter name of reports about a folder that could not be imported.
pub const ADAPTER: &str = "bonewrite.folder";
/// Folders below the opened folder that are walked.
pub const FOLDER_DEPTH: usize = 8;
/// Entries (files and folders) an opened folder's walk visits.
pub const FOLDER_ENTRIES: usize = 20_000;
/// Folders below each nearby root that are searched for textures.
pub const NEARBY_DEPTH: usize = 3;
/// Entries all the nearby-texture walks of one import visit together.
pub const NEARBY_ENTRIES: usize = 5_000;
/// Folders beside the model's folder searched for textures (any case).
pub const TEXTURE_DIRS: [&str; 6] = ["textures", "texture", "tex", "maps", "images", "materials"];
/// Largest image file read.
pub const MAX_IMAGE_BYTES: u64 = 256 << 20;
/// Image bytes read by one import.
pub const MAX_TOTAL_IMAGE_BYTES: u64 = 1 << 30;

/// One file found by a walk.
struct File {
    /// `/`-separated, from the walk's root.
    rel: String,
    path: PathBuf,
    size: u64,
}

#[derive(Default)]
struct Walk {
    files: Vec<File>,
    skipped: Vec<Skipped>,
    non_utf8: Vec<String>,
    /// Folders not entered: deeper than the walk's depth.
    too_deep: Vec<String>,
    /// The entry budget ran out.
    stopped: bool,
}

/// Walk `root` depth first in name order, folders at most `depth` below
/// it, while `budget` (entries, shared between walks) lasts.
fn walk(root: &Path, depth: usize, budget: &mut usize, w: &mut Walk) {
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((dir, prefix, d)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        let mut subdirs = Vec::new();
        for e in entries {
            if *budget == 0 {
                w.stopped = true;
                return;
            }
            *budget -= 1;
            let raw = e.file_name();
            let Some(name) = raw.to_str() else {
                w.non_utf8.push(format!("{prefix}{}", raw.to_string_lossy()));
                continue;
            };
            let rel = format!("{prefix}{name}");
            // `file_type` does not follow links (junctions included).
            let Ok(ft) = e.file_type() else { continue };
            if archive::hidden(name) {
                w.skipped.push(Skipped { entry: rel, reason: SkipReason::Hidden, detail: None });
            } else if ft.is_symlink() {
                w.skipped.push(Skipped { entry: rel, reason: SkipReason::Symlink, detail: None });
            } else if ft.is_dir() {
                if d < depth {
                    subdirs.push((e.path(), format!("{rel}/"), d + 1));
                } else {
                    w.too_deep.push(rel);
                }
            } else if ft.is_file() {
                let size = e.metadata().map_or(0, |m| m.len());
                w.files.push(File { rel, path: e.path(), size });
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
}

fn is_image(rel: &str) -> bool {
    archive::IMAGES.contains(&archive::ext_of(rel).as_str())
}

fn depth_of(rel: &str) -> usize {
    rel.matches('/').count()
}

/// An image file that may fill a missing image; smaller `key` wins.
struct Hit {
    key: (usize, usize, String),
    path: PathBuf,
    /// How the report names it.
    shown: String,
    size: u64,
}

/// Give images without pixels the bytes of the best hit with the same file
/// name (ignoring case). Returns what was filled and what failed.
fn fill(images: &mut [IrImage], hits: Vec<Hit>) -> (Vec<String>, Vec<String>) {
    let mut by_name: BTreeMap<String, Vec<Hit>> = BTreeMap::new();
    for h in hits {
        by_name.entry(archive::basename(&h.shown).to_lowercase()).or_default().push(h);
    }
    for v in by_name.values_mut() {
        v.sort_by(|a, b| a.key.cmp(&b.key));
    }
    let (mut filled, mut failed, mut total) = (Vec::new(), Vec::new(), 0u64);
    for img in images.iter_mut().filter(|i| i.data.is_empty()) {
        let keys: Vec<String> = [img.uri.as_deref(), Some(img.name.as_str())]
            .into_iter()
            .flatten()
            .map(|s| archive::basename(s).to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let Some(v) = keys.iter().find_map(|k| by_name.get(k)) else { continue };
        let h = &v[0];
        if h.size > MAX_IMAGE_BYTES {
            failed.push(format!("'{}': larger than {}", h.shown, archive::human(MAX_IMAGE_BYTES)));
            continue;
        }
        if total + h.size > MAX_TOTAL_IMAGE_BYTES {
            failed.push(format!("'{}': the images read would pass {}", h.shown, archive::human(MAX_TOTAL_IMAGE_BYTES)));
            continue;
        }
        match std::fs::read(&h.path) {
            Ok(bytes) => {
                total += bytes.len() as u64;
                if img.mime_type.is_empty() {
                    img.mime_type = IrImage::sniff_mime(&bytes).unwrap_or_else(|| archive::mime_from_ext(&h.shown)).to_string();
                }
                img.data = bytes;
                let more = if v.len() > 1 { format!(" (first of {} files with this name)", v.len()) } else { String::new() };
                filled.push(format!("'{}' from '{}'{more}", img.name, h.shown));
            }
            Err(e) => failed.push(format!("'{}': {e}", h.shown)),
        }
    }
    (filled, failed)
}

fn entry(category: Category, severity: Severity, code: &str, message: String) -> ReportEntry {
    ReportEntry { category, severity, code: code.into(), message }
}

fn fill_entries(filled: &[String], failed: &[String], place: &str) -> Vec<ReportEntry> {
    let mut v = Vec::new();
    if !filled.is_empty() {
        v.push(entry(
            Category::Converted,
            Severity::Low,
            "TEXTURES_FOUND_NEARBY",
            format!(
                "{} image(s) the importer did not find next to the model were found {place} by file name and embedded (any missing-image entry above refers to these): {}",
                filled.len(),
                archive::notes_list(filled)
            ),
        ));
    }
    if !failed.is_empty() {
        v.push(entry(
            Category::Dropped,
            Severity::Medium,
            "TEXTURE_UNREADABLE",
            format!("{} image file(s) matching a missing image could not be read: {}", failed.len(), archive::notes_list(failed)),
        ));
    }
    v
}

// ---------------------------------------------------------------- nearby

/// After an ordinary import of the model file `model`: fill images without
/// pixels from the model's folder tree, then from texture-like folders
/// beside it ([`TEXTURE_DIRS`]). Returns the report entries to append.
pub fn fill_nearby(scene: &mut IrScene, model: &Path) -> Vec<ReportEntry> {
    if !scene.images.iter().any(|i| i.data.is_empty()) {
        return Vec::new();
    }
    let Ok(model) = std::path::absolute(model) else { return Vec::new() };
    let Some(home) = model.parent() else { return Vec::new() };
    let mut roots: Vec<(PathBuf, String)> = vec![(home.to_path_buf(), String::new())];
    if let (Some(up), Some(own)) = (home.parent(), home.file_name().and_then(|o| o.to_str()))
        && let Ok(rd) = std::fs::read_dir(up)
    {
        let mut beside: Vec<(PathBuf, String)> = rd
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
            .filter_map(|e| {
                let n = e.file_name().to_str()?.to_string();
                (n.as_str() != own && TEXTURE_DIRS.contains(&n.to_lowercase().as_str())).then(|| (e.path(), format!("../{n}/")))
            })
            .collect();
        beside.sort();
        roots.extend(beside);
    }
    let (mut budget, mut stopped, mut hits) = (NEARBY_ENTRIES, false, Vec::new());
    for (ri, (root, prefix)) in roots.iter().enumerate() {
        let mut w = Walk::default();
        walk(root, NEARBY_DEPTH, &mut budget, &mut w);
        stopped |= w.stopped;
        hits.extend(w.files.into_iter().filter(|f| is_image(&f.rel)).map(|f| Hit {
            key: (ri, depth_of(&f.rel), f.rel.to_lowercase()),
            path: f.path,
            shown: format!("{prefix}{}", f.rel),
            size: f.size,
        }));
    }
    let (filled, failed) = fill(&mut scene.images, hits);
    let mut v = fill_entries(&filled, &failed, "in folders near the model");
    if stopped && scene.images.iter().any(|i| i.data.is_empty()) {
        v.push(entry(
            Category::Warning,
            Severity::Low,
            "TEXTURE_SEARCH_LIMIT",
            format!(
                "the search for missing textures near the model stopped after {NEARBY_ENTRIES} files and folders; put the textures next to the model, or open the download's folder itself"
            ),
        ));
    }
    v
}

/// Images filled by [`find_missing_in`]: (image index, the filled image).
pub type Filled = Vec<(usize, IrImage)>;

/// The scene's images without pixels that an image file in `dir` (walked
/// like an opened folder) fills by file name: (image index, the filled
/// image), and the report entries. The scene is not changed, so the caller
/// can apply them as one undoable step.
pub fn find_missing_in(scene: &IrScene, dir: &Path) -> Result<(Filled, Vec<ReportEntry>), String> {
    std::fs::read_dir(dir).map_err(|e| format!("the folder {} cannot be read: {e}", dir.display()))?;
    let mut w = Walk::default();
    let mut budget = FOLDER_ENTRIES;
    walk(dir, FOLDER_DEPTH, &mut budget, &mut w);
    let hits = w
        .files
        .into_iter()
        .filter(|f| is_image(&f.rel))
        .map(|f| Hit { key: (0, depth_of(&f.rel), f.rel.to_lowercase()), path: f.path, shown: f.rel, size: f.size })
        .collect();
    let mut images = scene.images.clone();
    let (filled, failed) = fill(&mut images, hits);
    let changed = images.into_iter().enumerate().filter(|(i, img)| scene.images[*i].data.is_empty() && !img.data.is_empty()).collect();
    let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut v = fill_entries(&filled, &failed, &format!("in the folder '{name}'"));
    if w.stopped {
        v.push(entry(Category::Warning, Severity::Low, "TEXTURE_SEARCH_LIMIT", format!("the search stopped after {FOLDER_ENTRIES} files and folders; choose the textures' own folder")));
    }
    Ok((changed, v))
}

// ---------------------------------------------------------------- folders

fn scan(reg: &Registry, dir: &Path) -> Result<(Listing, Walk), String> {
    std::fs::read_dir(dir).map_err(|e| format!("the folder {} cannot be read: {e}", dir.display()))?;
    let mut w = Walk::default();
    let mut budget = FOLDER_ENTRIES;
    walk(dir, FOLDER_DEPTH, &mut budget, &mut w);
    let exts = archive::model_extensions(reg);
    let mut candidates: Vec<Candidate> = w
        .files
        .iter()
        .filter_map(|f| {
            let format = archive::ext_of(&f.rel);
            (!archive::ARCHIVE_EXTENSIONS.contains(&format.as_str()) && exts.contains(&format)).then(|| Candidate { entry: f.rel.clone(), format, size: f.size })
        })
        .collect();
    candidates.sort_by_cached_key(|c| archive::rank(&c.entry, &c.format));
    let listing = Listing {
        candidates,
        skipped: w.skipped.clone(),
        files: w.files.len(),
        bytes: w.files.iter().map(|f| f.size).sum(),
        nested: Vec::new(),
        non_utf8: w.non_utf8.clone(),
    };
    Ok((listing, w))
}

/// The model files in folder `dir`, best first by the archive rule.
pub fn list(reg: &Registry, dir: &Path) -> Result<Listing, String> {
    scan(reg, dir).map(|(l, _)| l)
}

fn head_entries(name: &str, l: &Listing, w: &Walk, chosen: Option<(&Candidate, bool)>) -> Vec<ReportEntry> {
    let mut v = Vec::new();
    if let Some((c, by_caller)) = chosen {
        let how = if by_caller {
            "chosen by the caller"
        } else {
            "chosen by the archive rule (richest rig format, then the shallowest folder, then scene.*, then the path)"
        };
        v.push(entry(
            Category::Read,
            Severity::Info,
            "FOLDER_MODEL_IMPORTED",
            format!("'{}' ({}, {}) imported from the folder '{name}' ({} files, {}); {how}", c.entry, c.format, archive::human(c.size), l.files, archive::human(l.bytes)),
        ));
        let others: Vec<String> = l.candidates.iter().filter(|o| o.entry != c.entry).map(|o| o.entry.clone()).collect();
        if !others.is_empty() {
            v.push(entry(
                Category::Dropped,
                Severity::Low,
                "FOLDER_OTHER_MODELS",
                format!(
                    "{} other model file(s) in the folder were not imported: {}; choose one in Studio's picker, or open the file itself",
                    others.len(),
                    archive::names(&others)
                ),
            ));
        }
    }
    let mut by_reason: BTreeMap<SkipReason, Vec<String>> = BTreeMap::new();
    for s in &l.skipped {
        by_reason.entry(s.reason).or_default().push(s.entry.clone());
    }
    for (reason, list) in by_reason {
        let what = if reason == SkipReason::Symlink {
            "symbolic links and junctions were not followed"
        } else {
            "hidden or system entries (dot files, __MACOSX, Thumbs.db, desktop.ini) were ignored"
        };
        v.push(entry(Category::Read, Severity::Info, "FOLDER_SKIPPED", format!("{} entr{}: {what}: {}", list.len(), if list.len() == 1 { "y" } else { "ies" }, archive::names(&list))));
    }
    if !l.non_utf8.is_empty() {
        v.push(entry(
            Category::Warning,
            Severity::Low,
            "FOLDER_NAMES_NOT_UTF8",
            format!("{} file name(s) are not valid Unicode and were not used: {}", l.non_utf8.len(), archive::names(&l.non_utf8)),
        ));
    }
    if w.stopped || !w.too_deep.is_empty() {
        let mut why = Vec::new();
        if w.stopped {
            why.push(format!("the walk stopped after {FOLDER_ENTRIES} files and folders"));
        }
        if !w.too_deep.is_empty() {
            why.push(format!("{} folder(s) more than {FOLDER_DEPTH} levels deep were not entered: {}", w.too_deep.len(), archive::names(&w.too_deep)));
        }
        v.push(entry(Category::Warning, Severity::Medium, "FOLDER_LIMIT", format!("{}; open the model's own folder instead", why.join("; "))));
    }
    v
}

/// Import a model from folder `dir` (see the module docs): `entry` (a
/// [`Candidate::entry`]), or the rule's best candidate. `importer` and
/// `options_json` apply to that model. The report starts with the
/// folder's entries (`FOLDER_*`).
pub fn import_folder(
    reg: &Registry,
    dir: &Path,
    entry_wanted: Option<&str>,
    importer: Option<&str>,
    options_json: Option<&str>,
) -> Result<(IrScene, FidelityReport, String), (String, Option<FidelityReport>)> {
    let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
    let fail = |head: Vec<ReportEntry>, code: &str, msg: String| {
        let mut rep = FidelityReport::new("import", ADAPTER);
        rep.entries = head;
        rep.push(Category::Error, Severity::High, code, msg.clone());
        (msg, Some(rep))
    };
    let (listing, w) = scan(reg, dir).map_err(|m| fail(Vec::new(), "FOLDER_UNREADABLE", m))?;
    let (ci, by_caller) = match entry_wanted {
        Some(want) => match archive::find(&listing, want) {
            Ok(i) => (i, true),
            Err((_, msg)) => return Err(fail(head_entries(&name, &listing, &w, None), "FOLDER_ENTRY_NOT_FOUND", msg.replace("the archive", "the folder"))),
        },
        None if listing.candidates.is_empty() => {
            let msg = format!("the folder '{name}' has no model file an importer reads ({} files looked at)", listing.files);
            return Err(fail(head_entries(&name, &listing, &w, None), "FOLDER_NO_MODEL", msg));
        }
        None => (0, false),
    };
    let cand = listing.candidates[ci].clone();
    let model = cand.entry.split('/').fold(dir.to_path_buf(), |p, c| p.join(c));
    let home = cand.entry.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
    let head = head_entries(&name, &listing, &w, Some((&cand, by_caller)));
    match import_plain(reg, &model, importer, options_json) {
        Ok((mut scene, mut rep, plugin)) => {
            let hits = w
                .files
                .into_iter()
                .filter(|f| is_image(&f.rel))
                .map(|f| Hit { key: (usize::from(!f.rel.starts_with(&home)), depth_of(&f.rel), f.rel.to_lowercase()), path: f.path, shown: f.rel, size: f.size })
                .collect();
            let (filled, failed) = fill(&mut scene.images, hits);
            rep.entries.splice(0..0, head);
            rep.entries.extend(fill_entries(&filled, &failed, "elsewhere in the folder"));
            Ok((scene, rep, plugin))
        }
        Err((msg, rep)) => {
            let mut rep = rep.unwrap_or_else(|| FidelityReport::new("import", ADAPTER));
            rep.entries.splice(0..0, head);
            Err((msg, Some(rep)))
        }
    }
}

#[cfg(test)]
#[path = "folder_tests.rs"]
mod tests;
