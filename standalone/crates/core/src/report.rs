//! Fidelity report — mandatory for every import and export.
//!
//! Categories and semantics follow the format-adapter contract:
//! Read / Converted / Approximated / Dropped / Warning / Error, each entry
//! with a severity. UIs show Dropped and Error prominently before confirming.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Read,
    Converted,
    Approximated,
    Dropped,
    Warning,
    Error,
}

impl Category {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => Self::Read,
            1 => Self::Converted,
            2 => Self::Approximated,
            3 => Self::Dropped,
            4 => Self::Warning,
            5 => Self::Error,
            _ => return None,
        })
    }
    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
}

impl Severity {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => Self::Info,
            1 => Self::Low,
            2 => Self::Medium,
            3 => Self::High,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportEntry {
    pub category: Category,
    pub severity: Severity,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FidelityReport {
    /// e.g. "import" / "export".
    pub operation: String,
    /// Plugin id + version that produced it (provenance, spec §9.8).
    pub adapter: String,
    pub entries: Vec<ReportEntry>,
}

impl FidelityReport {
    pub fn new(operation: impl Into<String>, adapter: impl Into<String>) -> Self {
        Self { operation: operation.into(), adapter: adapter.into(), entries: Vec::new() }
    }

    pub fn push(&mut self, category: Category, severity: Severity, code: impl Into<String>, message: impl Into<String>) {
        self.entries.push(ReportEntry { category, severity, code: code.into(), message: message.into() });
    }
    pub fn read(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Read, Severity::Info, code, message);
    }
    pub fn converted(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Converted, Severity::Low, code, message);
    }
    pub fn approximated(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Approximated, Severity::Medium, code, message);
    }
    pub fn dropped(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Dropped, Severity::High, code, message);
    }
    pub fn warning(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Warning, Severity::Medium, code, message);
    }
    pub fn error(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Error, Severity::High, code, message);
    }

    pub fn has_errors(&self) -> bool {
        self.entries.iter().any(|e| e.category == Category::Error)
    }
    pub fn count(&self, c: Category) -> usize {
        self.entries.iter().filter(|e| e.category == c).count()
    }
    /// Entries the UI must surface before export confirmation.
    pub fn prominent(&self) -> impl Iterator<Item = &ReportEntry> {
        self.entries.iter().filter(|e| matches!(e.category, Category::Dropped | Category::Error))
    }

    /// Human-readable multi-line summary (CLI output).
    pub fn to_text(&self) -> String {
        let mut s = format!("{} report ({}): ", self.operation, self.adapter);
        let cats = [
            Category::Read,
            Category::Converted,
            Category::Approximated,
            Category::Dropped,
            Category::Warning,
            Category::Error,
        ];
        let counts: Vec<String> = cats.iter().map(|c| format!("{:?}={}", c, self.count(*c))).collect();
        s.push_str(&counts.join(" "));
        s.push('\n');
        for e in &self.entries {
            s.push_str(&format!("  [{:?}/{:?}] {}: {}\n", e.category, e.severity, e.code, e.message));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_roundtrip_u32() {
        for v in 0..6 {
            assert_eq!(Category::from_u32(v).unwrap().as_u32(), v);
        }
        assert!(Category::from_u32(6).is_none());
        assert!(Severity::from_u32(4).is_none());
    }

    #[test]
    fn prominent_filters_dropped_and_errors() {
        let mut r = FidelityReport::new("export", "test");
        r.read("A", "a");
        r.dropped("B", "b");
        r.error("C", "c");
        r.warning("D", "d");
        let codes: Vec<_> = r.prominent().map(|e| e.code.as_str()).collect();
        assert_eq!(codes, ["B", "C"]);
        assert!(r.has_errors());
        assert!(r.to_text().contains("Dropped=1"));
    }

    #[test]
    fn json_shape_is_stable() {
        let mut r = FidelityReport::new("import", "x@1");
        r.converted("AXIS", "Z-up to Y-up");
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(
            j,
            r#"{"operation":"import","adapter":"x@1","entries":[{"category":"converted","severity":"low","code":"AXIS","message":"Z-up to Y-up"}]}"#
        );
    }
}
