//! Hard caps against hostile packages. Every count that sizes an
//! allocation or a recursion is bounded here.

const MIB: u64 = 1 << 20;

/// Largest package file accepted from the host.
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 2048 * MIB;
/// Default (and maximum) decompression budget, total and per entry.
pub(crate) const MAX_UNCOMPRESSED_MIB: u64 = 1024;
/// Small XML parts held in memory (relationships, content types, vendor
/// configs).
pub(crate) const MAX_SMALL_PART_BYTES: u64 = 64 * MIB;
/// ZIP entries.
pub(crate) const MAX_ENTRIES: usize = 65_536;
/// XML element nesting.
pub(crate) const MAX_XML_DEPTH: usize = 64;
/// Model parts loaded through `p:path` (root included).
pub(crate) const MAX_PARTS: usize = 1024;
/// Component nesting below a build item.
pub(crate) const MAX_NESTING: usize = 64;
/// Scene nodes after expanding every instance.
pub(crate) const MAX_NODES: u64 = 1_000_000;
/// Errors listed one by one (the rest are counted).
pub(crate) const MAX_LISTED_ERRORS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Bytes decompressed from all entries together.
    pub total: u64,
    /// Bytes decompressed from one entry.
    pub entry: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { total: MAX_UNCOMPRESSED_MIB * MIB, entry: MAX_UNCOMPRESSED_MIB * MIB }
    }
}

impl Limits {
    /// Parse the import options (`max_uncompressed_mib` only lowers the cap).
    pub fn from_options(json: &str) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("import options are not JSON: {e}"))?;
        let Some(obj) = v.as_object() else { return Err("import options must be a JSON object".into()) };
        let mut l = Self::default();
        for (k, v) in obj {
            match k.as_str() {
                "max_uncompressed_mib" => {
                    let n = v.as_u64().filter(|n| (1..=MAX_UNCOMPRESSED_MIB).contains(n)).ok_or_else(|| {
                        format!("max_uncompressed_mib must be an integer 1..={MAX_UNCOMPRESSED_MIB}, got {v}")
                    })?;
                    l.total = n * MIB;
                    l.entry = n * MIB;
                }
                other => return Err(format!("unknown import option '{other}'")),
            }
        }
        Ok(l)
    }
}
