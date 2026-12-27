//! Native project format `.bonewrite` (ADR-0004, spec §10).
//!
//! Container (ZIP, STORED entries, fixed timestamps, sorted entry order):
//! ```text
//! manifest.json            format id, schema_version, app_version, buffer index
//! scene.json               IrScene with large arrays replaced by buffer refs
//! buffers/<blake3>.bin     little-endian typed arrays (content-addressed)
//! ```
//! The same scene always produces byte-identical files (golden-testable).
//! Unknown JSON fields found on load are reported as `Dropped` entries in
//! the load report — never silently discarded (spec §10.2).

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, Write};
use std::path::Path;

use bw_core::naming::PROJECT_FORMAT_ID;
use bw_core::FidelityReport;
use bw_ir::{Influence, IrScene, SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;

mod buffers;
use buffers::{BufferStore, Dtype};
mod skeleton_file;
pub use skeleton_file::{
    SKELETON_FILE_VERSION, SavedFacing, SourceBounds, load_skeleton, save_skeleton, save_skeleton_with_facing, skeleton_source_bounds, skeleton_source_facing,
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Refuse to read archives whose total uncompressed size exceeds this
/// (zip-bomb guard). 8 GiB.
pub const MAX_TOTAL_UNCOMPRESSED: u64 = 8 << 30;

#[derive(Debug)]
pub enum ProjectError {
    Io(std::io::Error),
    Zip(String),
    Json(String),
    Format(String),
    UnsupportedVersion(String),
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Zip(e) => write!(f, "zip: {e}"),
            Self::Json(e) => write!(f, "json: {e}"),
            Self::Format(e) => write!(f, "format: {e}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported schema_version {v} (this build reads {SCHEMA_VERSION})"),
        }
    }
}
impl std::error::Error for ProjectError {}
impl From<std::io::Error> for ProjectError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<zip::result::ZipError> for ProjectError {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Zip(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub schema_version: String,
    pub app_version: String,
    /// "mesh/<id>/<field>" -> buffer descriptor.
    pub buffers: BTreeMap<String, BufferRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferRef {
    pub hash: String,
    pub dtype: Dtype,
    pub count: u64,
}

// ------------------------------------------------------------------ save

/// Serialize a scene to `.bonewrite` bytes (deterministic).
pub fn save_to_bytes(scene: &IrScene) -> Result<Vec<u8>, ProjectError> {
    let mut stripped = scene.clone();
    let mut store = BufferStore::default();
    let mut index = BTreeMap::new();

    for m in stripped.meshes.iter_mut() {
        let p = format!("mesh/{}", m.id);
        index.insert(format!("{p}/positions"), store.put_f32(Dtype::F32x3, flat3(&std::mem::take(&mut m.positions))));
        index.insert(format!("{p}/indices"), store.put_u32(std::mem::take(&mut m.indices)));
        if !m.normals.is_empty() {
            index.insert(format!("{p}/normals"), store.put_f32(Dtype::F32x3, flat3(&std::mem::take(&mut m.normals))));
        }
        if !m.tangents.is_empty() {
            index.insert(format!("{p}/tangents"), store.put_f32(Dtype::F32x4, flat4(&std::mem::take(&mut m.tangents))));
        }
        for (k, uv) in std::mem::take(&mut m.uvs).into_iter().enumerate() {
            index.insert(format!("{p}/uv{k}"), store.put_f32(Dtype::F32x2, uv.into_iter().flatten().collect()));
        }
        for (k, c) in std::mem::take(&mut m.colors).into_iter().enumerate() {
            index.insert(format!("{p}/color{k}"), store.put_f32(Dtype::F32x4, flat4(&c)));
        }
        for (k, bs) in m.blend_shapes.iter_mut().enumerate() {
            index.insert(format!("{p}/morph{k}/positions"), store.put_f32(Dtype::F32x3, flat3(&std::mem::take(&mut bs.position_deltas))));
            if let Some(nd) = bs.normal_deltas.as_mut() {
                index.insert(format!("{p}/morph{k}/normals"), store.put_f32(Dtype::F32x3, flat3(&std::mem::take(nd))));
            }
        }
        if let Some(skin) = m.skin.as_mut() {
            let infl = std::mem::take(&mut skin.influences_per_vertex);
            let counts: Vec<u32> = infl.iter().map(|v| v.len() as u32).collect();
            let bones: Vec<u32> = infl.iter().flatten().map(|i| i.bone_index).collect();
            let weights: Vec<f32> = infl.iter().flatten().map(|i| i.weight).collect();
            index.insert(format!("{p}/skin/counts"), store.put_u32(counts));
            index.insert(format!("{p}/skin/bones"), store.put_u32(bones));
            index.insert(format!("{p}/skin/weights"), store.put_f32(Dtype::F32, weights));
        }
    }
    // Schema 1.4: encoded image bytes and animation keys live in buffers too.
    for (i, img) in stripped.images.iter_mut().enumerate() {
        if !img.data.is_empty() {
            index.insert(format!("image/{i}"), store.put_bytes(std::mem::take(&mut img.data)));
        }
    }
    for (c, clip) in stripped.animations.iter_mut().enumerate() {
        for (k, ch) in clip.channels.iter_mut().enumerate() {
            index.insert(format!("anim/{c}/{k}/times"), store.put_f32(Dtype::F32, std::mem::take(&mut ch.times)));
            index.insert(format!("anim/{c}/{k}/values"), store.put_f32(Dtype::F32, std::mem::take(&mut ch.values)));
        }
    }

    let manifest = Manifest {
        format: PROJECT_FORMAT_ID.to_string(),
        schema_version: SCHEMA_VERSION.to_string(),
        app_version: APP_VERSION.to_string(),
        buffers: index,
    };
    let scene_json = serde_json::to_vec_pretty(&stripped).map_err(|e| ProjectError::Json(e.to_string()))?;
    let manifest_json = serde_json::to_vec_pretty(&manifest).map_err(|e| ProjectError::Json(e.to_string()))?;

    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut out);
        let opts = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        zw.start_file("manifest.json", opts)?;
        zw.write_all(&manifest_json)?;
        zw.start_file("scene.json", opts)?;
        zw.write_all(&scene_json)?;
        for (hash, bytes) in store.blobs() {
            zw.start_file(format!("buffers/{hash}.bin"), opts)?;
            zw.write_all(bytes)?;
        }
        zw.finish()?;
    }
    Ok(out.into_inner())
}

