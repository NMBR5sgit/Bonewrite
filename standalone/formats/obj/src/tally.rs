//! Per-code occurrence counting: each code is reported once, with its
//! count and (optionally) the source keywords involved, in code order.

use bw_plugin_abi::sdk::SceneWriter;
use std::collections::{BTreeMap, BTreeSet};

/// Keywords listed in one message at most; the rest are summarised.
const MAX_KEYWORDS: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Note {
    pub category: u32,
    pub severity: u32,
    pub message: &'static str,
    pub count: usize,
    pub keywords: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Tally {
    pub notes: BTreeMap<&'static str, Note>,
}

impl Tally {
    pub fn add(
        &mut self,
        code: &'static str,
        category: u32,
        severity: u32,
        message: &'static str,
        n: usize,
    ) {
        if n > 0 {
            self.entry(code, category, severity, message).count += n;
        }
    }

    /// Count one occurrence of `keyword` under `code`.
    pub fn keyword(
        &mut self,
        code: &'static str,
        category: u32,
        severity: u32,
        message: &'static str,
        keyword: &str,
    ) {
        let e = self.entry(code, category, severity, message);
        e.count += 1;
        if e.keywords.len() < MAX_KEYWORDS || e.keywords.contains(keyword) {
            e.keywords.insert(keyword.to_string());
        }
    }

    fn entry(
        &mut self,
        code: &'static str,
        category: u32,
        severity: u32,
        message: &'static str,
    ) -> &mut Note {
        self.notes.entry(code).or_insert(Note {
            category,
            severity,
            message,
            count: 0,
            keywords: BTreeSet::new(),
        })
    }

    #[cfg(test)]
    pub fn has(&self, code: &str) -> bool {
        self.notes.contains_key(code)
    }

    pub fn merge(&mut self, other: Tally) {
        for (code, n) in other.notes {
            let e = self.entry(code, n.category, n.severity, n.message);
            e.count += n.count;
            for k in n.keywords {
                if e.keywords.len() < MAX_KEYWORDS {
                    e.keywords.insert(k);
                }
            }
        }
    }

    pub fn flush(&mut self, w: &mut SceneWriter<'_>) {
        for (code, n) in std::mem::take(&mut self.notes) {
            let msg = if n.keywords.is_empty() {
                format!("{} (count {})", n.message, n.count)
            } else {
                let list: Vec<&str> = n.keywords.iter().map(String::as_str).collect();
                format!(
                    "{} (count {}; keywords: {})",
                    n.message,
                    n.count,
                    list.join(", ")
                )
            };
            w.report(n.category, n.severity, code, &msg);
        }
    }
}
