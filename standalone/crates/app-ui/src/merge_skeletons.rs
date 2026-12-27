//! Edit → Merge skeletons (ADR-0072): skeletons that are the same rig (same
//! bone name paths, transforms and properties) become one skeleton, each
//! mesh keeping its own inverse bind matrices. One undo step; what merged
//! and what was skipped, with reasons, is in the status line and the notes.

use crate::studio::Studio;
use bw_core::skeleton_merge::{MergeOptions, merge_skeletons};

impl Studio {
    pub fn merge_skeletons(&mut self) {
        self.doc.end_edit();
        match merge_skeletons(&self.doc.scene, &MergeOptions::default()) {
            Ok(m) => {
                let lines = m.report.lines();
                if m.is_noop() {
                    self.status = match m.report.skipped.first() {
                        Some(s) => format!("Nothing merged: {} ({} skipped; see the notes)", s.reason, m.report.skipped.len()),
                        None => "Nothing to merge: no two skeletons share bones by name".into(),
                    };
                    self.doc.notes = lines;
                    return;
                }
                match self.doc.run(m.cmd) {
                    Ok(()) => {
                        self.status = format!(
                            "Merged skeletons: {} -> {}, {} bone(s) unified{} (Ctrl+Z to undo)",
                            m.report.skeletons_before,
                            m.report.skeletons_after,
                            m.report.bones_unified,
                            if m.report.skipped.is_empty() { String::new() } else { format!(", {} skipped (see the notes)", m.report.skipped.len()) }
                        );
                        self.doc.notes = lines;
                    }
                    Err(e) => self.status = format!("Merge skeletons failed: {e}"),
                }
            }
            Err(e) => self.status = format!("Merge skeletons failed: {}", e.message),
        }
    }
}
