//! The one place that names concrete format plugins (ADR-0013). Core, rig
//! engine and UI code never do; binaries get their registry from here.
//!
//! [`batch`] is the export orchestration every front end shares (one
//! export path, export target lists, batch runs; ADR-0069). It is
//! format-agnostic: the registry picks formats by extension.
//!
//! [`archive`] opens `.zip` model archives (ADR-0070); [`batch::import_one`]
//! sends `.zip` files there, so every front end reads them.

pub mod archive;
pub mod batch;
pub mod folder;

use bw_plugin_abi::PluginEntry;
use bw_plugin_host::{Registry, Trust};
use std::path::{Path, PathBuf};

/// Format plugins compiled into the binaries, in registration order.
pub fn entries() -> Vec<PluginEntry> {
    vec![fmt_gltf::ENTRY, fmt_fbx::ENTRY, fmt_obj::ENTRY, fmt_stl::ENTRY, fmt_ply::ENTRY, fmt_3mf::ENTRY, fmt_bvh::ENTRY, fmt_dae::ENTRY, fmt_usd::ENTRY, fmt_urdf::ENTRY, fmt_abc::ENTRY, fmt_pmx::ENTRY, fmt_x3d::ENTRY, fmt_blend::ENTRY]
}

/// Where native plugin packages run (spec Â§9.9 crash isolation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Isolation {
    /// In a `bonewrite-worker` process (ADR-0029).
    Worker(PathBuf),
    /// In this process: no worker executable was found next to it.
    InProcess,
}

impl Isolation {
    /// What [`add_loaders`] will use for this executable.
    pub fn detect() -> Self {
        bw_worker::WorkerLoader::find_exe().map_or(Self::InProcess, Self::Worker)
    }

    /// One line for the plugin manager and `--list-plugins`.
    pub fn describe(&self) -> String {
        match self {
            Self::Worker(p) => format!("native plugin packages run in a worker process ({}); a crash fails only that operation", p.display()),
            Self::InProcess => format!(
                "{}{} not found next to this program: native plugin packages run in-process, so a crashing plugin can close the application",
                bw_worker::WORKER_EXE,
                std::env::consts::EXE_SUFFIX
            ),
        }
    }
}

/// Package loaders beyond the native one (ADR-0025), in order: sandboxed
/// WASM modules (`module.wasm`, ADR-0027), then the worker process for
/// native packages (ADR-0029) when its executable is installed. Built-ins
/// always run in-process. Returns where native packages will run.
pub fn add_loaders(reg: &mut Registry) -> Isolation {
    reg.add_loader(Box::new(bw_plugin_wasm::WasmLoader::new()));
    let iso = Isolation::detect();
    if let Isolation::Worker(exe) = &iso {
        reg.add_loader(Box::new(bw_worker::WorkerLoader::new(exe.clone())));
    }
    iso
}

