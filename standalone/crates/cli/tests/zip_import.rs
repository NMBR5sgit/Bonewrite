//! `.zip` model archives on the command line (ADR-0070): `--import x.zip`,
//! `--zip-entry`, and batch inspection of a folder that holds archives.

use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_zip_{tag}_{}", std::process::id()));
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

fn bw(t: &Tmp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).env("BONEWRITE_DATA_DIR", t.0.join("data")).output().expect("run bonewrite")
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn write_zip(path: &str, entries: &[(&str, &[u8])]) {
    let mut zw = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (n, d) in entries {
        zw.start_file(*n, o).unwrap();
        zw.write_all(d).unwrap();
    }
    zw.finish().unwrap();
}

fn codes(report: &Value) -> Vec<String> {
    report["entries"].as_array().unwrap().iter().map(|e| e["code"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_zip_imports_and_exports_and_zip_entry_picks_the_model() {
    let t = Tmp::new("single");
    let glb = std::fs::read(fixture("chain_3bone.glb")).unwrap();
    let obj = std::fs::read(fixture("quad_ngon.obj")).unwrap();
    let z = t.p("pack.zip");
    write_zip(&z, &[("source/model.glb", &glb), ("extra/quad.obj", &obj), ("license.txt", b"CC0")]);
    let out = t.p("out.glb");
    let o = bw(&t, &["--import", &z, "--export", &out, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let r = json(&o);
    let c = codes(&r["import"]["report"]);
    assert_eq!(c[0], "ZIP_ENTRY_IMPORTED");
    assert!(c.contains(&"ZIP_OTHER_MODELS".to_string()), "{c:?}");
    assert!(r["import"]["report"]["entries"][0]["message"].as_str().unwrap().contains("source/model.glb"));
    assert!(std::path::Path::new(&out).is_file());
    // --zip-entry picks the other model.
    let o = bw(&t, &["--import", &z, "--zip-entry", "extra/quad.obj", "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let r = json(&o);
    assert_eq!(r["import"]["plugin"], "bonewrite.obj", "{}", r["import"]);
    assert!(r["import"]["report"]["entries"][0]["message"].as_str().unwrap().contains("chosen by the caller"));
    // An entry that is not there: import failure, the models are named.
    let o = bw(&t, &["--import", &z, "--zip-entry", "nope.fbx"]);
    assert_eq!(o.status.code(), Some(3));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no model file 'nope.fbx'") && err.contains("source/model.glb"), "{err}");
    // A hostile archive is refused before anything is extracted.
    let bad = t.p("bad.zip");
    write_zip(&bad, &[("model.glb", &glb), ("../evil.txt", b"x")]);
    let o = bw(&t, &["--import", &bad, "--report", "json"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(codes(&json(&o)["import"]["report"]), ["ZIP_UNSAFE_PATH"]);
}

#[test]
fn a_folder_without_targets_is_inspected_and_includes_archives() {
    let t = Tmp::new("inspect");
    let dir = t.0.join("in");
    std::fs::create_dir_all(&dir).unwrap();
    let glb = std::fs::read(fixture("chain_3bone.glb")).unwrap();
    std::fs::write(dir.join("a.glb"), &glb).unwrap();
    write_zip(dir.join("b.zip").to_str().unwrap(), &[("scene.glb", &glb)]);
    std::fs::write(dir.join("notes.txt"), "not a model").unwrap();
    let d = dir.to_string_lossy().into_owned();
    let o = bw(&t, &["--import", &d, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let r = json(&o);
    let b = &r["batch"];
    assert_eq!(b["summary"]["inputs"], 2);
    assert_eq!(b["summary"]["targets"], 0);
    let inputs = b["inputs"].as_array().unwrap();
    assert!(inputs.iter().all(|i| i["ok"] == true && i["outputs"].as_array().unwrap().is_empty()), "{b}");
    assert_eq!(codes(&inputs[1]["import_report"])[0], "ZIP_ENTRY_IMPORTED");
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(files.len(), 3, "nothing was written next to the inputs: {files:?}");
    // Text mode, and a failing input decides the exit code.
    std::fs::write(dir.join("broken.glb"), b"glTF but not really").unwrap();
    let o = bw(&t, &["--import", &d]);
    assert_eq!(o.status.code(), Some(3));
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("inspection: 3 input(s) read (1 failed); no target, nothing written"), "{text}");
}