/// Save atomically (temp file + rename).
pub fn save(scene: &IrScene, path: &Path) -> Result<(), ProjectError> {
    let bytes = save_to_bytes(scene)?;
    let tmp = path.with_extension("bonewrite.tmp");
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        // Never leave a half-written temp file behind; `path` is untouched.
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

// ------------------------------------------------------------------ load

pub fn load(path: &Path) -> Result<(IrScene, FidelityReport), ProjectError> {
    // Bound the allocation before reading: the zip-bomb guard below only
    // sees declared sizes once the archive is in memory.
    let size = std::fs::metadata(path)?.len();
    if size > MAX_TOTAL_UNCOMPRESSED {
        return Err(ProjectError::Format(format!("project file is {size} bytes (limit {MAX_TOTAL_UNCOMPRESSED})")));
    }
    let bytes = std::fs::read(path)?;
    load_from_bytes(&bytes)
}

pub fn load_from_bytes(bytes: &[u8]) -> Result<(IrScene, FidelityReport), ProjectError> {
    load_from_reader(Cursor::new(bytes))
}

/// Largest allocation made up front for an entry; the buffer grows beyond
/// this only as real bytes arrive (a lying size field cannot reserve more).
const PREALLOC_CAP: u64 = 16 << 20;

fn read_entry<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Result<Vec<u8>, ProjectError> {
    let f = zip.by_name(name).map_err(|e| ProjectError::Format(format!("missing {name}: {e}")))?;
    let declared = f.size();
    let mut buf = Vec::with_capacity(declared.min(PREALLOC_CAP) as usize);
    // Never read more than the entry declares (+1 to notice a lie).
    f.take(declared.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > declared {
        return Err(ProjectError::Format(format!("{name} is larger than its declared size {declared} (corrupt file)")));
    }
    Ok(buf)
}

/// Archive-level checks shared by load and [`verify_archive`]: the zip-bomb
/// guard and duplicate entry names. Returns the entry names in order.
fn check_archive<R: Read + Seek>(zip: &mut zip::ZipArchive<R>) -> Result<Vec<String>, ProjectError> {
    let mut total: u64 = 0;
    let mut names = Vec::with_capacity(zip.len());
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i)?;
        total = total.saturating_add(f.size());
        let name = f.name().map(|n| n.into_owned()).unwrap_or_default();
        if !seen.insert(name.clone()) {
            return Err(ProjectError::Format(format!("duplicate archive entry {name:?} (ambiguous, refusing to guess)")));
        }
        names.push(name);
    }
    if total > MAX_TOTAL_UNCOMPRESSED {
        return Err(ProjectError::Format(format!("archive expands to {total} bytes (limit {MAX_TOTAL_UNCOMPRESSED})")));
    }
    Ok(names)
}

