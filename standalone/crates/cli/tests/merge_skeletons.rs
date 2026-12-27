//! `--merge-skeletons` end to end through the real binary (ADR-0072): a glTF
//! imported with one skeleton per skin (`merge_skeletons=false`) is merged by
//! name after import, the run report records the counts, and a file with
//! nothing to merge says so.

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

fn bw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_merge_{tag}_{}", std::process::id()));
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

fn b64(d: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            s.push(if k <= c.len() { A[((n >> (18 - 6 * k)) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// Two meshes, two skins over the same hips/spine joint nodes, no animation.
fn two_skin_gltf(skins: usize) -> String {
    let mut bytes: Vec<u8> = Vec::new();
    let mut views = Vec::new();
    let mut accessors = Vec::new();
    let mut add = |data: Vec<u8>, component: u32, count: usize, ty: &str, extra: Value| {
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        views.push(json!({ "buffer": 0, "byteOffset": bytes.len(), "byteLength": data.len() }));
        bytes.extend_from_slice(&data);
        let mut a = json!({ "bufferView": views.len() - 1, "componentType": component, "count": count, "type": ty });
        a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        accessors.push(a);
        accessors.len() - 1
    };
    let f32s = |d: &[f32]| d.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let pos = add(f32s(&[0.0, 1.1, 0.0, 0.3, 1.4, 0.0, 0.0, 1.4, 0.2]), 5126, 3, "VEC3", json!({ "min": [0.0, 1.1, 0.0], "max": [0.3, 1.4, 0.2] }));
    let joints = add([0u16, 1, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect(), 5123, 3, "VEC4", json!({}));
    let weights = add(f32s(&[0.5, 0.5, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]), 5126, 3, "VEC4", json!({}));
    let ibm: Vec<f32> = [
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.5, 0.0, 1.0],
    ]
    .concat();
    let ibms = add(f32s(&ibm), 5126, 2, "MAT4", json!({}));
    let attrs = json!({ "POSITION": pos, "JOINTS_0": joints, "WEIGHTS_0": weights });
    let mesh_nodes: Vec<usize> = (0..skins).map(|k| 2 + k).collect();
    let mut nodes =
        vec![json!({ "name": "hips", "children": [1], "translation": [0.0, 1.0, 0.0] }), json!({ "name": "spine", "translation": [0.0, 0.5, 0.0] })];
    nodes.extend((0..skins).map(|k| json!({ "name": format!("body{k}"), "mesh": k, "skin": k })));
    let mut scene_nodes = vec![0];
    scene_nodes.extend(&mesh_nodes);
    json!({
        "asset": { "version": "2.0" },
        "scenes": [{ "nodes": scene_nodes }],
        "nodes": nodes,
        "skins": (0..skins).map(|k| json!({ "name": format!("skin{k}"), "joints": [0, 1], "inverseBindMatrices": ibms })).collect::<Vec<_>>(),
        "meshes": (0..skins).map(|_| json!({ "primitives": [{ "attributes": attrs }] })).collect::<Vec<_>>(),
        "buffers": [{ "byteLength": bytes.len(), "uri": format!("data:application/octet-stream;base64,{}", b64(&bytes)) }],
        "bufferViews": views,
        "accessors": accessors,
    })
    .to_string()
}

fn write(t: &Tmp, name: &str, body: String) -> String {
    let p = t.p(name);
    std::fs::write(&p, body).unwrap();
    p
}

#[test]
fn merge_skeletons_merges_by_name_reports_and_exports() {
    let t = Tmp::new("run");
    let src = write(&t, "two.gltf", two_skin_gltf(2));
    let out = t.p("merged.glb");
    let split = r#"{"merge_skeletons":false}"#;

    let o = bw(&["--import", &src, "--import-options", split, "--merge-skeletons", "--export", &out]);
    assert!(o.status.success(), "{}{}", text(&o.stdout), text(&o.stderr));
    let so = text(&o.stdout);
    assert!(so.contains("merge skeletons: 2 -> 1 skeleton(s), 2 bone(s) unified, 0 merge(s) skipped"), "{so}");

    let o = bw(&["--import", &src, "--import-options", split, "--merge-skeletons", "--report", "json"]);
    assert!(o.status.success(), "{}{}", text(&o.stdout), text(&o.stderr));
    let r: Value = serde_json::from_str(&text(&o.stdout)).unwrap_or_else(|e| panic!("{e}: {}", text(&o.stdout)));
    let m = &r["merge_skeletons"];
    assert_eq!(
        (&m["ok"], &m["applied"], &m["skeletons_before"], &m["skeletons_after"], &m["bones_unified"]),
        (&json!(true), &json!(true), &json!(2), &json!(1), &json!(2)),
        "{m}"
    );
    assert!(m["skipped"].as_array().unwrap().is_empty());

    // The export carries one skeleton, and merging it again finds nothing to do.
    let again = bw(&["--import", &out, "--merge-skeletons", "--report", "json"]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    let r: Value = serde_json::from_str(&text(&again.stdout)).unwrap();
    assert_eq!((&r["merge_skeletons"]["applied"], &r["merge_skeletons"]["skeletons_before"]), (&json!(false), &json!(1)), "{r}");
}
