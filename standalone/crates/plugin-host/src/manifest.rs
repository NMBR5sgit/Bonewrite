//! `plugin.toml` manifest (spec §9.6) and package layout (spec §9.5).
//!
//! Spec fields are honoured verbatim. Bonewrite additions (ADR-0011):
//! * `library` — optional binary base name (`"fmt_gltf"` → `fmt_gltf.dll` /
//!   `libfmt_gltf.so` / `libfmt_gltf.dylib`) inside `bin/<platform>/`.
//!   When absent the single native library in that directory is used.
//! * `[features]` — the §9.10 capability matrix (`skin_weights = "full"`, …).
//!
//! Unknown keys never fail parsing (forward compatibility); they are
//! returned by [`PluginManifest::unknown_keys`] so the host can report them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bw_plugin_abi::*;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    /// String per the spec ("1"); integers are accepted too.
    pub api_version: ApiVersion,
    pub kinds: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub library: Option<String>,
    #[serde(default)]
    pub importer: Option<ImporterSection>,
    #[serde(default)]
    pub exporter: Option<ExporterSection>,
    #[serde(default)]
    pub features: BTreeMap<String, String>,
    /// v4 suggester details (ADR-0066 slice 2); optional even for the kind.
    #[serde(default)]
    pub suggester: Option<SuggesterSection>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

/// `[suggester]`: what the user is shown before approving a suggester, and
/// which options name files.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct SuggesterSection {
    /// Licence of the model the plugin runs (shown at approval and in
    /// `bonewrite plugin inspect`; Bonewrite does not check it).
    #[serde(default)]
    pub model_licence: Option<String>,
    /// SHA-256 of the model file, 64 hex digits.
    #[serde(default)]
    pub model_sha256: Option<String>,
    /// Option names whose string values are file paths. The host
    /// canonicalises each one and lets the plugin read its directory
    /// (with the `read_files` capability), as it does for an import file.
    #[serde(default)]
    pub path_options: Vec<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ApiVersion {
    Text(String),
    Int(u32),
}

