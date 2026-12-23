//! The example guests (`plugins/examples/wasm-ply`, `wasm-mirror-names`)
//! built for `wasm32-unknown-unknown`, packaged as `plugin.toml` +
//! `module.wasm` and run through the registry like any third-party plugin.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use bw_core::{Category, Cmd};
use bw_ir::{IrBone, IrScene, IrSkeleton};
use bw_math::Trs;
use bw_plugin_host::{HostError, OpOptions, Registry, Trust};
use bw_plugin_wasm::{MODULE_FILE, ScriptError, ScriptRun, WasmLoader, WasmScript};

const PLY_ID: &str = "com.bonewrite.example.wasm-ply";
const MIRROR_ID: &str = "com.bonewrite.example.wasm-mirror-names";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Build both guests once per test binary into `<target>/wasm-guests`.
fn guests() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().unwrap();
        let target = exe.parent().unwrap().parent().unwrap().parent().unwrap().join("wasm-guests");
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--quiet", "--release", "--target", "wasm32-unknown-unknown", "-p", "bw_example_wasm_ply", "-p", "bw_example_wasm_mirror_names"])
            .arg("--target-dir")
            .arg(&target)
            .current_dir(workspace())
            .status()
            .expect("run cargo build");
        assert!(status.success(), "building the WASM example guests failed (is the wasm32-unknown-unknown target installed?)");
        target.join("wasm32-unknown-unknown").join("release")
    })
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(tag: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_wasm_samples_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(std::fs::canonicalize(&p).unwrap())
}

/// `<root>/plugins/<id>/{plugin.toml, module.wasm}`.
fn package(root: &Path, id: &str, example: &str, artifact: &str) -> PathBuf {
    let pkg = root.join("plugins").join(id);
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::copy(workspace().join("plugins/examples").join(example).join("plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(guests().join(artifact), pkg.join(MODULE_FILE)).unwrap();
    pkg
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cube.ply")
}

fn codes(r: &bw_core::FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

#[test]
fn ply_import_export_reimport_roundtrip() {
    let t = tmp("ply");
    package(&t.0, PLY_ID, "wasm-ply", "bw_example_wasm_ply.wasm");
    let mut reg = Registry::new(Trust::default());
    reg.add_loader(Box::new(WasmLoader::new()));
    let loaded = reg.load_dir(&t.0.join("plugins"));
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].1.as_ref().unwrap(), PLY_ID);
    let p = reg.get(PLY_ID).unwrap();
    assert_eq!(p.backend(), "wasm");
    assert!(p.has_importer() && p.has_exporter());
    assert!(!p.granted.read_files && !p.granted.write_files, "no capabilities needed or granted");

    // Content sniffing selects the module; progress reaches the caller.
    let progress = Arc::new(Mutex::new(Vec::new()));
    let p2 = progress.clone();
    let a = reg
        .import(&fixture(), OpOptions { progress: Some(Box::new(move |f, m| p2.lock().unwrap().push((f, m.to_string())))), ..Default::default() })
        .unwrap();
    assert_eq!(a.plugin_id, PLY_ID);
    let m = &a.scene.meshes[0];
    assert_eq!(m.name, "cube", "file_name host import");
    assert_eq!(m.positions.len(), 8);
    assert_eq!(m.indices.len(), 36, "6 quads fan-triangulated");
    assert_eq!(a.scene.nodes[0].mesh, Some(0));
    for c in ["PLY_VERTEX_PROPERTIES_DROPPED", "PLY_FACES_TRIANGULATED", "PLY_AXIS_ASSUMED"] {
        assert!(codes(&a.report).contains(&c), "{:?}", codes(&a.report));
    }
    assert!(!a.report.has_errors(), "{}", a.report.to_text());
    assert_eq!(a.scene.source_metadata.adapter_id.as_deref(), Some(PLY_ID));
    assert_eq!(a.scene.source_metadata.import_options.get("scale"), Some(&serde_json::json!(1.0)), "schema defaults filled by the host");
    assert_eq!(progress.lock().unwrap().last().map(|(f, _)| *f), Some(1.0));

    // Options go through the module's schema.
    let scaled = reg.import(&fixture(), OpOptions { options_json: Some(r#"{"scale":2}"#.into()), ..Default::default() }).unwrap();
    assert_eq!(scaled.scene.meshes[0].positions[0], [-1.0, -1.0, -1.0]);
    assert!(matches!(reg.import(&fixture(), OpOptions { options_json: Some(r#"{"bogus":1}"#.into()), ..Default::default() }), Err(HostError::Options(_))));

    // Determinism: same input, same scene and report.
    let again = reg.import(&fixture(), OpOptions::default()).unwrap();
    assert_eq!(again.scene, a.scene);
    assert_eq!(again.report, a.report);

    // Export (the host writes the file), then re-import.
    let mut scene = a.scene.clone();
    scene.meshes[0].normals = vec![[0.0, 1.0, 0.0]; 8];
    scene.meshes[0].positions[3] = [0.1, -1e-7, 123.456];
    let out = t.0.join("out.ply");
    let x = reg.export(&scene, &out, OpOptions::default()).unwrap();
    assert!(codes(&x.report).contains(&"PLY_WRITTEN"));
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.starts_with("ply\nformat ascii 1.0\n"), "{text}");
    let b = reg.import(&out, OpOptions::default()).unwrap();
    assert_eq!(b.scene.meshes[0].positions, scene.meshes[0].positions, "f32 round trip is exact");
    assert_eq!(b.scene.meshes[0].normals, scene.meshes[0].normals);
    assert_eq!(b.scene.meshes[0].indices, scene.meshes[0].indices);
    assert!(!codes(&b.report).contains(&"PLY_FACES_TRIANGULATED"), "already triangles");

    // Losses are reported by the module's validate; an empty scene is
    // blocked by the host pre-flight ("requires mesh").
    let mut lossy = scene.clone();
    lossy.skeletons.push(IrSkeleton { id: 0, name: "s".into(), bones: vec![IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0)], root_count: 1 });
    let x = reg.export(&lossy, &out, OpOptions::default()).unwrap();
    assert!(x.report.entries.iter().any(|e| e.code == "PLY_SKELETONS_DROPPED" && e.category == Category::Dropped));
    assert!(matches!(reg.export(&IrScene::default(), &t.0.join("empty.ply"), OpOptions::default()), Err(HostError::ExportBlocked { .. })));
    assert!(!t.0.join("empty.ply").exists());

    // Malformed input: the module's error with its report.
    let broken = t.0.join("broken.ply");
    std::fs::write(&broken, "ply\nformat ascii 1.0\nelement vertex 2\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n").unwrap();
    match reg.import(&broken, OpOptions::default()) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, bw_plugin_abi::RIG_ERR_FORMAT);
            assert!(codes(&report).contains(&"PLY_MALFORMED"), "{report:?}");
        }
        other => panic!("{other:?}"),
    }
    let binary = t.0.join("bin.ply");
    std::fs::write(&binary, "ply\nformat binary_little_endian 1.0\nend_header\n").unwrap();
    match reg.import(&binary, OpOptions::default()) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, bw_plugin_abi::RIG_ERR_UNSUPPORTED);
            assert!(codes(&report).contains(&"PLY_BINARY_UNSUPPORTED"));
        }
        other => panic!("{other:?}"),
    }
}

fn rig_scene() -> IrScene {
    let mut s = IrScene::default();
    let bones = vec![
        IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0),
        IrBone::new(1, 0, "hand.L", Trs::IDENTITY, 0.5),
        IrBone::new(2, 0, "hand.R", Trs::IDENTITY, 0.5),
        IrBone::new(3, 0, "LeftFoot", Trs::IDENTITY, 0.5),
    ];
    s.skeletons.push(IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 1 });
    s
}

