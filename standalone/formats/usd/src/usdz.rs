//! USDZ packages (https://openusd.org/release/spec_usdz.html): a zip
//! archive whose entries are stored (no compression, no encryption), whose
//! file data starts on a 64-byte boundary (the padding goes in the local
//! header's extra field) and whose first entry is the default layer.
//!
//! Writing goes through the workspace `zip` crate (as `bw_project` does)
//! with `CompressionMethod::Stored`, a fixed timestamp and 64-byte
//! alignment, so identical input gives identical bytes. Reading accepts
//! any zip the crate reads and keeps every entry in memory.

use std::io::{Cursor, Read, Write};

/// `PK\x03\x04`: a zip local file header.
pub const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";

/// Data alignment the USDZ spec requires.
pub const ALIGN: u16 = 64;

/// Pack `entries` (name, bytes) in order; the first must be the layer.
pub fn write(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut out);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644)
            .with_alignment(ALIGN);
        for (name, data) in entries {
            zw.start_file(name.as_str(), opts).map_err(|e| e.to_string())?;
            zw.write_all(data).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
    }
    Ok(out.into_inner())
}

/// The entries of a package, in archive order.
pub struct Package {
    pub entries: Vec<(String, Vec<u8>)>,
    /// Entries that were compressed (the spec requires stored entries).
    pub compressed: Vec<String>,
}

impl Package {
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_slice())
    }
}

/// Every entry larger than this is refused (a zip bomb guard).
const MAX_ENTRY: u64 = 1 << 31;

pub fn read(bytes: &[u8]) -> Result<Package, String> {
    let mut za = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("not a readable zip archive: {e}"))?;
    let mut entries = Vec::with_capacity(za.len());
    let mut compressed = Vec::new();
    for i in 0..za.len() {
        let mut f = za.by_index(i).map_err(|e| format!("zip entry {i}: {e}"))?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().map_err(|e| format!("zip entry {i}: {e}"))?.replace('\\', "/");
        if f.size() > MAX_ENTRY {
            return Err(format!("zip entry '{name}' is too large ({} bytes)", f.size()));
        }
        if f.compression() != zip::CompressionMethod::Stored {
            compressed.push(name.clone());
        }
        let mut data = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut data).map_err(|e| format!("zip entry '{name}': {e}"))?;
        entries.push((name, data));
    }
    if entries.is_empty() {
        return Err("the package is empty".into());
    }
    Ok(Package { entries, compressed })
}

/// Join a package-relative asset path to the directory of `base` (an entry
/// name), resolving `.` and `..`. `None` when it climbs out of the package.
pub fn join(base: &str, asset: &str) -> Option<String> {
    let asset = asset.replace('\\', "/");
    let mut parts: Vec<&str> = if asset.starts_with('/') { Vec::new() } else { base.rsplit_once('/').map_or(Vec::new(), |(d, _)| d.split('/').collect()) };
    for p in asset.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}