fn read_manifest<R: Read + Seek>(zip: &mut zip::ZipArchive<R>) -> Result<Manifest, ProjectError> {
    let manifest_raw = read_entry(zip, "manifest.json")?;
    let manifest: Manifest = serde_json::from_slice(&manifest_raw).map_err(|e| ProjectError::Json(format!("manifest.json: {e}")))?;
    if manifest.format != PROJECT_FORMAT_ID {
        return Err(ProjectError::Format(format!("not a {PROJECT_FORMAT_ID} file (format '{}')", manifest.format)));
    }
    Ok(manifest)
}

/// Cheap integrity probe (no scene decoding): the file is a readable
/// archive within the size limits and its manifest names this format and a
/// readable schema major. Used to vet autosaves before offering them.
pub fn verify_archive(path: &Path) -> Result<(), ProjectError> {
    let size = std::fs::metadata(path)?.len();
    if size > MAX_TOTAL_UNCOMPRESSED {
        return Err(ProjectError::Format(format!("project file is {size} bytes (limit {MAX_TOTAL_UNCOMPRESSED})")));
    }
    let mut zip = open_archive(std::fs::File::open(path)?)?;
    check_archive(&mut zip)?;
    let manifest = read_manifest(&mut zip)?;
    let (major, _) = parse_version(&manifest.schema_version).ok_or_else(|| ProjectError::UnsupportedVersion(manifest.schema_version.clone()))?;
    if Some(major) != parse_version(SCHEMA_VERSION).map(|v| v.0) {
        return Err(ProjectError::UnsupportedVersion(manifest.schema_version));
    }
    zip.by_name("scene.json").map_err(|e| ProjectError::Format(format!("missing scene.json: {e}")))?;
    Ok(())
}

/// Optional scene sections: damage here costs that section, not the project.
fn drop_damaged_sections(v: &mut serde_json::Value) -> Vec<(&'static str, String)> {
    fn probe<T: serde::de::DeserializeOwned>(o: &mut serde_json::Map<String, serde_json::Value>, key: &'static str, out: &mut Vec<(&'static str, String)>) {
        let err = match o.get(key) {
            Some(val) => serde_json::from_value::<T>(val.clone()).err(),
            None => None,
        };
        if let Some(e) = err {
            o.remove(key);
            out.push((key, e.to_string()));
        }
    }
    let mut out = Vec::new();
    if let Some(o) = v.as_object_mut() {
        probe::<bw_ir::IrExtensionBag>(o, "extensions", &mut out);
        probe::<Vec<bw_ir::IrDiagnostic>>(o, "diagnostics", &mut out);
        probe::<bw_ir::SourceMetadata>(o, "source_metadata", &mut out);
        probe::<Vec<bw_ir::IrAnimationClip>>(o, "animations", &mut out);
    }
    out
}

/// Report a damaged optional buffer instead of failing the whole load.
fn damaged_optional(res: Result<Option<Vec<u8>>, ProjectError>, what: &str, report: &mut FidelityReport) -> Option<Vec<u8>> {
    match res {
        Ok(b) => b,
        Err(e) => {
            report.dropped("PROJECT_BUFFER_DAMAGED", format!("{what} was damaged and not loaded: {e}"));
            None
        }
    }
}

/// Keep `v` only when it has exactly one entry per vertex.
fn fit<T>(v: Vec<T>, vertices: usize, what: &str, report: &mut FidelityReport) -> Option<Vec<T>> {
    if v.len() == vertices {
        return Some(v);
    }
    report.dropped("PROJECT_BUFFER_DAMAGED", format!("{what} has {} entries for {vertices} vertices and was not loaded", v.len()));
    None
}

