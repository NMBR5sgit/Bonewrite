//! End-to-end tests of the real `bonewrite` binary.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn bw(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

macro_rules! args {
    ($($a:expr),* $(,)?) => { &[$(std::ffi::OsStr::new(&$a)),*] };
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn help_and_version() {
    let o = bw(args!["--help"]);
    assert_eq!(code(&o), 0);
    assert!(text(&o.stdout).contains("USAGE"));
    let o = bw(args!["--version"]);
    assert_eq!(code(&o), 0);
    assert_eq!(text(&o.stdout).trim(), format!("bonewrite {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn list_plugins_as_json() {
    let o = bw(args!["--list-plugins", "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let ids: Vec<&str> = v["plugins"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"bonewrite.gltf") && ids.contains(&"bonewrite.fbx"), "{ids:?}");
}

#[test]
fn gltf_to_fbx_and_back() {
    let t = Tmp::new("fbx");
    let src = fixtures().join("skinned_blend6.glb").to_string_lossy().into_owned();
    let fbx = t.p("out.fbx");
    let o = bw(args!["--headless", "--import", src, "--export", fbx, "--report-file", t.p("r.json")]);
    assert_eq!(code(&o), 0, "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let r: Value = serde_json::from_str(&std::fs::read_to_string(t.p("r.json")).unwrap()).unwrap();
    assert_eq!(r["exports"][0]["plugin"], "bonewrite.fbx");
    assert!(std::fs::read(&fbx).unwrap().starts_with(b"Kaydara FBX Binary  \x00"));

    // FBX in, FBX and glTF out.
    let (fbx2, glb) = (t.p("again.fbx"), t.p("back.glb"));
    let o = bw(args!["--import", fbx, "--export", fbx2, "--export", glb, "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], "bonewrite.fbx");
    assert_eq!(v["exports"][0]["plugin"], "bonewrite.fbx");
    assert_eq!(v["exports"][1]["plugin"], "bonewrite.gltf");
    assert!(std::fs::read(&fbx2).unwrap().starts_with(b"Kaydara FBX Binary  \x00"));
    assert!(std::fs::read(&glb).unwrap().starts_with(b"glTF"));
}

#[test]
fn obj_and_stl_to_glb() {
    let t = Tmp::new("geom");
    for (file, plugin, warn) in [("quad_ngon.obj", "bonewrite.obj", "OBJ_UNITS_ASSUMED"), ("cube_ascii.stl", "bonewrite.stl", "STL_UNITS_ASSUMED")] {
        let src = fixtures().join(file).to_string_lossy().into_owned();
        let glb = t.p(&format!("{file}.glb"));
        let rf = t.p(&format!("{file}.json"));
        let o = bw(args!["--headless", "--import", src, "--export", glb, "--report-file", rf]);
        assert_eq!(code(&o), 0, "{file}\nstdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
        let r: Value = serde_json::from_str(&std::fs::read_to_string(&rf).unwrap()).unwrap();
        assert_eq!(r["import"]["plugin"], plugin, "{file}");
        assert_eq!(r["exports"][0]["plugin"], "bonewrite.gltf", "{file}");
        let entries = r["import"]["report"]["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["code"] == warn), "{file}: {r}");
        assert!(std::fs::read(&glb).unwrap().starts_with(b"glTF"), "{file}");
    }
    // Geometry formats are export targets too (mesh only, loss reported).
    let src = fixtures().join("cube_ascii.stl").to_string_lossy().into_owned();
    for ext in ["obj", "stl", "ply"] {
        let out = t.p(&format!("x.{ext}"));
        let o = bw(args!["--import", src.clone(), "--export", out.clone()]);
        assert_eq!(code(&o), 0, "{ext}: {}", text(&o.stderr));
        assert!(std::path::Path::new(&out).is_file(), "{ext}");
    }
}

#[test]
fn import_export_and_project_round_trip() {
    let t = Tmp::new("rt");
    let src = fixtures().join("skinned_blend6.glb").to_string_lossy().into_owned();
    let (glb, gltf, proj) = (t.p("out.glb"), t.p("out.gltf"), t.p("scene.bonewrite"));
    let o = bw(args!["--headless", "--import", src, "--export", glb, "--export", gltf, "--export", proj, "--report-file", t.p("r.json")]);
    assert_eq!(code(&o), 0, "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let out = text(&o.stdout);
    assert!(out.contains("import report") && out.contains("export report"), "{out}");
    for f in [&glb, &gltf, &proj] {
        assert!(std::fs::metadata(f).unwrap().len() > 0, "{f}");
    }
    let r: Value = serde_json::from_str(&std::fs::read_to_string(t.p("r.json")).unwrap()).unwrap();
    assert_eq!(r["exit_code"], 0);
    assert_eq!(r["import"]["plugin"], "bonewrite.gltf");
    assert_eq!(r["exports"].as_array().unwrap().len(), 3);
    assert_eq!(r["exports"][2]["plugin"], "bonewrite.project");

    // Project → GLB equals the direct GLB export, byte for byte.
    let again = t.p("again.glb");
    let o = bw(args!["--import", proj, "--export", again]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(&glb).unwrap(), std::fs::read(&again).unwrap());
}

#[test]
fn malformed_input_fails_with_report() {
    let src = fixtures().join("malformed").join("truncated.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--report", "json"]);
    assert_eq!(code(&o), 3);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["ok"], false);
    let entries = v["import"]["report"]["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["category"] == "Error" || e["category"] == "error"), "{v}");
    assert!(text(&o.stderr).contains("failed"));
}

#[test]
fn missing_input_and_unknown_export_format() {
    let t = Tmp::new("bad");
    let o = bw(args!["--import", t.p("nope.glb")]);
    assert_eq!(code(&o), 3);

    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--export", t.p("x.unknownfmt"), "--export", t.p("ok.glb")]);
    assert_eq!(code(&o), 4, "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("x.unknownfmt"));
    assert!(Path::new(&t.p("ok.glb")).is_file(), "later exports still run");
}

#[test]
fn usage_error_exit_code() {
    let o = bw(args!["--import", "a.glb", "--auto-weight", "heat-diffusion"]);
    assert_eq!(code(&o), 2);
    assert!(text(&o.stderr).contains("unknown argument"));
}

#[test]
fn plugin_load_failures_are_reported_but_work_continues() {
    let t = Tmp::new("pdir");
    let broken = t.0.join("plugins").join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("plugin.toml"), "not = [valid").unwrap();
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--export", t.p("o.glb"), "--plugin-dir", t.p("plugins"), "--plugin-dir", t.p("missing")]);
    assert_eq!(code(&o), 5, "{}", text(&o.stderr));
    let err = text(&o.stderr);
    assert!(err.contains("broken") && err.contains("missing"), "{err}");
    assert!(Path::new(&t.p("o.glb")).is_file());
}

#[test]
fn bad_options_are_rejected_by_the_schema() {
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--import-options", r#"{"scene":-1}"#]);
    assert_eq!(code(&o), 3);
    assert!(text(&o.stderr).contains("scene"), "{}", text(&o.stderr));
}

/// A minimal VRM 1.0 file: the 15 required humanoid bones as one skin,
/// facing +Z in a T-pose, with a skinned triangle after the joints.
fn synthetic_vrm(meta: bool) -> Vec<u8> {
    use serde_json::json;
    let bones: [(&str, Option<usize>, [f32; 3]); 15] = [
        ("hips", None, [0.0, 1.0, 0.0]),
        ("spine", Some(0), [0.0, 0.2, 0.0]),
        ("head", Some(1), [0.0, 0.4, 0.0]),
        ("leftUpperArm", Some(1), [0.2, 0.2, 0.0]),
        ("leftLowerArm", Some(3), [0.25, 0.0, 0.0]),
        ("leftHand", Some(4), [0.25, 0.0, 0.0]),
        ("rightUpperArm", Some(1), [-0.2, 0.2, 0.0]),
        ("rightLowerArm", Some(6), [-0.25, 0.0, 0.0]),
        ("rightHand", Some(7), [-0.25, 0.0, 0.0]),
        ("leftUpperLeg", Some(0), [0.1, -0.05, 0.0]),
        ("leftLowerLeg", Some(9), [0.0, -0.45, 0.0]),
        ("leftFoot", Some(10), [0.0, -0.45, 0.0]),
        ("rightUpperLeg", Some(0), [-0.1, -0.05, 0.0]),
        ("rightLowerLeg", Some(12), [0.0, -0.45, 0.0]),
        ("rightFoot", Some(13), [0.0, -0.45, 0.0]),
    ];
    let mut bin: Vec<u8> = Vec::new();
    let mut put = |b: Vec<u8>| -> (usize, usize) {
        let off = bin.len();
        bin.extend_from_slice(&b);
        bin.resize(bin.len().next_multiple_of(4), 0);
        (off, b.len())
    };
    let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let pos = put(f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
    let joints = put([0u16; 12].iter().flat_map(|x| x.to_le_bytes()).collect());
    let weights = put(f32s(&[1.0, 0.0, 0.0, 0.0].repeat(3)));
    let mut nodes: Vec<Value> = bones
        .iter()
        .enumerate()
        .map(|(i, (name, _, t))| {
            let children: Vec<usize> = (0..bones.len()).filter(|&c| bones[c].1 == Some(i)).collect();
            let mut n = json!({ "name": format!("J_{name}"), "translation": t });
            if !children.is_empty() {
                n["children"] = json!(children);
            }
            n
        })
        .collect();
    nodes.push(json!({ "name": "body", "mesh": 0, "skin": 0 }));
    let human: serde_json::Map<String, Value> = bones.iter().enumerate().map(|(i, b)| (b.0.to_string(), json!({ "node": i }))).collect();
    let mut vrm = json!({ "specVersion": "1.0", "humanoid": { "humanBones": human } });
    if meta {
        vrm["meta"] = json!({ "name": "Synthetic", "authors": ["Bonewrite tests"], "licenseUrl": "https://vrm.dev/licenses/1.0/" });
    }
    let view = |(o, l): (usize, usize)| json!({ "buffer": 0, "byteOffset": o, "byteLength": l });
    let root = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0, 15] }],
        "nodes": nodes,
        "skins": [{ "joints": (0..15).collect::<Vec<_>>() }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0, "JOINTS_0": 1, "WEIGHTS_0": 2 } }] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [view(pos), view(joints), view(weights)],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0] },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "VEC4" },
            { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4" },
        ],
        "extensions": { "VRMC_vrm": vrm },
        "extensionsUsed": ["VRMC_vrm"],
    });
    let mut j = serde_json::to_vec(&root).unwrap();
    j.resize(j.len().next_multiple_of(4), b' ');
    let total = 12 + 8 + j.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    for w in [0x4654_6C67u32, 2, total as u32, j.len() as u32, 0x4E4F_534A] {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&j);
    for w in [bin.len() as u32, 0x004E_4942] {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&bin);
    out
}

#[test]
fn vrm_to_vrm_with_meta_from_export_options() {
    let t = Tmp::new("vrm");
    let src = t.p("in.vrm");
    std::fs::write(&src, synthetic_vrm(false)).unwrap();
    let out = t.p("out.vrm");

    // No meta anywhere: the export fails and says which fields are missing.
    let o = bw(args!["--import", src, "--export", out, "--report", "json"]);
    assert_ne!(code(&o), 0, "{}", text(&o.stdout));
    assert!(text(&o.stdout).contains("VRM_META_REQUIRED"), "{}", text(&o.stdout));
    assert!(!Path::new(&out).exists());

    let meta = r#"{"meta":{"name":"CLI avatar","authors":["Bonewrite tests"],"licenseUrl":"https://vrm.dev/licenses/1.0/"}}"#;
    let o = bw(args!["--import", src, "--export", out, "--export-options", meta, "--report", "json"]);
    assert_eq!(code(&o), 0, "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], "bonewrite.gltf");
    assert_eq!(v["exports"][0]["plugin"], "bonewrite.gltf");
    let g = std::fs::read(&out).unwrap();
    assert!(g.starts_with(b"glTF"));
    let n = u32::from_le_bytes(g[12..16].try_into().unwrap()) as usize;
    let root: Value = serde_json::from_slice(&g[20..20 + n]).unwrap();
    let vrm = &root["extensions"]["VRMC_vrm"];
    assert_eq!(vrm["specVersion"], "1.0");
    assert_eq!(vrm["meta"]["name"], "CLI avatar");
    let hb = vrm["humanoid"]["humanBones"].as_object().unwrap();
    assert_eq!(hb.len(), 15);
    for (name, e) in hb {
        let i = e["node"].as_u64().unwrap() as usize;
        assert_eq!(root["nodes"][i]["name"], format!("J_{name}"), "{name}");
    }
    assert!(root["extensionsUsed"].as_array().unwrap().contains(&Value::from("VRMC_vrm")));

    // The written file imports again with its meta.
    let out2 = t.p("again.vrm");
    let o = bw(args!["--import", out, "--export", out2]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
}

#[test]
fn unwritable_report_file() {
    let t = Tmp::new("rf");
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--report-file", t.p("no/such/dir/r.json")]);
    assert_eq!(code(&o), 6);
}