/// A registry with every built-in and the package loaders, then the
/// packages found in each of `plugin_dirs`, in order. Returns failed loads
/// as (path, message); they are never silently ignored.
pub fn registry(trust: Trust, plugin_dirs: &[impl AsRef<Path>]) -> (Registry, Vec<(PathBuf, String)>) {
    let mut reg = Registry::new(trust);
    let _ = add_loaders(&mut reg); // callers show `Isolation::detect()`
    let mut failed = Vec::new();
    for e in entries() {
        if let Err(e) = reg.register_builtin(e) {
            failed.push((PathBuf::from("<builtin>"), e.to_string()));
        }
    }
    for d in plugin_dirs {
        let d = d.as_ref();
        if !d.is_dir() {
            failed.push((d.to_path_buf(), "plugin directory does not exist".into()));
            continue;
        }
        for (p, r) in reg.load_dir(d) {
            if let Err(e) = r {
                failed.push((p, e.to_string()));
            }
        }
    }
    (reg, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_register_and_missing_dirs_are_reported() {
        let missing = std::env::temp_dir().join("bw_builtins_no_such_dir_7f3a");
        let (reg, failed) = registry(Trust::default(), &[&missing]);
        assert_eq!(reg.plugins().len(), entries().len());
        // Every built-in format reads and writes (DAE and 3MF since ADR-0060).
        let ids = [
            fmt_gltf::PLUGIN_ID,
            fmt_fbx::PLUGIN_ID,
            fmt_obj::PLUGIN_ID,
            fmt_stl::PLUGIN_ID,
            fmt_ply::PLUGIN_ID,
            fmt_3mf::PLUGIN_ID,
            fmt_bvh::PLUGIN_ID,
            fmt_dae::PLUGIN_ID,
            fmt_usd::PLUGIN_ID,
            fmt_urdf::PLUGIN_ID,
            // MMD: reads PMX / PMD / VMD (ADR-0061), writes PMX / VMD (ADR-0064).
            fmt_pmx::PLUGIN_ID,
            // Alembic: reads caches (ADR-0063), writes baked mesh caches (ADR-0065).
            fmt_abc::PLUGIN_ID,
        ];
        // Import-only formats (X3D / VRML import, ADR-0062; Blender .blend, ADR-0068).
        let import_only = [fmt_x3d::PLUGIN_ID, fmt_blend::PLUGIN_ID];
        assert_eq!(ids.len() + import_only.len(), entries().len());
        for id in ids {
            assert!(reg.get(id).is_some_and(|p| p.has_importer() && p.has_exporter()), "{id}");
        }
        for id in import_only {
            assert!(reg.get(id).is_some_and(|p| p.has_importer() && !p.has_exporter()), "{id}");
        }
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, missing);
    }

    /// Blender files (plain and zstd-compressed) are picked by sniffing
    /// among all built-ins and read by the in-house reader (ADR-0068).
    #[test]
    fn blend_files_import_by_path() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/blend");
        let (reg, failed) = registry(Trust::default(), &[] as &[PathBuf]);
        assert!(failed.is_empty(), "{failed:?}");
        for (file, meshes, skeletons) in [("skinned_chain.blend", 1, 1), ("compressed.blend", 1, 0)] {
            let out = reg.import(&dir.join(file), bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("{file}: {e:?}"));
            assert_eq!(out.plugin_id, fmt_blend::PLUGIN_ID, "{file}");
            assert_eq!((out.scene.meshes.len(), out.scene.skeletons.len()), (meshes, skeletons), "{file}");
            assert!(!out.report.has_errors(), "{file}: {}", out.report.to_text());
        }
    }

    /// Geometry formats by path through the full registry (content sniffing
    /// and extensions decide among all built-ins), then back out through the
    /// exporter the extension selects, with the loss reported.
    #[test]
    fn geometry_formats_import_and_export_by_path() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures");
        let (reg, failed) = registry(Trust::default(), &[] as &[PathBuf]);
        assert!(failed.is_empty(), "{failed:?}");
        for (file, id, verts) in [("quad_ngon.obj", fmt_obj::PLUGIN_ID, 9), ("cube_ascii.stl", fmt_stl::PLUGIN_ID, 8), ("vertex_colors.ply", fmt_ply::PLUGIN_ID, 5)] {
            let out = reg.import(&fixtures.join(file), bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("{file}: {e:?}"));
            assert_eq!(out.plugin_id, id, "{file}");
            assert_eq!(out.scene.meshes.len(), 1, "{file}");
            assert_eq!(out.scene.meshes[0].positions.len(), verts, "{file}");
            assert!(out.scene.skeletons.is_empty(), "{file}");
            assert!(!out.report.has_errors(), "{file}: {}", out.report.to_text());
            let ext = Path::new(file).extension().unwrap().to_string_lossy().into_owned();
            let target = std::env::temp_dir().join(format!("bw_builtins_exp_{}.{ext}", std::process::id()));
            let e = reg.export(&out.scene, &target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("{file}: {e:?}"));
            assert_eq!(e.plugin_id, id, "{file}");
            assert!(target.is_file(), "{file}");
            let back = reg.import(&target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("{file} again: {e:?}"));
            assert_eq!(back.scene.meshes[0].indices.len(), out.scene.meshes[0].indices.len(), "{file}");
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::remove_file(target.with_extension("mtl"));
        }
        // 3MF: a ZIP package, picked by sniffing among all built-ins, and
        // written back by the extension.
        let out = reg.import(&fixtures.join("parts_plate.3mf"), bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("parts_plate.3mf: {e:?}"));
        assert_eq!(out.plugin_id, fmt_3mf::PLUGIN_ID);
        assert_eq!((out.scene.meshes.len(), out.scene.nodes.len()), (3, 5));
        assert!(!out.report.has_errors(), "{}", out.report.to_text());
        let target = std::env::temp_dir().join(format!("bw_builtins_exp_{}.3mf", std::process::id()));
        let e = reg.export(&out.scene, &target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("3mf export: {e:?}"));
        assert_eq!(e.plugin_id, fmt_3mf::PLUGIN_ID);
        let _ = std::fs::remove_file(&target);
        // COLLADA with a skin, written back with it, and BVH (skeleton only).
        let out = reg.import(&fixtures.join("skinned_2bone.dae"), bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("skinned_2bone.dae: {e:?}"));
        assert_eq!(out.plugin_id, fmt_dae::PLUGIN_ID);
        assert!(out.scene.meshes[0].skin.is_some() && out.scene.skeletons[0].bones.len() == 2, "{}", out.report.to_text());
        let target = std::env::temp_dir().join(format!("bw_builtins_exp_{}.dae", std::process::id()));
        let e = reg.export(&out.scene, &target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("dae export: {e:?}"));
        assert_eq!(e.plugin_id, fmt_dae::PLUGIN_ID);
        let back = reg.import(&target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("dae again: {e:?}"));
        assert!(back.scene.meshes[0].skin.is_some(), "{}", back.report.to_text());
        let _ = std::fs::remove_file(&target);
        let out = reg.import(&fixtures.join("walk_cycle.bvh"), bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("walk_cycle.bvh: {e:?}"));
        assert_eq!(out.plugin_id, fmt_bvh::PLUGIN_ID);
        assert_eq!(out.scene.skeletons[0].bones.len(), 17);
        // Alembic, picked by its Ogawa magic, and written back as a cache.
        let abc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance/tests/samples/abc/static_cube.abc");
        let out = reg.import(&abc, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("static_cube.abc: {e:?}"));
        assert_eq!(out.plugin_id, fmt_abc::PLUGIN_ID);
        assert_eq!(out.scene.meshes[0].positions.len(), 8);
        let target = std::env::temp_dir().join(format!("bw_builtins_exp_{}.abc", std::process::id()));
        let e = reg.export(&out.scene, &target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("abc export: {e:?}"));
        assert_eq!(e.plugin_id, fmt_abc::PLUGIN_ID);
        let back = reg.import(&target, bw_plugin_host::OpOptions::default()).unwrap_or_else(|e| panic!("abc again: {e:?}"));
        assert_eq!(back.scene.meshes[0].indices, out.scene.meshes[0].indices);
        let _ = std::fs::remove_file(&target);
    }
}