//! Opening `.zip` and `.rar` model archives (ADR-0070, ADR-0077).
//!
//! Sketchfab, CGTrader and similar downloads are a ZIP of a model file plus
//! its textures and sidecars (`scene.gltf` + `scene.bin` + `textures/`, or
//! `source/<name>.fbx` + `textures/`, sometimes a second ZIP inside
//! `source/`). [`import_zip`] finds the model files, picks one by a
//! deterministic rule ([`rank`]) or by the caller's choice, extracts that
//! archive level into a private temporary folder, imports the model through
//! the ordinary registry path (so sidecars resolve exactly as next to a
//! file on disk), embeds images the importer could not find next to the
//! model from elsewhere in the archive by file name, deletes the folder and
//! reports every choice, skipped entry and limit.
//!
//! The archives are untrusted downloads:
//! * an entry with `..`, an absolute path, a drive letter or a NUL byte
//!   refuses the whole archive (nothing is extracted);
//! * symbolic links, hidden and `__MACOSX` entries, executables and
//!   scripts, encrypted entries, unsupported compression, names Windows
//!   cannot store and duplicate names are skipped and reported, never
//!   written;
//! * the entry count, the total uncompressed size, each entry's size and
//!   its compression ratio are capped ([`Limits`]); the bytes actually
//!   inflated are counted too, so a header that lies does not help;
//! * nested `.zip` and `.rar` archives are opened up to [`MAX_NESTING`] levels deep
//!   (in memory, inside the same budget and the nested-memory cap); deeper
//!   ones are skipped;
//! * files are only ever created (never replaced) under the fresh folder,
//!   which is removed on success, on error and on unwinding panics.
//!
//! RAR archives (RAR 4 and RAR 5, with the other volumes of a set found
//! beside the first) are read with `rar_reader` (safe Rust, BSD-2-Clause,
//! ported from libarchive) and go through exactly the same scan, limits,
//! choice, extraction and report as ZIP archives; the report codes keep
//! their `ZIP_` prefix for both (ADR-0077).

use crate::batch::{import_plain, importable_extensions};
use bw_core::FidelityReport;
use bw_core::report::{Category, ReportEntry, Severity};
use bw_ir::{IrImage, IrScene};
use bw_plugin_host::Registry;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::{CompressionMethod, ZipArchive};

/// File extension of ZIP archives.
pub const ZIP_EXTENSION: &str = "zip";
/// File extension of RAR archives (ADR-0077).
pub const RAR_EXTENSION: &str = "rar";
/// Extensions of the model archives handled here.
pub const ARCHIVE_EXTENSIONS: [&str; 2] = [ZIP_EXTENSION, RAR_EXTENSION];
/// The start of every RAR 4 and RAR 5 archive.
const RAR_MAGIC: &[u8] = b"Rar!\x1a\x07";
/// Adapter name of reports about an archive that could not be imported.
pub const ADAPTER: &str = "bonewrite.zip-archive";
/// Separates a nested archive from an entry inside it in entry names
/// (`source/model.zip!/model.fbx`).
pub const NESTED_SEPARATOR: &str = "!/";

/// How many levels of archives inside the archive are opened (ADR-0070).
pub const MAX_NESTING: usize = 2;

/// Entries listed by name in a report entry before "and N more".
const LIST_NAMES: usize = 20;

/// Is `p` a `.zip` file name?
pub fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ZIP_EXTENSION))
}

/// Is `p` a `.rar` file name?
pub fn is_rar(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(RAR_EXTENSION))
}

/// Is `p` a model archive (`.zip` or `.rar`) this module opens?
pub fn is_archive(p: &Path) -> bool {
    is_zip(p) || is_rar(p)
}

/// Archive limits (zip-bomb and abuse guards).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Limits {
    /// Entries in the archive, nested archives included (directories too).
    pub max_entries: usize,
    /// Uncompressed bytes of every entry that is used (extracted or read),
    /// nested archives included.
    pub max_total_bytes: u64,
    /// Uncompressed bytes of one entry.
    pub max_entry_bytes: u64,
    /// Uncompressed : compressed ratio of one entry, checked when the entry
    /// is larger than `ratio_floor_bytes`.
    pub max_ratio: u64,
    pub ratio_floor_bytes: u64,
    /// Size of a nested archive (it is read into memory).
    pub max_nested_bytes: u64,
    /// Bytes of nested archives held in memory at once (every opened nested
    /// archive stays in memory until the import ends).
    pub max_nested_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 20_000,
            max_total_bytes: 2 << 30,
            max_entry_bytes: 1 << 30,
            max_ratio: 200,
            ratio_floor_bytes: 1 << 20,
            max_nested_bytes: 512 << 20,
            max_nested_total_bytes: 1 << 30,
        }
    }
}

/// How [`import_zip`] runs.
#[derive(Debug, Clone, Default)]
pub struct ZipOptions {
    /// The model entry to import (a [`Candidate::entry`]); `None` = the
    /// rule's choice.
    pub entry: Option<String>,
    pub limits: Limits,
    /// Where the private folder is made (default: the system temp folder).
    pub temp_parent: Option<PathBuf>,
}

/// A model file in the archive, as [`list`] ranks them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// Entry path (`/`-separated); inside a nested archive
    /// `<nested>.zip!/<entry>`.
    pub entry: String,
    /// Lower-case extension (`glb`, `fbx`, ...).
    pub format: String,
    /// Uncompressed bytes.
    pub size: u64,
}

/// Why an entry was not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Hidden files, `__MACOSX` resource forks, `Thumbs.db`, `desktop.ini`.
    Hidden,
    /// Programs and scripts: never extracted, never run.
    Executable,
    Symlink,
    Encrypted,
    UnsupportedCompression,
    /// A name Windows cannot store (`<>:"|?*`, control characters, a
    /// trailing dot or space, a device name) or a very long one.
    InvalidName,
    /// The same path (ignoring case) as an earlier entry.
    Duplicate,
    /// Larger than [`Limits::max_entry_bytes`] (or a nested archive larger
    /// than [`Limits::max_nested_bytes`]).
    TooLarge,
    /// Compresses better than [`Limits::max_ratio`]: a likely zip bomb.
    CompressionRatio,
    /// 7z, tar, gzip ...: archive formats Bonewrite does not open.
    UnsupportedArchive,
    /// An archive nested deeper than [`MAX_NESTING`] levels.
    NestedTooDeep,
    /// A nested archive that would take the archives held in memory over
    /// [`Limits::max_nested_total_bytes`].
    NestedMemory,
    /// A nested archive that could not be read.
    UnreadableArchive,
}

