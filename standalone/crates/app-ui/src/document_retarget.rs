//! Retargeting and resampling on the open document (ADR-0055): each is one
//! undo step that adds or replaces one clip, and its fidelity report joins
//! the document's reports. The work is `bw_core::retarget`, shared with the
//! CLI and the MCP server.

use crate::document::Document;
use bw_core::retarget::{self as rt, RetargetPlan, RetargetRequest};
use bw_ir::IrScene;

/// Undo label of a retarget.
pub const RETARGET_LABEL: &str = "Retarget clip";
/// Undo label of a resample.
pub const RESAMPLE_LABEL: &str = "Resample clip";

impl Document {
    /// Retarget a clip of `motion` onto this scene as one undo step. The
    /// report (or the error report) is added to [`Document::reports`].
    pub fn retarget_from(&mut self, motion: &IrScene, req: &RetargetRequest) -> Result<RetargetPlan, String> {
        let plan = match rt::plan_request(motion, &self.scene, req) {
            Ok(p) => p,
            Err(e) => {
                self.reports.push(rt::error_report(rt::OPERATION, &e));
                return Err(e.to_string());
            }
        };
        let cmd = plan.cmd.clone();
        self.group(RETARGET_LABEL, |d| d.run(cmd))?;
        self.reports.push(plan.report.clone());
        Ok(plan)
    }

    /// Resample the clip `name` at `fps` keys per second as one undo step.
    /// Returns the keys per channel.
    pub fn resample_clip(&mut self, name: &str, fps: f64) -> Result<usize, String> {
        let plan = match rt::plan_resample(&self.scene, Some(name), fps) {
            Ok(p) => p,
            Err(e) => {
                self.reports.push(rt::error_report(rt::RESAMPLE_OPERATION, &e));
                return Err(e.to_string());
            }
        };
        let cmd = plan.cmd.clone();
        self.group(RESAMPLE_LABEL, |d| d.run(cmd))?;
        self.reports.push(plan.report);
        Ok(plan.keys)
    }
}
