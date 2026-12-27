//! Bonewrite application services (spec §9.2 layer 2).
//!
//! * [`report`] — fidelity/conversion report (spec §6.5.3, format-adapter contract).
//! * [`command`] — serializable scene mutations; every apply returns its inverse.
//! * [`history`] — unlimited undo/redo with transactions (ADR-0008).
//! * [`ops`] — structural skeleton helpers (topological reorder + skin remap).
//! * [`rig_tools`] — bone construction, mirror/radial symmetry and rename
//!   tools; each returns one undoable command.
//! * [`mesh_tools`] — merge several meshes (world transforms baked in) into one
//!   undoable batch.
//! * [`placement`] — place on grid: ground (and centre) the drawn rest pose
//!   as one undoable command (ADR-0067); drawn bounds and the off-grid rule.
//! * [`retarget`] — retarget a clip onto another skeleton, or resample one,
//!   as one undoable clip command with its fidelity report (ADR-0055).
//!
//! This crate knows no file formats (spec §9.1).

pub mod command;
pub mod export_profile;
pub mod history;
pub mod mech_tools;
pub mod mesh_tools;
pub mod ops;
pub mod placement;
pub mod report;
pub mod retarget;
pub mod rig_tools;
pub mod skeleton_merge;

pub use command::{BoneProps, Cmd, CmdError};
pub use history::{DEFAULT_UNDO_BUDGET_BYTES, History};
pub use report::{Category, FidelityReport, ReportEntry, Severity};

/// Product naming constants (ADR-0003). Single source so a rename is one line.
pub mod naming {
    pub const PRODUCT: &str = "Bonewrite";
    pub const CLI_BINARY: &str = "bonewrite";
    pub const GUI_BINARY: &str = "bonewrite-studio";
    pub const PROJECT_EXTENSION: &str = "bonewrite";
    pub const PROJECT_FORMAT_ID: &str = "bonewrite.project";
    /// Reusable skeleton files (spec §6.2.3, ADR-0018).
    pub const SKELETON_EXTENSION: &str = "bwskel";
    pub const SKELETON_FORMAT_ID: &str = "bonewrite.skeleton";
    /// Distributable plugin bundle (spec §9.5 `*.rigplugin`, ADR-0026).
    pub const PLUGIN_BUNDLE_EXTENSION: &str = "rigplugin";
    /// Native plugin worker process (ADR-0029).
    pub const WORKER_BINARY: &str = "bonewrite-worker";
    /// Model Context Protocol server for AI agents (ADR-0044).
    pub const MCP_BINARY: &str = "bonewrite-mcp";
    /// Crash reports live in `<user data dir>/crashes` (ADR-0034).
    pub const CRASH_DIR: &str = "crashes";
}