impl SkipReason {
    fn code(self) -> &'static str {
        match self {
            Self::Hidden => "ZIP_SKIPPED_HIDDEN",
            Self::Executable => "ZIP_SKIPPED_EXECUTABLE",
            Self::Symlink => "ZIP_SKIPPED_SYMLINK",
            Self::Encrypted => "ZIP_SKIPPED_ENCRYPTED",
            Self::UnsupportedCompression => "ZIP_SKIPPED_COMPRESSION",
            Self::InvalidName => "ZIP_SKIPPED_NAME",
            Self::Duplicate => "ZIP_SKIPPED_DUPLICATE",
            Self::TooLarge => "ZIP_LIMIT_ENTRY_SIZE",
            Self::CompressionRatio => "ZIP_LIMIT_RATIO",
            Self::UnsupportedArchive => "ZIP_SKIPPED_ARCHIVE_FORMAT",
            Self::NestedTooDeep => "ZIP_SKIPPED_NESTED_DEPTH",
            Self::NestedMemory => "ZIP_LIMIT_NESTED_MEMORY",
            Self::UnreadableArchive => "ZIP_SKIPPED_NESTED_UNREADABLE",
        }
    }

    fn category_severity(self) -> (Category, Severity) {
        match self {
            Self::Hidden => (Category::Read, Severity::Info),
            Self::Executable => (Category::Dropped, Severity::Info),
            Self::Symlink | Self::InvalidName | Self::Duplicate | Self::NestedTooDeep => (Category::Dropped, Severity::Low),
            Self::Encrypted | Self::UnsupportedCompression | Self::UnsupportedArchive | Self::UnreadableArchive => (Category::Dropped, Severity::Medium),
            Self::TooLarge | Self::CompressionRatio | Self::NestedMemory => (Category::Warning, Severity::Medium),
        }
    }

    fn describe(self, limits: &Limits) -> String {
        match self {
            Self::Hidden => "hidden or system entries (dot files, __MACOSX, Thumbs.db, desktop.ini) were ignored".into(),
            Self::Executable => "programs and scripts were not extracted (Bonewrite never runs anything from an archive)".into(),
            Self::Symlink => "links (symbolic links, hard links, junctions, RAR file copies) were not created".into(),
            Self::Encrypted => {
                "encrypted entries were not read (Bonewrite does not open password-protected entries; extract them with the password first)".into()
            }
            Self::UnsupportedCompression => "entries compressed with a method Bonewrite does not read (ZIP: other than stored or deflate; RAR: an unknown method) were not read".into(),
            Self::InvalidName => {
                "entries whose names cannot be stored as files (reserved characters or device names, a trailing dot or space, or too long) were not extracted"
                    .into()
            }
            Self::Duplicate => "entries with the same path (ignoring case) as an earlier entry were not extracted; the first one is used".into(),
            Self::TooLarge => format!(
                "entries larger than the per-entry limit ({}) or nested archives larger than {} were not read",
                human(limits.max_entry_bytes),
                human(limits.max_nested_bytes)
            ),
            Self::CompressionRatio => {
                format!("entries that compress more than {}:1 (likely zip bombs) were not read", limits.max_ratio)
            }
            Self::UnsupportedArchive => "archives in other formats (7z, tar, gzip ...) were not opened; extract them first".into(),
            Self::NestedTooDeep => format!("archives nested more than {MAX_NESTING} levels deep were not opened"),
            Self::NestedMemory => {
                format!("nested archives were not opened because the nested archives held in memory would pass {}", human(limits.max_nested_total_bytes))
            }
            Self::UnreadableArchive => "nested archives that are not readable ZIP or RAR files (or are one volume of a RAR set) were not opened".into(),
        }
    }
}

/// One entry that was not used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub entry: String,
    pub reason: SkipReason,
    /// Extra detail (the read error of an unreadable nested archive).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What an archive holds, as [`list`] sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listing {
    /// Model files, best first by [`rank`].
    pub candidates: Vec<Candidate>,
    pub skipped: Vec<Skipped>,
    /// Usable files (not directories, not skipped), nested archives' too.
    pub files: usize,
    /// Their uncompressed bytes.
    pub bytes: u64,
    /// Nested archives that were opened.
    pub nested: Vec<String>,
    /// Entries whose names were not UTF-8 (decoded as code page 437).
    pub non_utf8: Vec<String>,
}

// ---------------------------------------------------------------- ranking

/// Formats that carry skeletons, skins and animation, best first.
const RIGGED: [&str; 13] = ["bonewrite", "glb", "gltf", "vrm", "fbx", "blend", "dae", "pmx", "pmd", "usdz", "usdc", "usda", "usd"];
/// Scene formats with less rigging, then unknown (plugin) formats.
const SCENES: [&str; 12] = ["abc", "x3d", "x3dz", "x3db", "x3dj", "x3dv", "x3dvz", "wrl", "wrz", "urdf", "sdf", "world"];
/// Geometry-only or motion-only formats, last.
const GEOMETRY: [&str; 6] = ["obj", "ply", "stl", "3mf", "bvh", "vmd"];