/// Entry count the end-of-central-directory record declares (`None` when it
/// cannot be found or is a zip64 marker). The zip reader keeps one entry per
/// name, so a smaller `ZipArchive::len()` means duplicate names.
fn declared_entries<R: Read + Seek>(r: &mut R) -> Option<u64> {
    use std::io::SeekFrom;
    let end = r.seek(SeekFrom::End(0)).ok()?;
    let take = end.min(22 + 65_535);
    r.seek(SeekFrom::Start(end - take)).ok()?;
    let mut tail = vec![0u8; take as usize];
    r.read_exact(&mut tail).ok()?;
    r.seek(SeekFrom::Start(0)).ok()?;
    let at = (0..tail.len().checked_sub(22)? + 1).rev().find(|&i| tail[i..i + 4] == *b"PK\x05\x06")?;
    let n = u16::from_le_bytes([tail[at + 10], tail[at + 11]]);
    (n != u16::MAX).then_some(u64::from(n))
}

fn open_archive<R: Read + Seek>(mut r: R) -> Result<zip::ZipArchive<R>, ProjectError> {
    let declared = declared_entries(&mut r);
    let zip = zip::ZipArchive::new(r)?;
    if let Some(n) = declared
        && n != zip.len() as u64
    {
        return Err(ProjectError::Format(format!("archive lists {n} entries but {} are distinct (duplicate entry names; refusing to guess)", zip.len())));
    }
    Ok(zip)
}

