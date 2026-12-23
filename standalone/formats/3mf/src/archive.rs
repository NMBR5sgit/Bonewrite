//! The OPC package: an in-memory ZIP with a decompression budget, part-name
//! lookup (case-insensitive, percent-decoded, absolute) and bookkeeping of
//! which entries were consumed, so every other entry can be reported.

use crate::limits::{self, Limits};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read};

/// A fatal or object-level problem: report code and message.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fail {
    pub code: &'static str,
    pub message: String,
}

pub(crate) fn fail(code: &'static str, message: impl Into<String>) -> Fail {
    Fail { code, message: message.into() }
}

/// Reader that stops at `left` bytes: one byte more is an error (and sets
/// `hit`), so a part larger than the cap can never be read to the end.
pub(crate) struct Capped<'c, R> {
    inner: R,
    left: u64,
    hit: &'c Cell<bool>,
    used: &'c Cell<u64>,
}

impl<R: Read> Read for Capped<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => {
                    self.hit.set(true);
                    Err(std::io::Error::other("decompressed size limit reached"))
                }
            };
        }
        let max = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..max])?;
        self.left -= n as u64;
        self.used.set(self.used.get().saturating_add(n as u64));
        Ok(n)
    }
}

/// Normalise an OPC part name or ZIP entry name for lookup: no leading
/// `/`, `\` → `/`, percent-decoded, ASCII-lowercased (part names compare
/// case-insensitively, OPC §9.1.1.1).
pub(crate) fn norm(name: &str) -> String {
    let s = name.trim().replace('\\', "/");
    let s = s.trim_start_matches('/');
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_ascii_lowercase()
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Resolve a relationship target against the directory of its source part
/// (`base_dir` without leading or trailing `/`, empty for the package root).
pub(crate) fn resolve_target(base_dir: &str, target: &str) -> String {
    let t = target.trim();
    let joined = if t.starts_with('/') || base_dir.is_empty() { t.to_string() } else { format!("{base_dir}/{t}") };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

pub(crate) struct Package<'a> {
    zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    /// Entry names as stored, by index.
    pub names: Vec<String>,
    /// Directory entries (no data).
    pub dirs: Vec<bool>,
    lookup: HashMap<String, usize>,
    pub consumed: Vec<bool>,
    limits: Limits,
    /// Bytes decompressed so far (all entries).
    used: Cell<u64>,
    /// Duplicate names (after normalisation), first one wins.
    pub duplicates: Vec<String>,
}

impl<'a> Package<'a> {
    pub fn open(bytes: &'a [u8], limits: Limits) -> Result<Self, Fail> {
        if bytes.len() as u64 > limits::MAX_ARCHIVE_BYTES {
            return Err(fail("3MF_SIZE_LIMIT", format!("package is {} bytes (limit {})", bytes.len(), limits::MAX_ARCHIVE_BYTES)));
        }
        if !bytes.starts_with(b"PK") {
            return Err(fail("3MF_NOT_ZIP", "not a ZIP package (a 3MF file is an OPC/ZIP container)"));
        }
        let zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| fail("3MF_ZIP", format!("unreadable ZIP container: {e}")))?;
        if zip.len() > limits::MAX_ENTRIES {
            return Err(fail("3MF_SIZE_LIMIT", format!("package has {} entries (limit {})", zip.len(), limits::MAX_ENTRIES)));
        }
        let mut names = Vec::with_capacity(zip.len());
        let mut lookup = HashMap::with_capacity(zip.len());
        let mut duplicates = Vec::new();
        let raw: Vec<Vec<u8>> = zip.file_names_raw().map(<[u8]>::to_vec).collect();
        // `file_names_raw` follows the central directory order, which is
        // the index order.
        for (i, n) in raw.iter().enumerate() {
            let name = String::from_utf8_lossy(n).into_owned();
            let key = norm(&name);
            match lookup.entry(key) {
                std::collections::hash_map::Entry::Occupied(_) => duplicates.push(name.clone()),
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(i);
                }
            }
            names.push(name);
        }
        let dirs = names.iter().map(|n| n.ends_with('/') || n.ends_with('\\')).collect();
        let consumed = vec![false; names.len()];
        Ok(Self { zip, names, dirs, lookup, consumed, limits, used: Cell::new(0), duplicates })
    }

    pub fn find(&self, part: &str) -> Option<usize> {
        self.lookup.get(&norm(part)).copied()
    }

    pub fn used(&self) -> u64 {
        self.used.get()
    }

    /// Open entry `i` for streaming with the remaining budget, run `f`,
    /// and translate a cap overrun into `3MF_SIZE_LIMIT`.
    pub fn stream<T, E: From<Fail>>(
        &mut self,
        i: usize,
        cap: u64,
        f: impl FnOnce(&mut BufReader<Capped<'_, zip::read::ZipFile<'_, Cursor<&'a [u8]>>>>, u64) -> Result<T, E>,
    ) -> Result<T, E> {
        let name = self.names.get(i).cloned().unwrap_or_default();
        if let Some(c) = self.consumed.get_mut(i) {
            *c = true;
        }
        let remaining = self.limits.total.saturating_sub(self.used.get());
        let cap = cap.min(self.limits.entry).min(remaining);
        let file = self.zip.by_index(i).map_err(|e| fail("3MF_ZIP", format!("cannot open part '{name}': {e}")))?;
        if file.encrypted() {
            return Err(fail("3MF_ZIP", format!("part '{name}' is encrypted")).into());
        }
        let declared = file.size();
        if declared > cap {
            return Err(fail("3MF_SIZE_LIMIT", format!("part '{name}' declares {declared} decompressed bytes (limit {cap})")).into());
        }
        let hit = Cell::new(false);
        let mut r = BufReader::with_capacity(64 * 1024, Capped { inner: file, left: cap, hit: &hit, used: &self.used });
        let out = f(&mut r, declared);
        drop(r);
        if hit.get() {
            return Err(fail("3MF_SIZE_LIMIT", format!("part '{name}' decompresses past the limit of {cap} bytes")).into());
        }
        out
    }

    /// Read a small part completely (relationships, configs).
    pub fn read_small(&mut self, i: usize) -> Result<Vec<u8>, Fail> {
        let name = self.names.get(i).cloned().unwrap_or_default();
        self.stream(i, limits::MAX_SMALL_PART_BYTES, |r, declared| -> Result<Vec<u8>, Fail> {
            let mut v = Vec::with_capacity(usize::try_from(declared.min(limits::MAX_SMALL_PART_BYTES)).unwrap_or(0));
            r.read_to_end(&mut v).map_err(|e| fail("3MF_ZIP", format!("cannot read part '{name}': {e}")))?;
            Ok(v)
        })
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn names_normalise_and_targets_resolve() {
        assert_eq!(norm("/3D/3dmodel.model"), "3d/3dmodel.model");
        assert_eq!(norm("3D\\My%20Part.model"), "3d/my part.model");
        assert_eq!(norm("/bad%zz%4"), "bad%zz%4");
        assert_eq!(resolve_target("", "/3D/3dmodel.model"), "3D/3dmodel.model");
        assert_eq!(resolve_target("3D", "Textures/a.png"), "3D/Textures/a.png");
        assert_eq!(resolve_target("3D", "../Metadata/./t.png"), "Metadata/t.png");
        assert_eq!(resolve_target("", "../../x"), "x");
    }
}