/// The rule's sort key of a model entry (smaller is better):
/// 1. format tier: rigged formats ([`RIGGED`]), then other scene formats
///    and formats of installed plugins, then geometry- or motion-only
///    formats ([`GEOMETRY`]);
/// 2. folder depth (a nested archive counts as one folder);
/// 3. a file named `scene.*` first;
/// 4. the format's place in its tier list (unknown formats alphabetical);
/// 5. the entry path, ignoring case, then exactly.
pub fn rank(entry: &str, format: &str) -> (u8, usize, bool, usize, String, String, String) {
    let pos = |l: &[&str]| l.iter().position(|e| *e == format);
    let (tier, at) = if let Some(i) = pos(&RIGGED) {
        (0, i)
    } else if let Some(i) = pos(&GEOMETRY) {
        (2, i)
    } else {
        (1, pos(&SCENES).unwrap_or(SCENES.len()))
    };
    let depth = entry.replace(NESTED_SEPARATOR, "/").matches('/').count();
    let name = entry.rsplit('/').next().unwrap_or(entry);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    (tier, depth, !stem.eq_ignore_ascii_case("scene"), at, format.to_string(), entry.to_lowercase(), entry.to_string())
}

// ---------------------------------------------------------------- names

const EXECUTABLES: [&str; 33] = [
    "exe", "dll", "com", "bat", "cmd", "ps1", "psm1", "psd1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "msi", "msp", "scr", "cpl", "lnk", "reg", "inf",
    "sh", "bash", "zsh", "command", "py", "pyw", "pyc", "pl", "rb", "jar", "so",
];
const MORE_EXECUTABLES: [&str; 3] = ["dylib", "app", "elf"];
const OTHER_ARCHIVES: [&str; 8] = ["7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab"];
pub(crate) const IMAGES: [&str; 16] = ["png", "jpg", "jpeg", "tga", "bmp", "gif", "webp", "dds", "tif", "tiff", "ktx", "ktx2", "exr", "hdr", "psd", "jfif"];

pub(crate) fn ext_of(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Why a whole archive is refused because of this (normalised) name.
fn unsafe_name(norm: &str) -> Option<&'static str> {
    if norm.contains('\0') {
        return Some("contains a NUL byte");
    }
    if norm.starts_with('/') {
        return Some("is an absolute path");
    }
    let first = norm.split('/').next().unwrap_or("");
    let b = first.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some("starts with a drive letter");
    }
    if norm.split('/').any(|c| c == "..") {
        return Some("leaves the archive folder with '..'");
    }
    None
}

pub(crate) fn hidden(c: &str) -> bool {
    c.starts_with('.') || c.eq_ignore_ascii_case("__MACOSX") || c.eq_ignore_ascii_case("thumbs.db") || c.eq_ignore_ascii_case("desktop.ini")
}

/// A path component Windows (and so a portable extraction) cannot store.
fn bad_component(c: &str) -> bool {
    const RESERVED: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    if c.len() > 255 || c.ends_with('.') || c.ends_with(' ') || c.chars().any(|ch| ch < ' ' || "<>:\"|?*".contains(ch)) {
        return true;
    }
    let stem = c.split('.').next().unwrap_or(c).trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.len() == 4 && stem.starts_with(p) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0';
    RESERVED.contains(&stem.as_str()) || numbered("COM") || numbered("LPT")
}

pub(crate) fn human(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b < K {
        format!("{bytes} B")
    } else if b < K * K {
        format!("{:.1} KiB", b / K)
    } else if b < K * K * K {
        format!("{:.1} MiB", b / (K * K))
    } else {
        format!("{:.2} GiB", b / (K * K * K))
    }
}

pub(crate) fn names(list: &[String]) -> String {
    let quoted: Vec<String> = list.iter().take(LIST_NAMES).map(|n| format!("'{n}'")).collect();
    let mut s = quoted.join(", ");
    if list.len() > LIST_NAMES {
        s.push_str(&format!(" and {} more", list.len() - LIST_NAMES));
    }
    s
}

/// [`names`] for items that already quote their names (`'a' from 'b'`).
pub(crate) fn notes_list(list: &[String]) -> String {
    let mut s = list.iter().take(LIST_NAMES).cloned().collect::<Vec<_>>().join(", ");
    if list.len() > LIST_NAMES {
        s.push_str(&format!(" and {} more", list.len() - LIST_NAMES));
    }
    s
}

// ---------------------------------------------------------------- scanning

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}
type Zip = ZipArchive<Box<dyn ReadSeek>>;
type Rar = rar_reader::Archive<Box<dyn ReadSeek>>;

/// The reader of one archive level: ZIP or RAR (ADR-0077).
enum Source {
    Zip(Box<Zip>),
    Rar(Box<Rar>),
}

/// What the scan needs to know about one entry, whatever the format.
struct RawEntry {
    /// `None`: the name cannot be decoded.
    name: Option<String>,
    /// The name was stored as UTF-8 (or RAR's Unicode form).
    utf8: bool,
    is_dir: bool,
    /// A symbolic or hard link, a junction or a RAR file copy.
    link: bool,
    encrypted: bool,
    /// Compressed with a method the reader decodes.
    readable: bool,
    size: u64,
    packed: u64,
}

/// rar_reader's limits from ours. The scan checks every entry against
/// ours first; these bound what the reader itself may allocate or write
/// (images can be read again after extraction, hence twice the total).
fn rar_limits(l: &Limits) -> rar_reader::Limits {
    let mut r = rar_reader::Limits::default();
    r.max_entry_size = l.max_entry_bytes.max(l.max_nested_bytes);
    r.max_total_size = l.max_total_bytes.saturating_mul(2);
    r.max_entries = u32::try_from(l.max_entries.saturating_mul(2)).unwrap_or(u32::MAX);
    r
}

/// Why a RAR archive cannot be opened, as a refusal of the whole archive.
fn rar_refusal(e: &rar_reader::Error) -> Refusal {
    use rar_reader::{Error, LimitKind, Unsupported};
    match e {
        Error::Unsupported(Unsupported::EncryptedHeaders) => Refusal {
            code: "ZIP_ENTRY_ENCRYPTED",
            message: "the RAR archive is password-protected (its file list is encrypted); Bonewrite does not open password-protected archives: extract it with its password first".into(),
        },
        Error::Limit(LimitKind::Entries) => Refusal { code: "ZIP_LIMIT_ENTRIES", message: format!("the archive has too many entries ({e}); it was not opened") },
        Error::NotFirstVolume => Refusal {
            code: "ZIP_UNREADABLE",
            message: "this is not the first volume of a RAR set; open the first one (name.part1.rar, or name.rar beside name.r00)".into(),
        },
        Error::MissingVolume(_) => Refusal { code: "ZIP_UNREADABLE", message: format!("{e}; put every volume of the set in the same folder") },
        _ => Refusal { code: "ZIP_UNREADABLE", message: format!("not a readable RAR archive: {e}") },
    }
}