fn load_from_reader<R: Read + Seek>(r: R) -> Result<(IrScene, FidelityReport), ProjectError> {
    let mut zip = open_archive(r)?;
    let names = check_archive(&mut zip)?;
    let mut report = FidelityReport::new("project_load", format!("bw_project@{APP_VERSION}"));

    let manifest = read_manifest(&mut zip)?;
    // Entries this build does not read are reported, never silently ignored
    // (this includes path-like names such as `../x`; nothing is extracted).
    let known: std::collections::BTreeSet<String> = ["manifest.json".to_string(), "scene.json".to_string()]
        .into_iter()
        .chain(manifest.buffers.values().map(|b| format!("buffers/{}.bin", b.hash)))
        .collect();
    for n in names.iter().filter(|n| !known.contains(*n) && !n.ends_with('/')) {
        report.dropped("PROJECT_UNKNOWN_ENTRY", format!("archive entry {n:?} is not part of this format and was not loaded"));
    }
    let scene_raw = read_entry(&mut zip, "scene.json")?;
    let mut scene_value: serde_json::Value =
        serde_json::from_slice(&scene_raw).map_err(|e| ProjectError::Json(format!("scene.json: {e}")))?;
    migrate(&manifest.schema_version, &mut scene_value, &mut report)?;
    let mut scene: IrScene = match serde_json::from_value(scene_value.clone()) {
        Ok(s) => s,
        Err(first) => {
            let removed = drop_damaged_sections(&mut scene_value);
            let retry = if removed.is_empty() { None } else { serde_json::from_value::<IrScene>(scene_value.clone()).ok() };
            let Some(s) = retry else { return Err(ProjectError::Json(format!("scene.json: {first}"))) };
            for (key, why) in removed {
                report.dropped("PROJECT_SECTION_DAMAGED", format!("optional section '{key}' was damaged and not loaded: {why}"));
            }
            s
        }
    };
    report_unknown_fields(&scene_value, &serde_json::to_value(&scene).unwrap_or_default(), "", &mut report);

    // Buffers. `used` tracks manifest keys that were consumed.
    let mut used: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut get = |key: &str, want: Dtype, required: bool| -> Result<Option<Vec<u8>>, ProjectError> {
        let Some(r) = manifest.buffers.get(key) else {
            return if required { Err(ProjectError::Format(format!("buffer {key} is missing from the manifest"))) } else { Ok(None) };
        };
        used.insert(key.to_string());
        if r.dtype != want {
            return Err(ProjectError::Format(format!("buffer {key} dtype {:?}, expected {want:?}", r.dtype)));
        }
        if !r.hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(ProjectError::Format(format!("buffer {key} has an invalid hash")));
        }
        let bytes = read_entry(&mut zip, &format!("buffers/{}.bin", r.hash))?;
        if blake3::hash(&bytes).to_hex().as_str() != r.hash {
            return Err(ProjectError::Format(format!("buffer {key} hash mismatch (corrupt file)")));
        }
        let expect = r.count.checked_mul(want.byte_size()).ok_or_else(|| ProjectError::Format(format!("buffer {key} count {} is absurd", r.count)))?;
        if bytes.len() as u64 != expect {
            return Err(ProjectError::Format(format!("buffer {key} size {} != {} x {}", bytes.len(), r.count, want.byte_size())));
        }
        Ok(Some(bytes))
    };

    for m in scene.meshes.iter_mut() {
        let p = format!("mesh/{}", m.id);
        // Required geometry: a missing or damaged buffer fails the load
        // (the mesh cannot be reconstructed), it never becomes an empty mesh.
        m.positions = unflat3(&buffers::to_f32(&get(&format!("{p}/positions"), Dtype::F32x3, true)?.unwrap_or_default()));
        let nv = m.positions.len();
        m.indices = buffers::to_u32(&get(&format!("{p}/indices"), Dtype::U32, true)?.unwrap_or_default());
        if let Some(bad) = m.indices.iter().find(|&&i| i as usize >= nv) {
            return Err(ProjectError::Format(format!("mesh {} index {bad} is out of range ({nv} vertices)", m.id)));
        }
        // Optional vertex attributes: damage drops the attribute and says so.
        let what = format!("mesh {} normals", m.id);
        if let Some(b) = damaged_optional(get(&format!("{p}/normals"), Dtype::F32x3, false), &what, &mut report)
            && let Some(v) = fit(unflat3(&buffers::to_f32(&b)), nv, &what, &mut report)
        {
            m.normals = v;
        }
        let what = format!("mesh {} tangents", m.id);
        if let Some(b) = damaged_optional(get(&format!("{p}/tangents"), Dtype::F32x4, false), &what, &mut report)
            && let Some(v) = fit(unflat4(&buffers::to_f32(&b)), nv, &what, &mut report)
        {
            m.tangents = v;
        }
        let mut k = 0;
        while manifest.buffers.contains_key(&format!("{p}/uv{k}")) {
            let what = format!("mesh {} uv set {k}", m.id);
            let b = damaged_optional(get(&format!("{p}/uv{k}"), Dtype::F32x2, false), &what, &mut report);
            match b.and_then(|b| fit(buffers::to_f32(&b).as_chunks::<2>().0.to_vec(), nv, &what, &mut report)) {
                Some(v) => m.uvs.push(v),
                None => {
                    report.dropped("PROJECT_BUFFER_DAMAGED", format!("mesh {} uv sets from {k} on were not loaded (set order must stay stable)", m.id));
                    break;
                }
            }
            k += 1;
        }
        let mut k = 0;
        while manifest.buffers.contains_key(&format!("{p}/color{k}")) {
            let what = format!("mesh {} color set {k}", m.id);
            let b = damaged_optional(get(&format!("{p}/color{k}"), Dtype::F32x4, false), &what, &mut report);
            match b.and_then(|b| fit(unflat4(&buffers::to_f32(&b)), nv, &what, &mut report)) {
                Some(v) => m.colors.push(v),
                None => {
                    report.dropped("PROJECT_BUFFER_DAMAGED", format!("mesh {} color sets from {k} on were not loaded (set order must stay stable)", m.id));
                    break;
                }
            }
            k += 1;
        }
        for (k, bs) in m.blend_shapes.iter_mut().enumerate() {
            bs.position_deltas = unflat3(&buffers::to_f32(&get(&format!("{p}/morph{k}/positions"), Dtype::F32x3, true)?.unwrap_or_default()));
            if bs.position_deltas.len() != nv {
                return Err(ProjectError::Format(format!("mesh {} blend shape {k} has {} deltas for {nv} vertices", m.id, bs.position_deltas.len())));
            }
            if bs.normal_deltas.is_some() {
                let what = format!("mesh {} blend shape {k} normal deltas", m.id);
                let b = damaged_optional(get(&format!("{p}/morph{k}/normals"), Dtype::F32x3, true), &what, &mut report);
                bs.normal_deltas = b.and_then(|b| fit(unflat3(&buffers::to_f32(&b)), nv, &what, &mut report));
            }
        }
        if let Some(skin) = m.skin.as_mut() {
            let counts = buffers::to_u32(&get(&format!("{p}/skin/counts"), Dtype::U32, true)?.unwrap_or_default());
            let bones = buffers::to_u32(&get(&format!("{p}/skin/bones"), Dtype::U32, true)?.unwrap_or_default());
            let weights = buffers::to_f32(&get(&format!("{p}/skin/weights"), Dtype::F32, true)?.unwrap_or_default());
            let total: u64 = counts.iter().map(|&c| u64::from(c)).sum();
            if total != bones.len() as u64 || bones.len() != weights.len() || counts.len() != nv {
                return Err(ProjectError::Format(format!("mesh {} skin buffers inconsistent", m.id)));
            }
            let mut at = 0usize;
            skin.influences_per_vertex = counts
                .iter()
                .map(|&c| {
                    let v = (at..at + c as usize).map(|i| Influence { bone_index: bones[i], weight: weights[i] }).collect();
                    at += c as usize;
                    v
                })
                .collect();
        }
    }
    for (i, img) in scene.images.iter_mut().enumerate() {
        let what = format!("image {i} '{}'", img.name);
        if let Some(b) = damaged_optional(get(&format!("image/{i}"), Dtype::U8, false), &what, &mut report) {
            img.data = b;
        }
    }
    for (c, clip) in scene.animations.iter_mut().enumerate() {
        let mut kept = Vec::with_capacity(clip.channels.len());
        for (k, mut ch) in std::mem::take(&mut clip.channels).into_iter().enumerate() {
            let what = format!("animation '{}' channel {k}", clip.name);
            let times = damaged_optional(get(&format!("anim/{c}/{k}/times"), Dtype::F32, true), &what, &mut report);
            let values = damaged_optional(get(&format!("anim/{c}/{k}/values"), Dtype::F32, true), &what, &mut report);
            let (Some(t), Some(v)) = (times, values) else {
                report.dropped("PROJECT_BUFFER_DAMAGED", format!("{what} keys could not be read; the channel was not loaded"));
                continue;
            };
            ch.times = buffers::to_f32(&t);
            ch.values = buffers::to_f32(&v);
            if let Some(p) = ch.problem() {
                report.dropped("PROJECT_BUFFER_DAMAGED", format!("{what} {p}; the channel was not loaded"));
                continue;
            }
            kept.push(ch);
        }
        clip.channels = kept;
    }
    for key in manifest.buffers.keys().filter(|k| !used.contains(*k)) {
        report.dropped("PROJECT_BUFFER_UNUSED", format!("manifest buffer '{key}' belongs to no mesh feature of this scene and was not loaded"));
    }
    report.read("PROJECT_LOADED", format!("{} meshes, {} skeletons", scene.meshes.len(), scene.skeletons.len()));
    Ok((scene, report))
}

