//! Per-code occurrence counting: each code is reported once, with its
//! count and (optionally) the source names involved, in code order.

use bw_plugin_abi::sdk::SceneWriter;
use std::collections::{BTreeMap, BTreeSet};

/// Names listed in one message at most; the rest are summarised.
const MAX_NAMES: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Note {
    pub category: u32,
    pub severity: u32,
    pub message: &'static str,
    pub count: usize,
    pub names: BTreeSet<String>,
    /// Occurrences under names beyond [`MAX_NAMES`] (not listed).
    pub unlisted: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Tally {
    pub notes: BTreeMap<&'static str, Note>,
}

impl Tally {
    /// Count `n` occurrences (nothing when `n == 0`).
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

    /// Count one occurrence of `name` under `code`.
    pub fn name(
        &mut self,
        code: &'static str,
        category: u32,
        severity: u32,
        message: &'static str,
        name: &str,
    ) {
        self.names(code, category, severity, message, name, 1);
    }

    /// Count `n` occurrences of `name` under `code` (nothing when `n == 0`).
    pub fn names(
        &mut self,
        code: &'static str,
        category: u32,
        severity: u32,
        message: &'static str,
        name: &str,
        n: usize,
    ) {
        if n == 0 {
            return;
        }
        let e = self.entry(code, category, severity, message);
        e.count += n;
        if e.names.contains(name) {
            return;
        }
        if e.names.len() < MAX_NAMES {
            e.names.insert(name.to_string());
        } else {
            e.unlisted += n;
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
            names: BTreeSet::new(),
            unlisted: 0,
        })
    }

    pub fn flush(&mut self, w: &mut SceneWriter<'_>) {
        for (code, n) in std::mem::take(&mut self.notes) {
            let msg = if n.names.is_empty() {
                format!("{} (count {})", n.message, n.count)
            } else {
                let list: Vec<&str> = n.names.iter().map(String::as_str).collect();
                let more = if n.unlisted > 0 {
                    format!(", +{} occurrence(s) under further names", n.unlisted)
                } else {
                    String::new()
                };
                format!(
                    "{} (count {}; names: {}{more})",
                    n.message,
                    n.count,
                    list.join(", ")
                )
            };
            w.report(n.category, n.severity, code, &msg);
        }
    }
}