fn open_rar(reader: Box<dyn ReadSeek>, volumes_beside: Option<PathBuf>, limits: &Limits) -> Result<Rar, rar_reader::Error> {
    rar_reader::Archive::with_volumes(
        reader,
        move |i| {
            let Some(p) = volumes_beside.as_deref().and_then(|first| rar_reader::volume_path(first, i)) else { return Ok(None) };
            match std::fs::File::open(&p) {
                Ok(f) => Ok(Some(Box::new(io::BufReader::new(f)) as Box<dyn ReadSeek>)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        },
        rar_limits(limits),
    )
}

/// Open an archive held in memory (a nested one), by its first bytes.
fn open_nested(bytes: Vec<u8>, limits: &Limits) -> Result<Source, String> {
    if bytes.starts_with(RAR_MAGIC) {
        return open_rar(Box::new(Cursor::new(bytes)), None, limits).map(|r| Source::Rar(Box::new(r))).map_err(|e| e.to_string());
    }
    ZipArchive::new(Box::new(Cursor::new(bytes)) as Box<dyn ReadSeek>).map(|z| Source::Zip(Box::new(z))).map_err(|e| e.to_string())
}

impl Source {
    /// Open the archive file `path`: RAR by its extension or its first
    /// bytes, otherwise ZIP.
    fn open_file(path: &Path, limits: &Limits) -> Result<Self, Refusal> {
        let unreadable = |m: String| Refusal { code: "ZIP_UNREADABLE", message: m };
        let mut file = std::fs::File::open(path).map_err(|e| unreadable(format!("{}: {e}", path.display())))?;
        let mut head = Vec::new();
        (&mut file).take(RAR_MAGIC.len() as u64).read_to_end(&mut head).map_err(|e| unreadable(format!("{}: {e}", path.display())))?;
        file.rewind().map_err(|e| unreadable(format!("{}: {e}", path.display())))?;
        if is_rar(path) || head.starts_with(RAR_MAGIC) {
            let r = open_rar(Box::new(io::BufReader::new(file)), Some(path.to_path_buf()), limits).map_err(|e| rar_refusal(&e))?;
            return Ok(Self::Rar(Box::new(r)));
        }
        let z = ZipArchive::new(Box::new(file) as Box<dyn ReadSeek>).map_err(|e| unreadable(format!("not a readable ZIP archive: {e}")))?;
        Ok(Self::Zip(Box::new(z)))
    }

    /// Every entry's facts, by entry index.
    fn raw_entries(&mut self) -> Result<Vec<RawEntry>, Refusal> {
        match self {
            Self::Zip(zip) => (0..zip.len())
                .map(|i| {
                    let e = zip.by_index_data(i).map_err(|e| Refusal { code: "ZIP_UNREADABLE", message: format!("entry {i} cannot be read: {e}") })?;
                    Ok(RawEntry {
                        name: e.name().ok().map(|n| n.into_owned()),
                        utf8: std::str::from_utf8(e.name_raw()).is_ok(),
                        is_dir: e.is_dir(),
                        link: e.is_symlink(),
                        encrypted: e.encrypted(),
                        readable: matches!(e.compression(), CompressionMethod::Stored | CompressionMethod::Deflated),
                        size: e.size(),
                        packed: e.compressed_size(),
                    })
                })
                .collect(),
            Self::Rar(rar) => Ok(rar
                .entries()
                .iter()
                .map(|e| RawEntry {
                    name: Some(e.name.clone()),
                    utf8: matches!(e.name_encoding, rar_reader::NameEncoding::Utf8 | rar_reader::NameEncoding::Utf16),
                    is_dir: e.is_dir(),
                    link: e.is_link(),
                    encrypted: e.encrypted,
                    readable: !matches!(e.method, rar_reader::Method::Unknown(_)),
                    size: e.size,
                    packed: e.packed_size,
                })
                .collect()),
        }
    }

    /// Read one entry fully, never more than its header declares.
    fn read(&mut self, index: usize, declared: u64) -> Result<Vec<u8>, String> {
        let mut buf = Vec::with_capacity(usize::try_from(declared.min(64 << 20)).unwrap_or(0));
        match self {
            Self::Zip(zip) => {
                let f = zip.by_index(index).map_err(|e| e.to_string())?;
                f.take(declared.saturating_add(1)).read_to_end(&mut buf).map_err(|e| e.to_string())?;
            }
            // rar_reader never writes past the declared size and checks the checksum.
            Self::Rar(rar) => {
                rar.extract(index, &mut buf).map_err(|e| e.to_string())?;
            }
        }
        check_len(buf.len() as u64, declared)?;
        Ok(buf)
    }

    /// Write one entry to `out`; returns the bytes written.
    fn copy_to(&mut self, index: usize, declared: u64, out: &mut std::fs::File) -> Result<u64, String> {
        match self {
            Self::Zip(zip) => {
                let f = zip.by_index(index).map_err(|x| x.to_string())?;
                io::copy(&mut f.take(declared.saturating_add(1)), out).map_err(|x| x.to_string())
            }
            Self::Rar(rar) => rar.extract(index, out).map_err(|x| x.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Model,
    Image,
    Other,
}

#[derive(Debug, Clone)]
struct Entry {
    index: usize,
    /// Path inside its archive level, `/`-separated, normalised.
    rel: String,
    size: u64,
    kind: Kind,
}

struct Level {
    /// `""` for the archive itself, `<nested>.zip!/` for a nested one.
    prefix: String,
    src: Source,
    entries: Vec<Entry>,
}

/// An archive refused as a whole.
#[derive(Debug, Clone)]
struct Refusal {
    code: &'static str,
    message: String,
}

struct Opened {
    levels: Vec<Level>,
    listing: Listing,
    /// (level, entry) of each candidate, in candidate order.
    locs: Vec<(usize, usize)>,
}

/// A nested archive to open: (entry index, path, uncompressed size).
type NestedZip = (usize, String, u64);

/// An image entry by name: (not in the model's level, depth, path, level,
/// entry); sorted, the first is used.
type ImageHit = (bool, usize, String, usize, usize);

struct Scan<'a> {
    exts: &'a BTreeSet<String>,
    limits: &'a Limits,
    entries: usize,
    bytes: u64,
    files: usize,
    skipped: Vec<Skipped>,
    non_utf8: Vec<String>,
}

impl Scan<'_> {
    fn skip(&mut self, entry: String, reason: SkipReason) {
        self.skipped.push(Skipped { entry, reason, detail: None });
    }

    fn add_bytes(&mut self, n: u64, what: &str) -> Result<(), Refusal> {
        self.bytes = self.bytes.saturating_add(n);
        if self.bytes > self.limits.max_total_bytes {
            return Err(Refusal {
                code: "ZIP_LIMIT_TOTAL_SIZE",
                message: format!(
                    "the archive holds more than {} of uncompressed data (limit) by {what}; it was not opened",
                    human(self.limits.max_total_bytes)
                ),
            });
        }
        Ok(())
    }

    /// Scan one archive level. Returns its usable entries and, at the top
    /// level, the nested archives to open: (index, rel, size).
    fn level(&mut self, src: &mut Source, prefix: &str, nested_ok: bool) -> Result<(Vec<Entry>, Vec<NestedZip>), Refusal> {
        let mut out = Vec::new();
        let mut nested = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (i, raw) in src.raw_entries()?.into_iter().enumerate() {
            self.entries += 1;
            if self.entries > self.limits.max_entries {
                return Err(Refusal {
                    code: "ZIP_LIMIT_ENTRIES",
                    message: format!("the archive has more than {} entries (limit); it was not opened", self.limits.max_entries),
                });
            }
            let RawEntry { name, utf8, is_dir, link: is_symlink, encrypted, readable, size, packed } = raw;
            let Some(name) = name else {
                self.skip(format!("{prefix}<entry {i}>"), SkipReason::InvalidName);
                continue;
            };
            let norm = name.replace('\\', "/");
            if let Some(why) = unsafe_name(&norm) {
                return Err(Refusal {
                    code: "ZIP_UNSAFE_PATH",
                    message: format!("entry '{prefix}{}' {why}; the archive was not opened (nothing was extracted)", norm.replace('\0', "\\0")),
                });
            }
            let parts: Vec<&str> = norm.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
            if is_dir || parts.is_empty() {
                continue;
            }
            let rel = parts.join("/");
            let shown = format!("{prefix}{rel}");
            if !utf8 {
                self.non_utf8.push(shown.clone());
            }
            if is_symlink {
                self.skip(shown, SkipReason::Symlink);
                continue;
            }
            if parts.iter().any(|c| hidden(c)) {
                self.skip(shown, SkipReason::Hidden);
                continue;
            }
            if parts.iter().any(|c| bad_component(c)) || rel.len() > 1024 {
                self.skip(shown, SkipReason::InvalidName);
                continue;
            }
            let ext = ext_of(&rel);
            if EXECUTABLES.contains(&ext.as_str()) || MORE_EXECUTABLES.contains(&ext.as_str()) {
                self.skip(shown, SkipReason::Executable);
                continue;
            }
            if !seen.insert(rel.to_lowercase()) {
                self.skip(shown, SkipReason::Duplicate);
                continue;
            }
            if encrypted {
                self.skip(shown, SkipReason::Encrypted);
                continue;
            }
            if !readable {
                self.skip(shown, SkipReason::UnsupportedCompression);
                continue;
            }
            if OTHER_ARCHIVES.contains(&ext.as_str()) {
                self.skip(shown, SkipReason::UnsupportedArchive);
                continue;
            }
            let zip_entry = ARCHIVE_EXTENSIONS.contains(&ext.as_str());
            if size > if zip_entry { self.limits.max_nested_bytes } else { self.limits.max_entry_bytes } {
                self.skip(shown, SkipReason::TooLarge);
                continue;
            }
            if size > self.limits.ratio_floor_bytes && size / packed.max(1) > self.limits.max_ratio {
                self.skip(shown, SkipReason::CompressionRatio);
                continue;
            }
            if zip_entry {
                if nested_ok {
                    nested.push((i, rel, size));
                } else {
                    self.skip(shown, SkipReason::NestedTooDeep);
                }
                continue;
            }
            self.add_bytes(size, &format!("entry '{shown}'"))?;
            self.files += 1;
            let kind = if self.exts.contains(&ext) {
                Kind::Model
            } else if IMAGES.contains(&ext.as_str()) {
                Kind::Image
            } else {
                Kind::Other
            };
            out.push(Entry { index: i, rel, size, kind });
        }
        Ok((out, nested))
    }
}

fn check_len(got: u64, declared: u64) -> Result<(), String> {
    if got > declared {
        return Err(format!("it inflates to more than the {declared} bytes its header declares"));
    }
    if got < declared {
        return Err(format!("it inflates to {got} bytes, not the {declared} its header declares"));
    }
    Ok(())
}

/// Open and scan `path` (and its nested archives, [`MAX_NESTING`] levels).
fn open(path: &Path, exts: &BTreeSet<String>, limits: &Limits) -> Result<Opened, Refusal> {
    let mut top = Source::open_file(path, limits)?;
    let mut scan = Scan { exts, limits, entries: 0, bytes: 0, files: 0, skipped: Vec::new(), non_utf8: Vec::new() };
    let (entries, nested) = scan.level(&mut top, "", MAX_NESTING >= 1)?;
    let mut levels = vec![Level { prefix: String::new(), src: top, entries }];
    let mut opened = Vec::new();
    // Nested archives still to open: (parent level, entry index, path inside
    // the parent, size, nesting depth of the archive). A queue, so every
    // level is opened in the order its parent listed it.
    let mut queue: std::collections::VecDeque<_> = nested.into_iter().map(|(i, rel, size)| (0usize, i, rel, size, 1usize)).collect();
    // Bytes of the nested archives held in memory right now: every opened
    // archive stays open until the import ends (models are extracted from it).
    let mut held = 0u64;
    while let Some((parent, index, rel, size, depth)) = queue.pop_front() {
        let full = format!("{}{rel}", levels[parent].prefix);
        if held.saturating_add(size) > limits.max_nested_total_bytes {
            scan.skipped.push(Skipped { entry: full, reason: SkipReason::NestedMemory, detail: None });
            continue;
        }
        scan.add_bytes(size, &format!("nested archive '{full}'"))?;
        let opened_src = levels[parent].src.read(index, size).and_then(|bytes| open_nested(bytes, limits));
        let mut src = match opened_src {
            Ok(s) => s,
            Err(e) => {
                scan.skipped.push(Skipped { entry: full, reason: SkipReason::UnreadableArchive, detail: Some(e) });
                continue;
            }
        };
        held += size;
        let prefix = format!("{full}{NESTED_SEPARATOR}");
        let (entries, deeper) = scan.level(&mut src, &prefix, depth < MAX_NESTING)?;
        let at = levels.len();
        queue.extend(deeper.into_iter().map(|(i, rel, size)| (at, i, rel, size, depth + 1)));
        opened.push(full);
        levels.push(Level { prefix, src, entries });
    }
    let mut ranked: Vec<(_, Candidate, (usize, usize))> = Vec::new();
    for (li, l) in levels.iter().enumerate() {
        for (ei, e) in l.entries.iter().enumerate().filter(|(_, e)| e.kind == Kind::Model) {
            let entry = format!("{}{}", l.prefix, e.rel);
            let format = ext_of(&e.rel);
            ranked.push((rank(&entry, &format), Candidate { entry, format, size: e.size }, (li, ei)));
        }
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    // Two candidates with the same name (an outer entry literally named
    // `x.zip!/...`): the later one is not offered.
    let mut names = BTreeSet::new();
    ranked.retain(|(_, c, _)| names.insert(c.entry.clone()));
    let locs = ranked.iter().map(|r| r.2).collect();
    let listing = Listing {
        candidates: ranked.into_iter().map(|r| r.1).collect(),
        skipped: scan.skipped,
        files: scan.files,
        bytes: scan.bytes,
        nested: opened,
        non_utf8: scan.non_utf8,
    };
    Ok(Opened { levels, listing, locs })
}

/// Extensions of model files: what the registry's importers read, plus
/// `.bonewrite` projects (never `.zip` or `.rar`).
pub fn model_extensions(reg: &Registry) -> BTreeSet<String> {
    let mut s = importable_extensions(reg);
    for a in ARCHIVE_EXTENSIONS {
        s.remove(a);
    }
    s
}

/// List the model files of `path`, ranked, and what is skipped. An archive
/// that is refused (unsafe paths, limits, not a ZIP) gives its report.
pub fn list(reg: &Registry, path: &Path, limits: &Limits) -> Result<Listing, (String, FidelityReport)> {
    open(path, &model_extensions(reg), limits).map(|o| o.listing).map_err(|r| refused(&r))
}

fn refused(r: &Refusal) -> (String, FidelityReport) {
    let mut rep = FidelityReport::new("import", ADAPTER);
    rep.push(Category::Error, Severity::High, r.code, r.message.clone());
    (r.message.clone(), rep)
}

// ---------------------------------------------------------------- temp folder

/// A fresh private folder, removed when dropped (also while unwinding).
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(parent: &Path) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(parent)?;
        for _ in 0..10_000 {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = parent.join(format!("bonewrite-zip-{}-{n}", std::process::id()));
            #[allow(unused_mut)] // only Unix sets a mode
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            match b.create(&p) {
                Ok(()) => return Ok(Self { path: p }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free temporary folder name"))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the folder now and say whether that worked.
    pub(crate) fn close(mut self) -> io::Result<()> {
        let p = std::mem::take(&mut self.path);
        std::fs::remove_dir_all(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Write every usable entry of `level` under `root`. A failure on the
/// model entry `model` is an error; on another entry a note.
fn extract(level: &mut Level, root: &Path, model: usize, notes: &mut Vec<String>) -> Result<(), String> {
    for (ei, e) in level.entries.clone().iter().enumerate() {
        let target = e.rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c));
        let r = (|| -> Result<(), String> {
            if !target.starts_with(root) {
                return Err("outside the extraction folder".into());
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|x| x.to_string())?;
            }
            // `create_new`: never replace (or follow) anything already there.
            let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(|x| x.to_string())?;
            let r = level.src.copy_to(e.index, e.size, &mut out).and_then(|n| check_len(n, e.size));
            if r.is_err() {
                // Never leave a partial file for the importer to read.
                drop(out);
                let _ = std::fs::remove_file(&target);
            }
            r
        })();
        if let Err(why) = r {
            let shown = format!("{}{}", level.prefix, e.rel);
            if ei == model {
                return Err(format!("the model entry '{shown}' could not be extracted: {why}"));
            }
            notes.push(format!("'{shown}': {why}"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- images

pub(crate) fn basename(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

pub(crate) fn mime_from_ext(name: &str) -> &'static str {
    match ext_of(name).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        "tif" | "tiff" => "image/tiff",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "dds" => "image/vnd-ms.dds",
        "ktx2" => "image/ktx2",
        _ => "",
    }
}

/// Give images without pixels (the importer did not find their file next
/// to the model) the bytes of the archive image with the same file name
/// (ignoring case): one in the model's own archive level first, then the
/// shallowest, then by path. Returns what was filled and what failed.
fn fill_images(scene: &mut IrScene, o: &mut Opened, model_level: usize) -> (Vec<String>, Vec<String>) {
    let mut by_name: BTreeMap<String, Vec<ImageHit>> = BTreeMap::new();
    for (li, l) in o.levels.iter().enumerate() {
        for (ei, e) in l.entries.iter().enumerate().filter(|(_, e)| e.kind == Kind::Image) {
            let key = basename(&e.rel).to_lowercase();
            by_name.entry(key).or_default().push((li != model_level, e.rel.matches('/').count(), e.rel.clone(), li, ei));
        }
    }
    for v in by_name.values_mut() {
        v.sort();
    }
    let (mut filled, mut failed) = (Vec::new(), Vec::new());
    for img in scene.images.iter_mut().filter(|i| i.data.is_empty()) {
        let keys: Vec<String> =
            [img.uri.as_deref(), Some(img.name.as_str())].into_iter().flatten().map(|s| basename(s).to_lowercase()).filter(|s| !s.is_empty()).collect();
        let Some(hits) = keys.iter().find_map(|k| by_name.get(k)) else { continue };
        let (_, _, _, li, ei) = hits[0].clone();
        let level = &mut o.levels[li];
        let e = level.entries[ei].clone();
        let shown = format!("{}{}", level.prefix, e.rel);
        match level.src.read(e.index, e.size) {
            Ok(bytes) => {
                if img.mime_type.is_empty() {
                    img.mime_type = IrImage::sniff_mime(&bytes).unwrap_or_else(|| mime_from_ext(&e.rel)).to_string();
                }
                img.data = bytes;
                let more = if hits.len() > 1 { format!(" (first of {} files with this name)", hits.len()) } else { String::new() };
                filled.push(format!("'{}' from '{shown}'{more}", img.name));
            }
            Err(why) => failed.push(format!("'{shown}': {why}")),
        }
    }
    (filled, failed)
}

// ---------------------------------------------------------------- report

/// How the model entry was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChosenBy {
    Rule,
    Caller,
}

fn listing_entries(zip_name: &str, l: &Listing, chosen: Option<(&Candidate, ChosenBy)>, limits: &Limits) -> Vec<ReportEntry> {
    let mut v = Vec::new();
    let mut push = |category, severity, code: &str, message: String| v.push(ReportEntry { category, severity, code: code.into(), message });
    if let Some((c, by)) = chosen {
        let how = match by {
            ChosenBy::Rule => "chosen by the archive rule (richest rig format, then the shallowest folder, then scene.*, then the path)",
            ChosenBy::Caller => "chosen by the caller",
        };
        push(
            Category::Read,
            Severity::Info,
            "ZIP_ENTRY_IMPORTED",
            format!(
                "'{}' ({}, {}) imported from the archive '{zip_name}' ({} files, {} uncompressed); {how}",
                c.entry,
                c.format,
                human(c.size),
                l.files,
                human(l.bytes)
            ),
        );
        let others: Vec<String> = l.candidates.iter().filter(|o| o.entry != c.entry).map(|o| o.entry.clone()).collect();
        if !others.is_empty() {
            push(
                Category::Dropped,
                Severity::Low,
                "ZIP_OTHER_MODELS",
                format!(
                    "{} other model file(s) in the archive were not imported: {}; open one with --zip-entry <entry> (CLI) or choose it in Studio's archive picker",
                    others.len(),
                    names(&others)
                ),
            );
        }
    }
    if !l.nested.is_empty() {
        push(
            Category::Read,
            Severity::Info,
            "ZIP_NESTED_OPENED",
            format!("{} archive(s) inside the archive were opened (up to {MAX_NESTING} levels deep): {}", l.nested.len(), names(&l.nested)),
        );
    }
    let mut by_reason: BTreeMap<SkipReason, Vec<String>> = BTreeMap::new();
    for s in &l.skipped {
        let shown = match &s.detail {
            Some(d) => format!("{} ({d})", s.entry),
            None => s.entry.clone(),
        };
        by_reason.entry(s.reason).or_default().push(shown);
    }
    for (reason, list) in by_reason {
        let (c, sev) = reason.category_severity();
        push(c, sev, reason.code(), format!("{} entr{}: {}: {}", list.len(), if list.len() == 1 { "y" } else { "ies" }, reason.describe(limits), names(&list)));
    }
    if !l.non_utf8.is_empty() {
        push(
            Category::Warning,
            Severity::Low,
            "ZIP_NAMES_NOT_UTF8",
            format!(
                "{} entry name(s) are not UTF-8 and were decoded as code page 437 (the ZIP default); a model that names these files differently will not find them: {}",
                l.non_utf8.len(),
                names(&l.non_utf8)
            ),
        );
    }
    v
}

/// The entry `want` names: exactly, else the one equal ignoring case and
/// separators.
pub(crate) fn find(l: &Listing, want: &str) -> Result<usize, (&'static str, String)> {
    let norm = want.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    if let Some(i) = l.candidates.iter().position(|c| c.entry == norm) {
        return Ok(i);
    }
    let folded: Vec<usize> = l.candidates.iter().enumerate().filter(|(_, c)| c.entry.eq_ignore_ascii_case(norm)).map(|(i, _)| i).collect();
    if folded.len() == 1 {
        return Ok(folded[0]);
    }
    if let Some(s) = l.skipped.iter().find(|s| s.entry.eq_ignore_ascii_case(norm)) {
        let code = if s.reason == SkipReason::Encrypted { "ZIP_ENTRY_ENCRYPTED" } else { "ZIP_ENTRY_NOT_FOUND" };
        return Err((code, format!("the entry '{}' was skipped: {:?}", s.entry, s.reason)));
    }
    let all: Vec<String> = l.candidates.iter().map(|c| c.entry.clone()).collect();
    Err((
        "ZIP_ENTRY_NOT_FOUND",
        format!("the archive has no model file '{want}'; its model files: {}", if all.is_empty() { "none".into() } else { names(&all) }),
    ))
}

/// Why nothing can be imported from an archive without candidates.
fn no_model(l: &Listing, exts: &BTreeSet<String>) -> (&'static str, String) {
    let encrypted: Vec<String> =
        l.skipped.iter().filter(|s| s.reason == SkipReason::Encrypted && exts.contains(&ext_of(&s.entry))).map(|s| s.entry.clone()).collect();
    if !encrypted.is_empty() {
        return (
            "ZIP_ENTRY_ENCRYPTED",
            format!(
                "the model file(s) {} are encrypted; Bonewrite does not open password-protected entries: extract the archive with its password first",
                names(&encrypted)
            ),
        );
    }
    let other: Vec<String> = l.skipped.iter().filter(|s| s.reason == SkipReason::UnsupportedArchive).map(|s| s.entry.clone()).collect();
    let hint = if other.is_empty() {
        String::new()
    } else {
        format!("; it holds other archive formats Bonewrite does not open: {} (extract them first)", names(&other))
    };
    ("ZIP_NO_MODEL", format!("the archive has no model file an importer reads ({} usable files){hint}", l.files))
}

/// Replace the private folder's path in importer messages by `<zip>!`.
fn scrub(text: &str, roots: &[String], zip_name: &str) -> String {
    let mut t = text.to_string();
    for r in roots.iter().filter(|r| !r.is_empty()) {
        t = t.replace(r.as_str(), &format!("{zip_name}!"));
    }
    t
}

type ImportResult = Result<(IrScene, FidelityReport, String), (String, Option<FidelityReport>)>;

/// Import a model from the archive `path` (see the module docs): the entry
/// `opts.entry`, or the rule's best candidate. `importer` and
/// `options_json` apply to that entry. The report starts with the
/// archive's entries (`ZIP_*`); the scene's `source_path` is
/// `<archive>!/<entry>`.
pub fn import_zip(reg: &Registry, path: &Path, opts: &ZipOptions, importer: Option<&str>, options_json: Option<&str>) -> ImportResult {
    let zip_name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let exts = model_extensions(reg);
    let mut o = open(path, &exts, &opts.limits).map_err(|r| {
        let (m, rep) = refused(&r);
        (m, Some(rep))
    })?;
    let fail = |l: &Listing, code: &str, msg: String, chosen: Option<(&Candidate, ChosenBy)>| {
        let mut rep = FidelityReport::new("import", ADAPTER);
        rep.entries = listing_entries(&zip_name, l, chosen, &opts.limits);
        rep.push(Category::Error, Severity::High, code, msg.clone());
        (msg, Some(rep))
    };
    let (ci, by) = match &opts.entry {
        Some(want) => match find(&o.listing, want) {
            Ok(i) => (i, ChosenBy::Caller),
            Err((code, msg)) => return Err(fail(&o.listing, code, msg, None)),
        },
        None if o.listing.candidates.is_empty() => {
            let (code, msg) = no_model(&o.listing, &exts);
            return Err(fail(&o.listing, code, msg, None));
        }
        None => (0, ChosenBy::Rule),
    };
    let cand = o.listing.candidates[ci].clone();
    let (li, ei) = o.locs[ci];
    let parent = opts.temp_parent.clone().unwrap_or_else(std::env::temp_dir);
    let tmp = TempDir::new(&parent)
        .map_err(|e| fail(&o.listing, "ZIP_EXTRACT_FAILED", format!("no private folder for the extraction under {}: {e}", parent.display()), None))?;
    let root = tmp.path().join("m");
    let mut notes = Vec::new();
    extract(&mut o.levels[li], &root, ei, &mut notes).map_err(|m| fail(&o.listing, "ZIP_EXTRACT_FAILED", m, Some((&cand, by))))?;
    let model = o.levels[li].entries[ei].rel.split('/').fold(root.clone(), |p, c| p.join(c));
    let mut roots: Vec<String> = Vec::new();
    if let Ok(c) = std::fs::canonicalize(&root) {
        let s = c.display().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            roots.push(rest.to_string());
        }
        roots.push(s);
    }
    roots.push(root.display().to_string());
    roots.sort_by_key(|r| std::cmp::Reverse(r.len()));
    let result = import_plain(reg, &model, importer, options_json);
    let cleaned = tmp.close();
    let mut head = listing_entries(&zip_name, &o.listing, Some((&cand, by)), &opts.limits);
    if !notes.is_empty() {
        head.push(ReportEntry {
            category: Category::Warning,
            severity: Severity::Medium,
            code: "ZIP_EXTRACT_FAILED".into(),
            message: format!("{} entr{} could not be extracted: {}", notes.len(), if notes.len() == 1 { "y" } else { "ies" }, notes_list(&notes)),
        });
    }
    let finish = |rep: &mut FidelityReport, tail: Vec<ReportEntry>| {
        for e in &mut rep.entries {
            e.message = scrub(&e.message, &roots, &zip_name);
        }
        rep.entries.splice(0..0, head.clone());
        rep.entries.extend(tail);
        if let Err(e) = &cleaned {
            rep.push(Category::Warning, Severity::Low, "ZIP_TEMP_NOT_REMOVED", format!("the private extraction folder could not be removed: {e}"));
        }
    };
    match result {
        Ok((mut scene, mut rep, plugin)) => {
            let (filled, failed) = fill_images(&mut scene, &mut o, li);
            let mut tail = Vec::new();
            if !filled.is_empty() {
                tail.push(ReportEntry {
                    category: Category::Converted,
                    severity: Severity::Low,
                    code: "ZIP_IMAGES_FROM_ARCHIVE".into(),
                    message: format!(
                        "{} image(s) the importer did not find next to the model were found elsewhere in the archive by file name and embedded (any missing-image entry above refers to these): {}",
                        filled.len(),
                        notes_list(&filled)
                    ),
                });
            }
            if !failed.is_empty() {
                tail.push(ReportEntry {
                    category: Category::Dropped,
                    severity: Severity::Medium,
                    code: "ZIP_IMAGE_UNREADABLE".into(),
                    message: format!("{} archive image(s) matching a missing image could not be read: {}", failed.len(), notes_list(&failed)),
                });
            }
            finish(&mut rep, tail);
            scene.source_metadata.source_path = Some(format!("{}{NESTED_SEPARATOR}{}", path.display(), cand.entry));
            Ok((scene, rep, plugin))
        }
        Err((msg, rep)) => {
            let mut rep = rep.unwrap_or_else(|| FidelityReport::new("import", ADAPTER));
            finish(&mut rep, Vec::new());
            Err((scrub(&msg, &roots, &zip_name), Some(rep)))
        }
    }
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