#[test]
fn mirror_script_returns_commands_that_apply() {
    let t = tmp("mirror");
    let pkg = package(&t.0, MIRROR_ID, "wasm-mirror-names", "bw_example_wasm_mirror_names.wasm");

    // The registry lists it as a code-less-role WASM plugin.
    let mut reg = Registry::new(Trust::default());
    reg.add_loader(Box::new(WasmLoader::new()));
    let p = reg.load_package(&pkg).unwrap();
    assert!(p.has_kind("script") && !p.has_importer() && p.backend() == "wasm");

    let script = WasmScript::load(&pkg).unwrap();
    assert_eq!(script.plugin_id(), MIRROR_ID);
    let scene = rig_scene();
    let out = script.run(&scene, "", ScriptRun::default()).unwrap();
    assert_eq!(out.cmds.len(), 3);
    assert!(out.report.entries.iter().any(|e| e.code == "MIRROR_RENAMED" && e.message.starts_with("3 ")));
    assert_eq!(out.report.operation, "script");

    // Nothing was applied by the host; the caller applies one batch.
    let mut edited = scene.clone();
    let inverse = out.into_batch("Mirror bone names").apply(&mut edited).unwrap();
    let names: Vec<&str> = edited.skeletons[0].bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["root", "hand.R", "hand.L", "RightFoot"]);
    inverse.apply(&mut edited).unwrap();
    assert_eq!(edited, scene, "one undo step restores the scene");

    // Arguments reach the script; its errors keep their report.
    match script.run(&scene, r#"{"skeleton": 9}"#, ScriptRun::default()) {
        Err(ScriptError::Failed { code, report, .. }) => {
            assert_eq!(code, bw_plugin_abi::RIG_ERR_NOT_FOUND);
            assert!(report.entries.iter().any(|e| e.code == "MIRROR_SKELETON_MISSING"));
        }
        other => panic!("{other:?}"),
    }
    let only = script.run(&scene, r#"{"skeleton": 0}"#, ScriptRun::default()).unwrap();
    assert!(matches!(&only.cmds[0], Cmd::RenameBone { bone_id: 1, name, .. } if name == "hand.R"));
}