impl ApiVersion {
    /// Major ABI version ("1", "1.2" and 1 all give 1).
    pub fn major(&self) -> Option<u32> {
        match self {
            ApiVersion::Int(v) => Some(*v),
            ApiVersion::Text(s) => s.split('.').next()?.trim().parse().ok(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ImporterSection {
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub mime: Vec<String>,
    #[serde(default)]
    pub sniff_bytes: Option<u32>,
    #[serde(default)]
    pub options_schema: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ExporterSection {
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Pre-flight requirements, e.g. ["skeleton", "skin"].
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub options_schema: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

/// Capabilities understood by this host. A manifest declaring anything
/// else is rejected: the user cannot meaningfully approve an unknown power.
pub const KNOWN_CAPABILITIES: &[&str] = &["read_files", "write_files", "network", "spawn_processes"];

/// Exporter `requires` values understood by the host pre-flight.
pub const KNOWN_REQUIREMENTS: &[&str] = &["mesh", "skeleton", "skin", "materials", "morph_targets"];

/// Maximum header sniff length the host will read for `can_read`/`probe`.
pub const MAX_SNIFF_BYTES: u32 = 4096;
pub const DEFAULT_SNIFF_BYTES: u32 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError(pub String);

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid plugin manifest: {}", self.0)
    }
}
impl std::error::Error for ManifestError {}

pub fn kind_bit(kind: &str) -> Option<u32> {
    Some(match kind {
        "importer" => RIG_KIND_IMPORTER,
        "exporter" => RIG_KIND_EXPORTER,
        "rig_template" => RIG_KIND_RIG_TEMPLATE,
        "rig_generator" => RIG_KIND_RIG_GENERATOR,
        "skinning_method" | "weighting" => RIG_KIND_SKINNING_METHOD,
        "template_pack" => RIG_KIND_TEMPLATE_PACK,
        "retargeter" => RIG_KIND_RETARGETER,
        "validator" => RIG_KIND_VALIDATOR,
        "viewport_tool" | "tool" => RIG_KIND_TOOL,
        "export_preset" => RIG_KIND_EXPORT_PRESET,
        "integration" => RIG_KIND_INTEGRATION,
        "suggester" => RIG_KIND_SUGGESTER,
        "script" => RIG_KIND_SCRIPT,
        _ => return None,
    })
}

fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.contains('.')
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
}

fn valid_ext(e: &str) -> bool {
    !e.is_empty() && e.len() <= 16 && e.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn valid_file_stem(s: &str) -> bool {
    !s.is_empty() && !s.contains(['/', '\\', ':']) && s != "." && s != ".."
}

impl PluginManifest {
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let m: PluginManifest = toml::from_str(text).map_err(|e| ManifestError(e.to_string()))?;
        m.check()?;
        Ok(m)
    }

    fn check(&self) -> Result<(), ManifestError> {
        let bad = |s: String| Err(ManifestError(s));
        if !valid_id(&self.id) {
            return bad(format!("id '{}' must be reverse-DNS style: lowercase [a-z0-9._-] with at least one '.'", self.id));
        }
        if self.name.trim().is_empty() {
            return bad("name is empty".into());
        }
        if self.version.trim().is_empty() {
            return bad("version is empty".into());
        }
        if self.api_version.major().is_none() {
            return bad(format!("api_version {:?} is not a number", self.api_version));
        }
        if self.kinds.is_empty() {
            return bad("kinds is empty".into());
        }
        for k in &self.kinds {
            if kind_bit(k).is_none() {
                return bad(format!("unknown kind '{k}'"));
            }
        }
        for c in &self.capabilities {
            if !KNOWN_CAPABILITIES.contains(&c.as_str()) {
                return bad(format!("unknown capability '{c}' (known: {})", KNOWN_CAPABILITIES.join(", ")));
            }
        }
        if let Some(l) = &self.library
            && !valid_file_stem(l)
        {
            return bad(format!("library '{l}' must be a bare file stem"));
        }
        let has = |bit| self.kind_mask() & bit != 0;
        if has(RIG_KIND_IMPORTER) != self.importer.is_some() {
            return bad("kind 'importer' and an [importer] table must appear together".into());
        }
        if has(RIG_KIND_EXPORTER) != self.exporter.is_some() {
            return bad("kind 'exporter' and an [exporter] table must appear together".into());
        }
        if let Some(i) = &self.importer {
            if i.extensions.is_empty() {
                return bad("[importer] extensions is empty".into());
            }
            if let Some(e) = i.extensions.iter().find(|e| !valid_ext(e)) {
                return bad(format!("[importer] extension '{e}' must be lowercase alphanumeric without a dot"));
            }
            if i.sniff_bytes.is_some_and(|n| n == 0 || n > MAX_SNIFF_BYTES) {
                return bad(format!("[importer] sniff_bytes must be 1..={MAX_SNIFF_BYTES}"));
            }
        }
        if let Some(x) = &self.exporter {
            if x.extensions.is_empty() {
                return bad("[exporter] extensions is empty".into());
            }
            if let Some(e) = x.extensions.iter().find(|e| !valid_ext(e)) {
                return bad(format!("[exporter] extension '{e}' must be lowercase alphanumeric without a dot"));
            }
            if let Some(r) = x.requires.iter().find(|r| !KNOWN_REQUIREMENTS.contains(&r.as_str())) {
                return bad(format!("[exporter] unknown requirement '{r}'"));
            }
        }
        if let Some(s) = &self.suggester {
            if !has(RIG_KIND_SUGGESTER) {
                return bad("a [suggester] table needs kind 'suggester'".into());
            }
            if let Some(h) = &s.model_sha256
                && !(h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
            {
                return bad(format!("[suggester] model_sha256 '{h}' must be 64 hexadecimal digits"));
            }
            if let Some(p) = s.path_options.iter().find(|p| p.trim().is_empty()) {
                return bad(format!("[suggester] path_options entry '{p}' is empty"));
            }
        }
        Ok(())
    }

    /// True when the manifest declares a suggester the host can run: kind
    /// `suggester` and `api_version >= 4`. A v1–v3 manifest may list the
    /// kind (it was accepted with no entry points); it is then not used.
    pub fn runs_suggester(&self) -> bool {
        self.kind_mask() & RIG_KIND_SUGGESTER != 0 && self.api_version.major().is_some_and(|v| v >= RIG_API_V4)
    }

    pub fn kind_mask(&self) -> u32 {
        self.kinds.iter().filter_map(|k| kind_bit(k)).fold(0, |a, b| a | b)
    }

    pub fn declares(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    pub fn sniff_bytes(&self) -> usize {
        self.importer.as_ref().and_then(|i| i.sniff_bytes).unwrap_or(DEFAULT_SNIFF_BYTES) as usize
    }

    pub fn imports_ext(&self, ext: &str) -> bool {
        self.importer.as_ref().is_some_and(|i| i.extensions.iter().any(|e| e == ext))
    }
    pub fn exports_ext(&self, ext: &str) -> bool {
        self.exporter.as_ref().is_some_and(|x| x.extensions.iter().any(|e| e == ext))
    }

    /// Keys this host does not understand (dotted paths), for reporting.
    pub fn unknown_keys(&self) -> Vec<String> {
        let mut v: Vec<String> = self.extra.keys().cloned().collect();
        if let Some(i) = &self.importer {
            v.extend(i.extra.keys().map(|k| format!("importer.{k}")));
        }
        if let Some(x) = &self.exporter {
            v.extend(x.extra.keys().map(|k| format!("exporter.{k}")));
        }
        if let Some(s) = &self.suggester {
            v.extend(s.extra.keys().map(|k| format!("suggester.{k}")));
        }
        v
    }
}

/// `bin/<platform>/` directory name for the running target (spec §9.5).
pub fn platform_dir() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => "macos-universal".to_string(),
        os => format!("{os}-{arch}"),
    }
}

/// Locate the native library of a package rooted at `pkg`.
pub fn locate_library(pkg: &Path, manifest: &PluginManifest) -> Result<PathBuf, ManifestError> {
    let dir = pkg.join("bin").join(platform_dir());
    let (pre, suf) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    if let Some(stem) = &manifest.library {
        let p = dir.join(format!("{pre}{stem}{suf}"));
        return if p.is_file() { Ok(p) } else { Err(ManifestError(format!("library not found: {}", p.display()))) };
    }
    let entries = std::fs::read_dir(&dir).map_err(|e| ManifestError(format!("{}: {e}", dir.display())))?;
    let mut libs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.to_string_lossy().ends_with(suf))
        .collect();
    libs.sort();
    match libs.len() {
        1 => Ok(libs.remove(0)),
        0 => Err(ManifestError(format!("no {suf} library in {}", dir.display()))),
        n => Err(ManifestError(format!("{n} libraries in {}; set `library` in plugin.toml", dir.display()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC_EXAMPLE: &str = r#"
id            = "com.example.format.pmx"
name          = "MMD PMX Importer/Exporter"
version       = "1.2.0"
api_version   = "1"
kinds         = ["importer", "exporter"]
license       = "MIT"
capabilities  = ["read_files", "write_files"]

[importer]
extensions    = ["pmx", "pmd"]
mime          = ["application/x-pmx"]
sniff_bytes   = 4
options_schema = "schema/importer.json"

[exporter]
extensions    = ["pmx"]
requires      = ["skeleton", "skin"]
options_schema = "schema/exporter.json"
"#;

    #[test]
    fn spec_example_parses() {
        let m = PluginManifest::parse(SPEC_EXAMPLE).unwrap();
        assert_eq!(m.api_version.major(), Some(1));
        assert_eq!(m.kind_mask(), RIG_KIND_IMPORTER | RIG_KIND_EXPORTER);
        assert!(m.imports_ext("pmd") && m.exports_ext("pmx") && !m.exports_ext("pmd"));
        assert_eq!(m.sniff_bytes(), 4);
        assert!(m.declares("write_files") && !m.declares("network"));
        assert!(m.unknown_keys().is_empty());
    }

    fn with(replace: &str, by: &str) -> Result<PluginManifest, ManifestError> {
        PluginManifest::parse(&SPEC_EXAMPLE.replacen(replace, by, 1))
    }

    #[test]
    fn rejects_bad_fields() {
        assert!(with("com.example.format.pmx", "NoDots").is_err());
        assert!(with("com.example.format.pmx", "a..b").is_err());
        assert!(with(r#"api_version   = "1""#, r#"api_version = "x""#).is_err());
        assert!(with(r#"["importer", "exporter"]"#, r#"["importer", "exporter", "teleporter"]"#).is_err());
        assert!(with(r#"["read_files", "write_files"]"#, r#"["read_files", "root_shell"]"#).is_err());
        assert!(with(r#"["pmx", "pmd"]"#, r#"[".pmx"]"#).is_err());
        assert!(with("sniff_bytes   = 4", "sniff_bytes = 0").is_err());
        assert!(with(r#"["skeleton", "skin"]"#, r#"["vibes"]"#).is_err());
        assert!(with(r#"kinds         = ["importer", "exporter"]"#, r#"kinds = ["importer"]"#).is_err(), "exporter table without kind");
        assert!(PluginManifest::parse("not = [toml").is_err());
        assert!(PluginManifest::parse("").is_err());
    }

    #[test]
    fn integer_api_version_and_unknown_keys() {
        let m = with(r#"api_version   = "1""#, "api_version = 1\nfuture_key = 3").unwrap();
        assert_eq!(m.api_version.major(), Some(1));
        assert_eq!(m.unknown_keys(), ["future_key"]);
        let m = with("sniff_bytes   = 4", "sniff_bytes = 4\nmagic = \"x\"").unwrap();
        assert_eq!(m.unknown_keys(), ["importer.magic"]);
        assert_eq!(with(r#"api_version   = "1""#, r#"api_version = "2.3""#).unwrap().api_version.major(), Some(2));
    }

    #[test]
    fn library_stem_must_be_bare() {
        assert!(with("license", "library = \"../evil\"\nlicense").is_err());
        assert!(with("license", "library = \"fmt_pmx\"\nlicense").is_ok());
    }

    const SUGGESTER: &str = r#"
id = "com.example.suggest"
name = "Example suggester"
version = "1.0.0"
api_version = "4"
kinds = ["suggester"]
capabilities = ["read_files"]

[suggester]
model_licence = "CC-BY-4.0"
model_sha256 = "0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789abcdef"
path_options = ["file"]
"#;

    #[test]
    fn suggester_section() {
        let m = PluginManifest::parse(SUGGESTER).unwrap();
        assert!(m.runs_suggester());
        let s = m.suggester.as_ref().unwrap();
        assert_eq!(s.model_licence.as_deref(), Some("CC-BY-4.0"));
        assert_eq!(s.path_options, ["file"]);
        assert!(m.unknown_keys().is_empty());
        let bad = |from: &str, to: &str| PluginManifest::parse(&SUGGESTER.replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("0123456789abcdef0123", "xyz").contains("64 hexadecimal"));
        assert!(bad(r#"["suggester"]"#, r#"["tool"]"#).contains("needs kind 'suggester'"));
        assert!(bad(r#"["file"]"#, r#"[" "]"#).contains("empty"));
        // A v3 manifest may still list the kind (accepted since v1, no entry points).
        let v3 = PluginManifest::parse(&SUGGESTER.replacen(r#"api_version = "4""#, r#"api_version = "3""#, 1)).unwrap();
        assert!(!v3.runs_suggester());
        let m = PluginManifest::parse(&SUGGESTER.replacen("path_options", "future = 1\npath_options", 1)).unwrap();
        assert_eq!(m.unknown_keys(), ["suggester.future"]);
    }

    #[test]
    fn platform_dir_matches_spec_layout() {
        let d = platform_dir();
        #[cfg(all(windows, target_arch = "x86_64"))]
        assert_eq!(d, "windows-x86_64");
        assert!(!d.is_empty());
    }
}