/// Schema migrations (spec §10.2). Each step is a pure JSON->JSON function.
/// Newer majors are refused, never guessed.
fn migrate(version: &str, scene: &mut serde_json::Value, report: &mut FidelityReport) -> Result<(), ProjectError> {
    let (major, minor) = parse_version(version).ok_or_else(|| ProjectError::UnsupportedVersion(version.to_string()))?;
    let (cur_major, cur_minor) = parse_version(SCHEMA_VERSION).expect("valid const");
    if major != cur_major {
        return Err(ProjectError::UnsupportedVersion(version.to_string()));
    }
    if minor > cur_minor {
        report.warning(
            "PROJECT_NEWER_MINOR",
            format!("project schema {version} is newer than {SCHEMA_VERSION}; unknown fields are reported below"),
        );
    }
    if minor < 1 {
        migrate_1_0_to_1_1(scene, report);
    }
    if minor < 4 {
        migrate_1_3_to_1_4(scene, report);
    }
    if minor < cur_minor
        && let Some(o) = scene.as_object_mut()
    {
        o.insert("schema_version".into(), SCHEMA_VERSION.into());
        report.converted("PROJECT_MIGRATED", format!("project schema {version} migrated to {SCHEMA_VERSION}"));
    }
    Ok(())
}

/// 1.0 → 1.1: constraints become typed (ADR-0018). 1.0 stored them as
/// opaque JSON and had an unused `mech_joints` list; both move verbatim to
/// `rig.opaque_constraints` (kept and reported, never reinterpreted).
fn migrate_1_0_to_1_1(scene: &mut serde_json::Value, report: &mut FidelityReport) {
    use serde_json::Value;
    let Some(rig) = scene.get_mut("rig").and_then(Value::as_object_mut) else { return };
    let mut opaque: Vec<Value> = Vec::new();
    if let Some(Value::Array(c)) = rig.remove("constraints") {
        opaque.extend(c);
    }
    if let Some(Value::Array(m)) = rig.remove("mech_joints") {
        opaque.extend(m.into_iter().map(|j| serde_json::json!({ "legacy": "mech_joint", "record": j })));
    }
    if !opaque.is_empty() {
        report.warning(
            "PROJECT_CONSTRAINTS_OPAQUE",
            format!("{} schema-1.0 constraint/mechanical-joint record(s) kept as opaque data; recreate them as typed constraints to evaluate them", opaque.len()),
        );
        rig.insert("opaque_constraints".into(), Value::Array(opaque));
    }
}

