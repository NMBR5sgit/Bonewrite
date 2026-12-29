//! The face tracker suggester skeleton (roadmap feature 19) end to end:
//! it runs in `bonewrite-worker`, reads the face video named by its `file`
//! option, and answers a `bonewrite.suggestion/1` face-bone skeleton whose
//! `mesh` is the scene's mesh id. Deterministic: the same video gives the
//! same document.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use bw_ir::{IrMesh, IrScene};
use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::{OpOptions, Registry, Trust};
use bw_worker::{WorkerLoader, WorkerPolicy};

const FACE: &str = "bonewrite.example.face-tracker";
const WORKER: &str = env!("CARGO_BIN_EXE_bonewrite-worker");

fn face_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/face-tracker")
}

/// Build the face tracker cdylib into this test's target directory.
fn face_lib() -> &'static PathBuf {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        let name = format!("{}bw_example_face_tracker{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
        let exe = std::env::current_exe().unwrap();
        let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let mut cmd = std::process::Command::new(env!("CARGO"));
        cmd.args(["build", "--quiet", "-p", "bw_example_face_tracker", "--lib"])
            .arg("--target-dir")
            .arg(profile_dir.parent().unwrap())
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if profile_dir.file_name().is_some_and(|p| p == "release") {
            cmd.arg("--release");
        }
        assert!(cmd.status().expect("run cargo build").success(), "building the face tracker failed");
        let path = profile_dir.join(&name);
        assert!(path.is_file(), "{} missing after build", path.display());
        path
    })
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(name: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_face_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn face_pkg(root: &Path) -> PathBuf {
    let pkg = root.join("plugins").join(FACE);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(face_dir().join("plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(face_lib(), bin.join(face_lib().file_name().unwrap())).unwrap();
    pkg
}

/// A minimal MP4: ftyp + moov(mvhd v0 at 30 fps over `frames`/30 s, stsz).
fn mp4(frames: u32) -> Vec<u8> {
    let mut body = vec![0u8; 100];
    body[12..16].copy_from_slice(&30u32.to_be_bytes());
    body[16..20].copy_from_slice(&frames.to_be_bytes());
    let mut mvhd = (8 + body.len() as u32).to_be_bytes().to_vec();
    mvhd.extend_from_slice(b"mvhd");
    mvhd.extend_from_slice(&body);
    let mut stsz_body = vec![0u8; 20];
    stsz_body[8..12].copy_from_slice(&frames.to_be_bytes());
    let mut stsz = (8 + stsz_body.len() as u32).to_be_bytes().to_vec();
    stsz.extend_from_slice(b"stsz");
    stsz.extend_from_slice(&stsz_body);
    let mut moov_body = mvhd;
    moov_body.extend_from_slice(&stsz);
    let mut moov = (8 + moov_body.len() as u32).to_be_bytes().to_vec();
    moov.extend_from_slice(b"moov");
    moov.extend_from_slice(&moov_body);
    let mut ftyp_body = b"isom".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    let mut ftyp = (8 + ftyp_body.len() as u32).to_be_bytes().to_vec();
    ftyp.extend_from_slice(b"ftyp");
    ftyp.extend_from_slice(&ftyp_body);
    let mut v = ftyp;
    v.extend_from_slice(&moov);
    v
}

/// Handle 0 is mesh id 7: a small head-shaped box of vertices.
fn scene() -> IrScene {
    let mut s = IrScene::default();
    let positions: Vec<[f32; 3]> = (0..8)
        .map(|i| [((i % 2) as f32 - 0.5) * 0.2, (i / 4) as f32 * 0.25, ((i / 2) % 2) as f32 * 0.1])
        .collect();
    s.meshes.push(IrMesh { id: 7, name: "head".into(), positions, indices: vec![0, 1, 2], ..Default::default() });
    s
}

fn isolated(pkg: &Path) -> Registry {
    let mut t = Trust::default();
    t.approve(FACE, "read_files");
    let mut r = Registry::new(t);
    r.add_loader(Box::new(WorkerLoader::new(WORKER).with_policy(WorkerPolicy { op_timeout: Duration::from_secs(60), ..Default::default() })));
    let p = r.load_package(pkg).unwrap();
    assert_eq!(p.backend(), "worker");
    assert!(p.has_suggester());
    r
}

fn suggest(reg: &Registry, dir: &Path, frames: u32) -> serde_json::Value {
    let f = dir.join("face.mp4");
    std::fs::write(&f, mp4(frames)).unwrap();
    let opts = OpOptions { plugin_id: Some(FACE.into()), options_json: Some(serde_json::json!({ "file": f }).to_string()), ..Default::default() };
    serde_json::from_str(&reg.suggest(&scene(), 7, opts).unwrap().json).unwrap()
}

#[test]
fn the_face_tracker_proposes_a_face_skeleton_in_the_worker() {
    let t = tmp("face");
    let reg = isolated(&face_pkg(&t.0));
    let doc = suggest(&reg, &t.0, 60);
    assert_eq!(doc["schema"], "bonewrite.suggestion/1");
    assert_eq!(doc["mesh"], 7, "handle 0 mapped to the scene's mesh id");
    assert_eq!(doc["space"], "mesh");
    let joints = doc["joints"].as_array().unwrap();
    assert_eq!(joints.len(), 5);
    let names: Vec<&str> = joints.iter().map(|j| j["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["head", "jaw", "eye_left", "eye_right", "mouth"]);
    assert_eq!(joints[0]["parent"], serde_json::Value::Null);
    assert_eq!(joints[1]["parent"], 0);
    // Every vertex is weighted, and the jaw sits below the head.
    assert_eq!(doc["weights"].as_array().unwrap().len(), 8);
    assert!(joints[1]["position"][1].as_f64().unwrap() < joints[0]["position"][1].as_f64().unwrap());
    assert_eq!(doc["provenance"]["tool"], "bonewrite-face-tracker");

    // Deterministic: the same video gives the same document, twice.
    assert_eq!(suggest(&reg, &t.0, 60), doc);
    // The synthetic tracker option answers too.
    let f = t.0.join("face.mp4");
    let syn = OpOptions {
        plugin_id: Some(FACE.into()),
        options_json: Some(serde_json::json!({ "file": f.display().to_string(), "tracker": "synthetic" }).to_string()),
        ..Default::default()
    };
    assert!(reg.suggest(&scene(), 7, syn).unwrap().json.contains("bonewrite.suggestion/1"));
    // A file that is not an MP4 is a format error, not a crash.
    std::fs::write(&f, b"junk").unwrap();
    let e = reg.suggest(&scene(), 7, OpOptions { plugin_id: Some(FACE.into()), options_json: Some(serde_json::json!({ "file": f }).to_string()), ..Default::default() }).unwrap_err();
    let bw_plugin_host::HostError::Plugin { code, report, .. } = e else { panic!("expected a plugin failure, got {e:?}") };
    assert_eq!(code, bw_plugin_abi::RIG_ERR_FORMAT);
    let msg = &report.entries.iter().find(|e| e.code == "PLUGIN_LOG").expect("a PLUGIN_LOG entry").message;
    assert!(msg.contains("not an MP4"), "{msg}");
}
