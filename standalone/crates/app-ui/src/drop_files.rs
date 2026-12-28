//! Files dropped on the Studio window (ADR-0077): each kind of file goes
//! where its own file button takes it, so everything Studio can read by a
//! dialog it can also read by drag and drop.
//!
//! | Dropped | Goes to |
//! |---|---|
//! | model, `.bonewrite`, `.zip`, `.rar`, folder | File → Open (asks first when there are unsaved changes) |
//! | `.bwskel` | File → Load skeleton (empty scene) or Load skeleton and fit to model (a scene with meshes) |
//! | `.rigplugin` | Plugins → Install / update (the review dialog; nothing is installed yet) |
//! | image | the base colour texture of the one material it can mean (Inspector → Set base colour texture) |
//! | `.json` | Assist → Load skeleton suggestion |

use super::Studio;
use bw_core::naming::{PLUGIN_BUNDLE_EXTENSION, SKELETON_EXTENSION};
use std::path::Path;

/// Image files a material texture is set from (the Inspector's dialog).
pub const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];

/// Where a dropped file goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropKind {
    /// File → Open: a model, a project, an archive or a folder.
    Open,
    /// A saved skeleton (`.bwskel`).
    Skeleton,
    /// A plugin package (`.rigplugin`).
    Plugin,
    /// A texture image.
    Image,
    /// A skeleton suggestion (`bonewrite.suggestion/1` JSON).
    Suggestion,
    /// Nothing in Studio reads it.
    Unsupported,
}

impl Studio {
    /// What dropping `path` does, by its extension (a `.zip` that is really
    /// a RAR, or the reverse, is still read as what it is); a format an
    /// importer claims opens as a model.
    pub fn drop_kind(&self, path: &Path) -> DropKind {
        if path.is_dir() || bw_builtins::archive::is_archive(path) {
            return DropKind::Open;
        }
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if ext == SKELETON_EXTENSION {
            DropKind::Skeleton
        } else if ext == PLUGIN_BUNDLE_EXTENSION {
            DropKind::Plugin
        } else if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            DropKind::Image
        } else if self.import_filter().contains(&ext) {
            DropKind::Open
        } else if ext == "json" {
            DropKind::Suggestion
        } else {
            DropKind::Unsupported
        }
    }

    /// Handle the files dropped this frame: the first one, by its kind.
    pub fn drop_files(&mut self, dropped: &[std::path::PathBuf]) {
        let Some(p) = dropped.first() else { return };
        match self.drop_kind(p) {
            DropKind::Open => self.request_open(Some(p.clone())),
            DropKind::Skeleton if self.doc.scene.meshes.is_empty() => self.load_skeleton_path(p),
            DropKind::Skeleton => {
                self.open_fit_file(p);
            }
            DropKind::Plugin => self.review_plugin_install(p),
            DropKind::Image => match self.drop_texture_target() {
                Ok(material) => self.set_texture_from(material, p),
                Err(why) => self.status = format!("Texture not set from {}: {why}", p.display()),
            },
            DropKind::Suggestion if self.analysis_running() => {
                self.status = format!("{} not loaded: wait for Analyse to finish, then drop it again", p.display());
            }
            DropKind::Suggestion => {
                self.load_suggestion_file(p);
            }
            DropKind::Unsupported => {
                let mut kinds = self.import_filter();
                kinds.extend([SKELETON_EXTENSION, PLUGIN_BUNDLE_EXTENSION, "json"].map(String::from));
                kinds.extend(IMAGE_EXTENSIONS.map(String::from));
                kinds.sort();
                kinds.dedup();
                self.status = format!("{} cannot be read: Studio reads folders and .{}", p.display(), kinds.join(", ."));
            }
        }
        if dropped.len() > 1 {
            self.status = format!("{} (only the first of {} dropped files is used)", self.status, dropped.len());
        }
    }

    /// The material a dropped image is for: the selected mesh's only
    /// material, else the scene's only material.
    fn drop_texture_target(&self) -> Result<usize, String> {
        if let Some(mesh) = self.doc.selected_mesh() {
            match self.doc.mesh_materials(mesh).as_slice() {
                [m] => return Ok(m.index),
                [] => {}
                many => return Err(format!("the selected mesh has {} materials; use Set base colour texture… beside the one you mean in the Inspector", many.len())),
            }
        }
        match self.doc.scene.materials.len() {
            0 => Err("the scene has no material".into()),
            1 => Ok(0),
            n => Err(format!("the scene has {n} materials; select a mesh with one material, or use Set base colour texture… in the Inspector")),
        }
    }
}