/// 1.3 → 1.4: animation channels become typed (ADR-0049). 1.3 stored them
/// as opaque JSON (no 1.3 producer wrote any); leftovers move verbatim to
/// the `bonewrite:legacy_animation_channels` extension, keyed by clip name,
/// kept and reported, never reinterpreted.
fn migrate_1_3_to_1_4(scene: &mut serde_json::Value, report: &mut FidelityReport) {
    use serde_json::Value;
    let Some(o) = scene.as_object_mut() else { return };
    let mut legacy = serde_json::Map::new();
    if let Some(Value::Array(clips)) = o.get_mut("animations") {
        for (i, clip) in clips.iter_mut().enumerate() {
            let Some(c) = clip.as_object_mut() else { continue };
            let name = c.get("name").and_then(Value::as_str).map_or_else(|| format!("clip{i}"), str::to_string);
            if let Some(Value::Array(ch)) = c.get_mut("channels")
                && !ch.is_empty()
            {
                legacy.insert(format!("{i}:{name}"), Value::Array(std::mem::take(ch)));
            }
        }
    }
    if legacy.is_empty() {
        return;
    }
    report.warning(
        "PROJECT_ANIMATION_OPAQUE",
        format!("{} schema-1.3 animation clip(s) had opaque channels; kept as extension 'bonewrite:legacy_animation_channels'", legacy.len()),
    );
    let ext = o.entry("extensions").or_insert_with(|| serde_json::json!({ "data": {} }));
    if let Some(e) = ext.as_object_mut() {
        e.entry("data").or_insert_with(|| serde_json::json!({}));
    }
    match ext.get_mut("data").and_then(Value::as_object_mut) {
        Some(data) => {
            data.insert("bonewrite:legacy_animation_channels".into(), Value::Object(legacy));
        }
        None => report.dropped("PROJECT_ANIMATION_OPAQUE", "the extension section is damaged, so the opaque schema-1.3 animation channels could not be kept"),
    }
}

fn parse_version(v: &str) -> Option<(u32, u32)> {
    let (a, b) = v.split_once('.')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Report JSON object keys present in `orig` but absent after a typed
/// round trip (i.e. fields this build does not understand).
fn report_unknown_fields(orig: &serde_json::Value, typed: &serde_json::Value, path: &str, report: &mut FidelityReport) {
    use serde_json::Value;
    match (orig, typed) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in a {
                let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match b.get(k) {
                    None => report.dropped("PROJECT_UNKNOWN_FIELD", format!("unknown field '{p}' is not understood by this build and was not loaded")),
                    Some(tv) => report_unknown_fields(v, tv, &p, report),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                report_unknown_fields(x, y, &format!("{path}[{i}]"), report);
            }
        }
        _ => {}
    }
}

fn flat3(v: &[[f32; 3]]) -> Vec<f32> {
    v.iter().flatten().copied().collect()
}
fn flat4(v: &[[f32; 4]]) -> Vec<f32> {
    v.iter().flatten().copied().collect()
}
fn unflat3(v: &[f32]) -> Vec<[f32; 3]> {
    v.as_chunks::<3>().0.to_vec()
}
fn unflat4(v: &[f32]) -> Vec<[f32; 4]> {
    v.as_chunks::<4>().0.to_vec()
}

#[cfg(test)]
mod tests;
