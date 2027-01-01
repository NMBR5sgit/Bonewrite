//! Bonewrite Studio desktop shell (spec §9.2 layer 5).
//!
//! * [`document`]: the open scene, undo history and reports (no UI).
//! * [`recovery`]: autosave sessions and crash recovery (no UI).
//! * [`scene_view`]: IR → viewport data, deformation, bone and mesh picking.
//! * [`settings`]: accessibility preferences and `settings.json` (no UI);
//!   [`theme`] applies them to egui (ADR-0037).
//! * [`help`]: the in-app help (bundled documents, Markdown renderer, search,
//!   About); [`shortcuts`]: the one table of keyboard shortcuts (ADR-0052).
//! * [`studio`]: the egui UI and the eframe app; [`studio::dock`] is the
//!   dockable panel layout (ADR-0033; how to add a panel is documented there).

pub mod bone_heat;
pub mod document;
pub mod document_pose_library;
pub mod test_pose;
pub mod document_retarget;
pub mod document_rig;
pub mod document_skin;
pub mod document_textures;
pub mod document_vrm;
pub mod document_pose_drivers;
pub mod document_workflow;
pub mod help;
pub mod fit_skeleton;
pub mod gizmo_math;
pub mod merge_skeletons;
pub mod paint_mode;
pub mod sculpt_mode;
pub mod pose_mode;
pub mod recovery;
pub mod scene_materials;
pub mod scene_view;
pub mod motion_library;
pub mod settings;
pub mod shortcuts;
pub mod studio;
pub mod theme;
pub mod timeline;

pub use document::{BoneRef, Document, Selection};
pub use scene_view::SceneView;
pub use studio::{Studio, StudioApp};

/// The Studio window icon: the branding PNG, decoded at compile time.
/// `None` only when the embedded PNG cannot be decoded (the reason is then
/// printed to stderr); callers warn and continue without an icon rather
/// than panicking at start-up.
pub fn window_icon() -> Option<eframe::egui::IconData> {
    let bytes = include_bytes!("../../../assets/branding/icons/bonewrite-256.png");
    match eframe::icon_data::from_png_bytes(bytes) {
        Ok(icon) => Some(icon),
        Err(e) => {
            eprintln!("warning: could not decode the window icon: {e}");
            None
        }
    }
}

#[cfg(test)]
mod icon_tests {
    #[test]
    fn the_window_icon_is_256x256_rgba() {
        let icon = super::window_icon().expect("the embedded PNG decodes");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_m1;
#[cfg(test)]
mod tests_m2;
#[cfg(test)]
mod tests_m2_exit;
#[cfg(test)]
mod tests_m3;
#[cfg(test)]
mod tests_m3_exit;
#[cfg(test)]
mod tests_m5;
#[cfg(test)]
mod tests_m5_exit;
#[cfg(test)]
mod tests_m6;
#[cfg(test)]
mod tests_m7;
#[cfg(test)]
mod tests_m7_assist;
#[cfg(test)]
mod tests_m8_crash;
#[cfg(test)]
mod tests_m10_a11y;
#[cfg(test)]
mod tests_m10_analyse;
#[cfg(test)]
mod tests_m10_recovery;
#[cfg(test)]
mod tests_m10_paint_cancel;
#[cfg(test)]
mod tests_ik_fk;
#[cfg(test)]
mod tests_pose_drivers;
#[cfg(test)]
mod tests_springs;
#[cfg(test)]
mod tests_timeline;
#[cfg(test)]
mod tests_help;
#[cfg(test)]
mod tests_vrm_panel;
#[cfg(test)]
mod tests_retarget_panel;
#[cfg(test)]
mod tests_face_capture;
#[cfg(test)]
mod tests_learned_panel;
#[cfg(test)]
mod tests_suggester_panel;
#[cfg(test)]
mod tests_export_panel;
#[cfg(test)]
mod tests_batch_export_panel;
#[cfg(test)]
mod tests_place_on_grid;
#[cfg(test)]
mod tests_merge_skeletons;
#[cfg(test)]
mod tests_fit_skeleton;
#[cfg(test)]
mod tests_viewport_gpu;
#[cfg(test)]
mod tests_gizmo_math;
#[cfg(test)]
mod tests_gizmo;
#[cfg(test)]
mod tests_bone_draw;
#[cfg(test)]
mod tests_gizmo_gpu;
#[cfg(test)]
mod tests_fit_markers_gpu;
#[cfg(test)]
mod tests_textures;
#[cfg(test)]
mod tests_zip_import;
