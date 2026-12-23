//! M6 exit (spec acceptance "A third-party developer can build and install
//! an importer and exporter without changing core source code"): plugins
//! built outside the Bonewrite workspace are checked with
//! `bonewrite plugin test`, packed, installed into a store and used by the
//! same, unchanged `bonewrite` binary to convert files.
//!
//! - the BVH example (`plugins/examples/bvh`, its own Cargo workspace,
//!   depending only on `bw_plugin_abi`): a native importer + exporter;
//! - the PLY example (`plugins/examples/wasm-ply`), built for
//!   `wasm32-unknown-unknown`: a sandboxed importer + exporter;
//! - the creature pack (`plugins/examples/creature-pack`): data only.

use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::{OpOptions, Trust};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn workspace() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map_or(p, PathBuf::from)
}

/// `target/` of this test binary (`target/<profile>/deps/<exe>`).
fn target_dir() -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf()
}

fn cargo_build(args: &[&str], target: &Path) {
    let out = Command::new(env!("CARGO")).args(["build", "--quiet", "--release"]).args(args).arg("--target-dir").arg(target).current_dir(workspace()).output().expect("run cargo");
    assert!(out.status.success(), "cargo build {args:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
}

fn bonewrite(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn show(o: &Output) -> String {
    format!("stdout:\n{}\nstderr:\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// `plugin test`, `plugin pack`, `plugin install --approve-all`.
fn test_pack_install(pkg: &Path, bundle: &Path, root: &Path) {
    let o = bonewrite(&["plugin", "test", s(pkg)]);
    assert_eq!(code(&o), 0, "conformance: {}", show(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("PASS"), "{}", show(&o));
    let o = bonewrite(&["plugin", "pack", s(pkg), s(bundle)]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let o = bonewrite(&["plugin", "install", s(bundle), "--approve-all", "--plugins-root", s(root)]);
    assert_eq!(code(&o), 0, "{}", show(&o));
}

/// Import `file` with the built-in registry (no store): the converted
/// output is a normal file core reads by itself.
fn reopen(file: &Path) -> bw_ir::IrScene {
    let (reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    reg.import(file, OpOptions::default()).unwrap_or_else(|e| panic!("reopen {}: {e}", file.display())).scene
}

#[test]
fn separately_built_plugins_install_and_convert_with_the_unchanged_cli() {
    let ws = workspace();
    let t = Tmp(std::env::temp_dir().join(format!("bw_m6_exit_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&t.0);
    std::fs::create_dir_all(&t.0).unwrap();
    let root = t.0.join("store");
    let ext = target_dir().join("m6-exit-ext");

    // 1. Native BVH plugin: its own workspace, its own target directory.
    let bvh_src = ws.join("plugins/examples/bvh");
    cargo_build(&["--manifest-path", s(&bvh_src.join("Cargo.toml"))], &ext);
    let lib = format!("{}bw_example_bvh{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let bvh = t.0.join("pkg/com.example.bvh");
    std::fs::create_dir_all(bvh.join("bin").join(platform_dir())).unwrap();
    std::fs::create_dir_all(bvh.join("samples")).unwrap();
    std::fs::copy(bvh_src.join("plugin.toml"), bvh.join("plugin.toml")).unwrap();
    std::fs::copy(ext.join("release").join(&lib), bvh.join("bin").join(platform_dir()).join(&lib)).unwrap();
    for f in std::fs::read_dir(bvh_src.join("samples")).unwrap() {
        let f = f.unwrap().path();
        std::fs::copy(&f, bvh.join("samples").join(f.file_name().unwrap())).unwrap();
    }
    test_pack_install(&bvh, &t.0.join("bvh.rigplugin"), &root);

    // BVH (third-party importer) -> glTF (built-in exporter), and
    // BVH -> BVH (third-party exporter).
    let sample = bvh.join("samples/mini_biped.bvh");
    let gltf = t.0.join("biped.gltf");
    let back = t.0.join("biped.bvh");
    // Built-in BVH and PLY plugins exist too (ADR-0045, ADR-0047), so the
    // installed packages are chosen explicitly.
    let o = bonewrite(&["--plugins-root", s(&root), "--importer", "com.example.bvh", "--import", s(&sample), "--export", s(&gltf), "--export", s(&back), "--exporter", "com.example.bvh", "--force", "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], "com.example.bvh", "{v}");
    let scene = reopen(&gltf);
    let bones: Vec<&str> = scene.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| b.name.as_str())).collect();
    assert!(bones.len() >= 5 && bones.contains(&"Hips"), "the BVH hierarchy reached the glTF: {bones:?}");
    assert!(std::fs::read_to_string(&back).unwrap().starts_with("HIERARCHY"));

    // 2. Sandboxed WASM PLY plugin.
    let guests = target_dir().join("wasm-guests");
    cargo_build(&["--target", "wasm32-unknown-unknown", "-p", "bw_example_wasm_ply"], &guests);
    let ply = t.0.join("pkg/com.bonewrite.example.wasm-ply");
    std::fs::create_dir_all(ply.join("samples")).unwrap();
    std::fs::copy(ws.join("plugins/examples/wasm-ply/plugin.toml"), ply.join("plugin.toml")).unwrap();
    std::fs::copy(guests.join("wasm32-unknown-unknown/release/bw_example_wasm_ply.wasm"), ply.join("module.wasm")).unwrap();
    std::fs::copy(ws.join("crates/plugin-wasm/tests/fixtures/cube.ply"), ply.join("samples/cube.ply")).unwrap();
    // No golden is shipped for the cube: bless one, then check against it.
    let o = bonewrite(&["plugin", "test", s(&ply), "--bless"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert!(ply.join("samples/cube.ply.expected.json").is_file());
    test_pack_install(&ply, &t.0.join("ply.rigplugin"), &root);
    let cube = t.0.join("cube.gltf");
    let o = bonewrite(&["--plugins-root", s(&root), "--importer", "com.bonewrite.example.wasm-ply", "--import", s(&ply.join("samples/cube.ply")), "--export", s(&cube), "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], "com.bonewrite.example.wasm-ply", "{v}");
    let scene = reopen(&cube);
    let m = &scene.meshes;
    assert_eq!((m.len(), m[0].positions.len(), m[0].indices.len()), (1, 8, 36), "the 8-vertex, 12-triangle cube survived PLY -> glTF");

    // 3. Data-only template pack.
    test_pack_install(&ws.join("plugins/examples/creature-pack"), &t.0.join("creatures.rigplugin"), &root);

    // The store lists all three, loaded, with their backends.
    let o = bonewrite(&["plugin", "list", "--plugins-root", s(&root), "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let mut got: Vec<(String, String)> =
        v["result"]["plugins"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap().to_string(), p["backend"].as_str().unwrap_or("NOT LOADED").to_string())).collect();
    got.sort();
    let native = if Path::new(env!("CARGO_BIN_EXE_bonewrite")).with_file_name(format!("bonewrite-worker{}", std::env::consts::EXE_SUFFIX)).is_file() { "worker" } else { "native" };
    let pack_id = got.iter().find(|(id, _)| id != "com.example.bvh" && id != "com.bonewrite.example.wasm-ply").map(|p| p.0.clone()).expect("pack listed");
    let mut want = vec![("com.bonewrite.example.wasm-ply".to_string(), "wasm".to_string()), ("com.example.bvh".to_string(), native.to_string()), (pack_id, "data".to_string())];
    want.sort();
    assert_eq!(got, want);

    // A broken package fails the suite with exit 9, not a crash.
    let broken = t.0.join("pkg/broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("plugin.toml"), "id = \"x\"").unwrap();
    let o = bonewrite(&["plugin", "test", s(&broken), "--report", "json"]);
    assert_eq!(code(&o), 9, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false);
}
