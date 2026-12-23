//! fmt_gltf tests, run through the real plugin host (capability gate,
//! options validation, IR validation): fixture goldens, round trips,
//! malformed input, and hand-built edge-case documents.

use super::*;
use bw_ir::IrScene;
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

fn import(p: &Path) -> ImportOutcome {
    reg().import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn codes(r: &bw_core::FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

fn plugin_err(r: Result<ImportOutcome, HostError>) -> (i32, bw_core::FidelityReport) {
    match r {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_gltf_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn glb_fixtures() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(fixtures())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "glb"))
        .collect();
    v.sort();
    assert!(v.len() >= 14, "fixture set incomplete: {v:?}");
    v
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_recognises_glb_and_json() {
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 100);
    assert_eq!(sniff(b"\xEF\xBB\xBF  {\"asset\":{\"version\":\"2.0\"}}"), 80);
    assert_eq!(sniff(b"{\"other\":1}"), 0);
    assert_eq!(sniff(b"Kaydara FBX Binary"), 0);
    assert_eq!(sniff(b""), 0);
}

// ------------------------------------------------------------------ fixture goldens

fn bone_parents(s: &IrScene) -> Vec<(String, Option<String>)> {
    let mut v = Vec::new();
    for sk in &s.skeletons {
        for b in &sk.bones {
            v.push((b.name.clone(), usize::try_from(b.parent_index).ok().map(|p| sk.bones[p].name.clone())));
        }
    }
    v.sort();
    v
}

#[test]
fn fixtures_match_expected_goldens() {
    let mut checked = 0;
    for path in glb_fixtures() {
        if path.to_string_lossy().contains("malformed") {
            continue;
        }
        let out = import(&path);
        let ctx = format!("{}\n{}", path.display(), out.report.to_text());
        assert!(!out.report.has_errors(), "{ctx}");
        assert_eq!(out.plugin_id, PLUGIN_ID);
        let s = &out.scene;
        assert_eq!(s.source_metadata.format.as_deref(), Some("gltf"));
        let exp_path = path.with_extension("expected.json");
        let Ok(text) = std::fs::read_to_string(&exp_path) else { continue };
        let exp: Value = serde_json::from_str(&text).unwrap();

        if let Some(bones) = exp["bones"].as_array() {
            let mut want: Vec<(String, Option<String>)> = bones
                .iter()
                .map(|b| {
                    let parent = b["parent"].as_u64().map(|p| bones[p as usize]["name"].as_str().unwrap().to_string());
                    (b["name"].as_str().unwrap().to_string(), parent)
                })
                .collect();
            want.sort();
            assert_eq!(bone_parents(s), want, "{ctx}");
        }
        let bone_count: usize = s.skeletons.iter().map(|k| k.bones.len()).sum();
        if let Some(n) = exp["bone_count"].as_u64() {
            assert_eq!(bone_count as u64, n, "{ctx}");
        }
        if let Some(n) = exp["root_count"].as_u64() {
            assert_eq!(s.skeletons.iter().map(|k| k.root_count as u64).sum::<u64>(), n, "{ctx}");
        }
        if let Some(n) = exp["vertex_count"].as_u64() {
            assert_eq!(s.meshes.iter().map(|m| m.positions.len() as u64).sum::<u64>(), n, "{ctx}");
        }
        let infl: Vec<&Vec<bw_ir::Influence>> = s.meshes.iter().filter_map(|m| m.skin.as_ref()).flat_map(|k| &k.influences_per_vertex).collect();
        if let Some(n) = exp["max_influences_per_vertex"].as_u64() {
            assert_eq!(infl.iter().map(|v| v.len() as u64).max().unwrap_or(0), n, "{ctx}");
        }
        if let (Some(lo), Some(hi)) = (exp["weight_sum_min"].as_f64(), exp["weight_sum_max"].as_f64()) {
            for v in infl.iter().filter(|v| !v.is_empty()) {
                let sum: f64 = v.iter().map(|i| i.weight as f64).sum();
                assert!(sum > lo - 1e-3 && sum < hi + 1e-3, "weight sum {sum} outside [{lo}, {hi}]: {ctx}");
            }
        }
        if exp["skinned"] == true {
            assert!(s.meshes.iter().any(|m| m.skin.is_some()), "{ctx}");
            assert!(s.nodes.iter().any(|n| n.skeleton.is_some() && n.mesh.is_some()), "{ctx}");
        }
        if let Some(targets) = exp["morph_targets"].as_array() {
            let names: Vec<&str> = s.meshes.iter().flat_map(|m| &m.blend_shapes).map(|b| b.name.as_str()).collect();
            assert_eq!(names.len(), targets.len(), "{ctx}");
            for (t, b) in targets.iter().zip(s.meshes.iter().flat_map(|m| &m.blend_shapes)) {
                assert_eq!(b.name, t["name"].as_str().unwrap(), "{ctx}");
                let max = t["delta_max"].as_array().unwrap();
                for c in 0..3 {
                    let got = b.position_deltas.iter().map(|d| d[c]).fold(f32::MIN, f32::max) as f64;
                    assert!((got - max[c].as_f64().unwrap()).abs() < 1e-4, "{} delta_max[{c}] {got}: {ctx}", b.name);
                }
            }
        }
        if let Some(extras) = exp["node_extras"].as_array() {
            for want in extras {
                assert!(
                    s.extensions.data.iter().any(|(k, v)| k.starts_with("gltf:node:") && k.ends_with(":extras") && v == want),
                    "node extras {want} not preserved: {:?}",
                    s.extensions.data
                );
            }
        }
        checked += 1;
    }
    assert!(checked >= 12, "only {checked} fixtures had goldens");
}

#[test]
fn more_than_four_influences_survive() {
    let s = import(&fixtures().join("skinned_blend6.glb")).scene;
    let skin = s.meshes[0].skin.as_ref().unwrap();
    let mut hist = std::collections::BTreeMap::new();
    for v in &skin.influences_per_vertex {
        *hist.entry(v.len()).or_insert(0) += 1;
    }
    assert!(hist.keys().any(|&k| k > 4), "{hist:?}");
    assert_eq!(skin.inverse_bind_matrices.len(), s.skeletons[0].bones.len());
}

#[test]
fn sheared_node_is_reported_and_its_matrix_kept() {
    let path = fixtures().join("shear_node.glb");
    let out = import(&path);
    assert!(codes(&out.report).contains(&"GLTF_SHEAR"), "{}", out.report.to_text());
    let exp: Value = serde_json::from_str(&std::fs::read_to_string(path.with_extension("expected.json")).unwrap()).unwrap();
    let want: Vec<f64> = exp["sheared_node_matrix_column_major"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let (_, m) = out.scene.extensions.data.iter().find(|(k, _)| k.ends_with(":matrix")).expect("matrix in bag");
    let got: Vec<f64> = m.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    for (a, b) in got.iter().zip(&want) {
        assert!((a - b).abs() < 1e-6, "{got:?} vs {want:?}");
    }
    // Unedited, the exact matrix is written back; reimport finds the same shear.
    let t = Tmp::new("shear");
    let o = t.0.join("o.glb");
    reg().export(&out.scene, &o, OpOptions::default()).unwrap();
    let again = import(&o);
    assert!(codes(&again.report).contains(&"GLTF_SHEAR"));
    assert_eq!(again.scene.extensions.data, out.scene.extensions.data);
}

// ------------------------------------------------------------------ round trips

fn close(a: &[f64], b: &[f64], tol: f64) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

/// Everything ABI v1 carries must survive IR → glTF → IR.
fn assert_same(a: &IrScene, b: &IrScene, ctx: &str) {
    assert_eq!(a.nodes.len(), b.nodes.len(), "{ctx} nodes");
    for (x, y) in a.nodes.iter().zip(&b.nodes) {
        assert_eq!((&x.name, x.parent, x.mesh, x.skeleton), (&y.name, y.parent, y.mesh, y.skeleton), "{ctx}");
        assert!(close(&x.local.t, &y.local.t, 1e-6) && close(&x.local.s, &y.local.s, 1e-6), "{ctx} {} local", x.name);
        let (r1, r2) = (x.local.r, y.local.r);
        assert!(close(&r1, &r2, 1e-6) || close(&r1, &r2.map(|v| -v), 1e-6), "{ctx} {} local rotation", x.name);
    }
    assert_eq!(a.meshes.len(), b.meshes.len(), "{ctx} meshes");
    for (x, y) in a.meshes.iter().zip(&b.meshes) {
        assert_eq!(x.name, y.name);
        assert_eq!(x.positions, y.positions, "{ctx} positions");
        assert_eq!(x.indices, y.indices, "{ctx} indices");
        assert_eq!(x.normals, y.normals, "{ctx} normals");
        assert_eq!(x.tangents, y.tangents, "{ctx} tangents");
        assert_eq!(x.uvs, y.uvs, "{ctx} uvs");
        assert_eq!(x.colors, y.colors, "{ctx} colors");
        assert_eq!(x.submeshes, y.submeshes, "{ctx} submeshes");
        assert_eq!(x.blend_shapes, y.blend_shapes, "{ctx} morphs");
        match (&x.skin, &y.skin) {
            (Some(p), Some(q)) => {
                assert_eq!(p.skeleton, q.skeleton);
                assert_eq!(p.influences_per_vertex, q.influences_per_vertex, "{ctx} influences");
                for (m, n) in p.inverse_bind_matrices.iter().zip(&q.inverse_bind_matrices) {
                    assert!(close(m, n, 1e-6), "{ctx} ibm");
                }
            }
            (None, None) => {}
            _ => panic!("{ctx}: skin presence differs"),
        }
    }
    assert_eq!(a.skeletons.len(), b.skeletons.len(), "{ctx} skeletons");
    for (x, y) in a.skeletons.iter().zip(&b.skeletons) {
        assert_eq!((&x.name, x.root_count, x.bones.len()), (&y.name, y.root_count, y.bones.len()));
        for (p, q) in x.bones.iter().zip(&y.bones) {
            assert_eq!((p.id, p.parent_index, &p.name, p.role, p.deform), (q.id, q.parent_index, &q.name, q.role, q.deform), "{ctx}");
            assert_eq!((p.length, p.roll), (q.length, q.roll), "{ctx} {} length/roll", p.name);
            assert!(close(&p.rest_local.t, &q.rest_local.t, 1e-6), "{ctx} {} rest t", p.name);
            let (r1, r2) = (p.rest_local.r, q.rest_local.r);
            assert!(close(&r1, &r2, 1e-6) || close(&r1, &r2.map(|v| -v), 1e-6), "{ctx} {} rest r", p.name);
            assert!(close(&p.bind_local.t, &q.bind_local.t, 1e-5), "{ctx} {} bind t", p.name);
        }
    }
    assert_eq!(a.materials, b.materials, "{ctx} materials");
    assert_eq!(a.extensions.data, b.extensions.data, "{ctx} extension bag");
}

#[test]
fn glb_round_trip_is_lossless_and_deterministic() {
    let t = Tmp::new("rt");
    for path in glb_fixtures() {
        let ctx = path.display().to_string();
        let a = import(&path).scene;
        let o1 = t.0.join("a.glb");
        let out = reg().export(&a, &o1, OpOptions::default()).unwrap_or_else(|e| panic!("{ctx}: {e:?}"));
        assert!(!out.report.has_errors(), "{ctx}: {}", out.report.to_text());
        let b = import(&o1).scene;
        assert_same(&a, &b, &ctx);
        let o2 = t.0.join("b.glb");
        reg().export(&b, &o2, OpOptions::default()).unwrap();
        assert_same_bytes(&o1, &o2, &format!("{ctx}: export not idempotent"));
        reg().export(&a, &o2, OpOptions::default()).unwrap();
        assert_same_bytes(&o1, &o2, &format!("{ctx}: export not deterministic"));
    }
}

/// Byte equality of two GLBs; on mismatch, report the first differing JSON
/// path instead of a raw byte dump.
fn assert_same_bytes(a: &Path, b: &Path, ctx: &str) {
    let (x, y) = (std::fs::read(a).unwrap(), std::fs::read(b).unwrap());
    if x == y {
        return;
    }
    let json = |d: &[u8]| -> Value {
        let n = u32::from_le_bytes([d[12], d[13], d[14], d[15]]) as usize;
        serde_json::from_slice(&d[20..20 + n]).unwrap()
    };
    fn first_diff(p: &str, a: &Value, b: &Value) -> Option<String> {
        match (a, b) {
            (Value::Object(m), Value::Object(n)) => {
                for k in m.keys().chain(n.keys()) {
                    match (m.get(k), n.get(k)) {
                        (Some(u), Some(v)) => {
                            if let Some(d) = first_diff(&format!("{p}.{k}"), u, v) {
                                return Some(d);
                            }
                        }
                        (u, v) => return Some(format!("{p}.{k}: {u:?} vs {v:?}")),
                    }
                }
                None
            }
            (Value::Array(m), Value::Array(n)) if m.len() == n.len() => {
                m.iter().zip(n).enumerate().find_map(|(i, (u, v))| first_diff(&format!("{p}[{i}]"), u, v))
            }
            _ => (a != b).then(|| format!("{p}: {a} vs {b}")),
        }
    }
    let d = first_diff("$", &json(&x), &json(&y)).unwrap_or_else(|| "JSON equal; BIN chunk differs".into());
    panic!("{ctx}: {d}");
}

#[test]
fn gltf_json_output_is_self_contained() {
    let t = Tmp::new("json");
    let a = import(&fixtures().join("chain_3bone.glb")).scene;
    let o = t.0.join("c.gltf");
    reg().export(&a, &o, OpOptions::default()).unwrap();
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(text.starts_with('{') && text.contains("data:application/octet-stream;base64,"));
    assert_same(&a, &import(&o).scene, "gltf json");
}

#[test]
fn foreign_bag_entries_and_bone_metadata_round_trip() {
    let t = Tmp::new("bag");
    let mut a = import(&fixtures().join("chain_3bone.glb")).scene;
    a.extensions.data.insert("vrm:spring:0".into(), json!({"stiffness": 0.5}));
    a.extensions.data.insert("gltf:node:999:extras".into(), json!("stale index"));
    let b0 = &mut a.skeletons[0].bones[0];
    b0.role = bw_ir::BoneRole::Root;
    b0.deform = false;
    b0.roll = 0.25;
    b0.length = 3.5;
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    assert!(codes(&out.report).contains(&"GLTF_BAG_IN_EXTRAS"), "{}", out.report.to_text());
    let b = import(&o).scene;
    assert_same(&a, &b, "bag");
}

// ------------------------------------------------------------------ export issues

#[test]
fn exporter_reports_instead_of_silently_fixing() {
    let t = Tmp::new("issues");
    let mut a = import(&fixtures().join("cylinder_2bone.glb")).scene;
    let skin = a.meshes[0].skin.as_mut().unwrap();
    for v in &mut skin.influences_per_vertex {
        for i in v {
            i.weight *= 0.5;
        }
    }
    skin.inverse_bind_matrices.clear();
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions { force: true, ..Default::default() }).unwrap();
    let c = codes(&out.report);
    assert!(c.contains(&"GLTF_WEIGHTS_NOT_NORMALIZED"), "{}", out.report.to_text());
    assert!(c.contains(&"GLTF_IBM_DERIVED"), "{}", out.report.to_text());
    let b = import(&o).scene;
    let w: f32 = b.meshes[0].skin.as_ref().unwrap().influences_per_vertex[0].iter().map(|i| i.weight).sum();
    assert!((w - 0.5).abs() < 1e-5, "weights written unchanged, got sum {w}");
}

#[test]
fn unassigned_triangles_and_no_submesh_meshes_are_kept() {
    let t = Tmp::new("sub");
    let mut a = import(&fixtures().join("extras_cube.glb")).scene;
    let m = &mut a.meshes[0];
    let tris = m.indices.len() as u32;
    m.submeshes = vec![bw_ir::Submesh { start: 0, count: 6, material: m.submeshes[0].material }];
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    assert!(codes(&out.report).contains(&"GLTF_UNASSIGNED_TRIANGLES"));
    let b = import(&o).scene;
    assert_eq!(b.meshes[0].indices.len() as u32, tris);
    assert_eq!(b.meshes[0].submeshes.len(), 2);

    a.meshes[0].submeshes.clear();
    reg().export(&a, &o, OpOptions::default()).unwrap();
    let b = import(&o).scene;
    assert_eq!(b.meshes[0].indices, a.meshes[0].indices);
}

/// A skinned mesh that no node places (scenes built in code, e.g. the
/// auto-rig corpus) is written on a new root node with its skin, and the
/// report says so; before, the skin vanished without a report entry.
#[test]
fn unplaced_skinned_mesh_gets_a_node_and_keeps_its_skin() {
    let t = Tmp::new("unplaced");
    let mut a = import(&fixtures().join("cylinder_2bone.glb")).scene;
    for n in &mut a.nodes {
        n.mesh = None;
    }
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    assert!(codes(&out.report).contains(&"GLTF_MESH_PLACED"), "{}", out.report.to_text());
    let b = import(&o).scene;
    assert!(b.meshes[0].skin.is_some(), "skin kept");
    let holder = b.nodes.iter().find(|n| n.mesh.is_some()).expect("a node places the mesh");
    assert_eq!(holder.parent, None);
    assert_eq!(holder.name, a.meshes[0].name);
}

// ------------------------------------------------------------------ malformed input

#[test]
fn malformed_corpus_fails_cleanly() {
    for name in ["truncated.glb", "huge_vertex_count.glb"] {
        let (code, report) = plugin_err(reg().import(&fixtures().join("malformed").join(name), OpOptions::default()));
        assert_eq!(code, RIG_ERR_FORMAT, "{name}: {}", report.to_text());
        assert!(report.has_errors(), "{name}");
    }
}

#[test]
fn every_truncation_is_a_format_error() {
    let t = Tmp::new("trunc");
    let full = std::fs::read(fixtures().join("morph_cube.glb")).unwrap();
    let r = reg();
    for cut in (0..full.len()).step_by(97).chain([1, 11, 12, 19, 20, full.len() - 1]) {
        let p = t.write("t.glb", &full[..cut]);
        match r.import(&p, OpOptions::default()) {
            Err(HostError::Plugin { code, .. }) => assert_eq!(code, RIG_ERR_FORMAT, "cut at {cut}"),
            Err(HostError::NoImporter(_)) if cut < 4 => {}
            other => panic!("cut at {cut}: {:?}", other.map(|o| o.report.to_text())),
        }
    }
}

#[test]
fn byte_corruption_never_crashes_or_panics() {
    let t = Tmp::new("flip");
    let full = std::fs::read(fixtures().join("cylinder_2bone.glb")).unwrap();
    let r = reg();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    for _ in 0..300 {
        let mut bytes = full.clone();
        for _ in 0..4 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = (seed % bytes.len() as u64) as usize;
            bytes[at] = (seed >> 32) as u8;
        }
        let p = t.write("f.glb", &bytes);
        if let Err(HostError::Plugin { code, report, .. }) = r.import(&p, OpOptions::default()) {
            assert_ne!(code, RIG_ERR_INTERNAL, "plugin panicked: {}", report.to_text());
        }
    }
}

// ------------------------------------------------------------------ hand-built documents

#[derive(Default)]
struct Doc {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Doc {
    fn raw(&mut self, bytes: &[u8], component: u32, count: usize, ty: &str, extra: Value) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        self.views.push(json!({ "buffer": 0, "byteOffset": self.bin.len(), "byteLength": bytes.len() }));
        self.bin.extend_from_slice(bytes);
        let mut a = json!({ "bufferView": self.views.len() - 1, "componentType": component, "count": count, "type": ty });
        if let (Value::Object(a), Value::Object(e)) = (&mut a, extra) {
            a.extend(e);
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }
    fn f32s(&mut self, d: &[f32], comps: usize, ty: &str) -> usize {
        let bytes: Vec<u8> = d.iter().flat_map(|v| v.to_le_bytes()).collect();
        let extra = if ty == "VEC3" {
            let col = |c: usize| d.iter().skip(c).step_by(3).copied();
            let mn: Vec<f32> = (0..3).map(|c| col(c).fold(f32::MAX, f32::min)).collect();
            let mx: Vec<f32> = (0..3).map(|c| col(c).fold(f32::MIN, f32::max)).collect();
            json!({ "min": mn, "max": mx })
        } else {
            json!({})
        };
        self.raw(&bytes, 5126, d.len() / comps, ty, extra)
    }
    fn u16s(&mut self, d: &[u16], comps: usize, ty: &str) -> usize {
        let bytes: Vec<u8> = d.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.raw(&bytes, 5123, d.len() / comps, ty, json!({}))
    }
    fn finish(self, mut root: Value, uri: Option<&str>) -> (String, Vec<u8>) {
        let uri = uri.map_or_else(|| format!("data:application/octet-stream;base64,{}", b64::encode(&self.bin)), str::to_string);
        root["asset"] = json!({ "version": "2.0" });
        root["buffers"] = json!([{ "byteLength": self.bin.len(), "uri": uri }]);
        root["bufferViews"] = Value::Array(self.views);
        root["accessors"] = Value::Array(self.accessors);
        (root.to_string(), self.bin)
    }
}

const TRI: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

#[test]
fn primitive_modes_and_attribute_gaps() {
    let mut d = Doc::default();
    let strip = d.f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0], 3, "VEC3");
    let strip_n = d.f32s(&[0.0, 0.0, 1.0].repeat(4), 3, "VEC3");
    let tri = d.f32s(&TRI, 3, "VEC3");
    let uv1 = d.f32s(&[0.5; 6], 2, "VEC2");
    let root = json!({
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "name": "m" }],
        "meshes": [{ "primitives": [
            { "attributes": { "POSITION": strip, "NORMAL": strip_n }, "mode": 5 },
            { "attributes": { "POSITION": tri }, "mode": 0 },
            { "attributes": { "POSITION": tri, "TEXCOORD_1": uv1 } },
        ]}],
    });
    let (text, _) = d.finish(root, None);
    let t = Tmp::new("modes");
    let out = import(&t.write("m.gltf", text));
    let m = &out.scene.meshes[0];
    assert_eq!(m.positions.len(), 7, "strip (4) + triangle (3); points dropped");
    assert_eq!(m.indices, vec![0, 1, 2, 2, 1, 3, 4, 5, 6]);
    assert_eq!(m.normals.len(), 7);
    assert_eq!(m.normals[6], [0.0; 3], "zero-filled");
    assert_eq!(m.uvs.len(), 2, "set 0 filled below set 1");
    assert_eq!(m.uvs[1][4], [0.5, 0.5]);
    let c = codes(&out.report);
    for want in ["GLTF_TRIANGULATED", "GLTF_PRIMITIVE_NOT_TRIANGLES", "GLTF_ATTR_ZERO_FILLED"] {
        assert!(c.contains(&want), "{want}: {}", out.report.to_text());
    }
}

#[test]
fn primitives_sharing_accessors_share_vertices() {
    let mut d = Doc::default();
    let quad = d.f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0], 3, "VEC3");
    let a = d.u16s(&[0, 1, 2], 1, "SCALAR");
    let b = d.u16s(&[2, 1, 3], 1, "SCALAR");
    let root = json!({
        "nodes": [{ "mesh": 0 }],
        "materials": [{ "name": "x" }, { "name": "y" }],
        "meshes": [{ "primitives": [
            { "attributes": { "POSITION": quad }, "indices": a, "material": 0 },
            { "attributes": { "POSITION": quad }, "indices": b, "material": 1 },
        ]}],
    });
    let (text, _) = d.finish(root, None);
    let t = Tmp::new("shared");
    let s = import(&t.write("q.gltf", text)).scene;
    let m = &s.meshes[0];
    assert_eq!(m.positions.len(), 4, "shared POSITION read once");
    assert_eq!(m.indices, vec![0, 1, 2, 2, 1, 3]);
    let mats: Vec<_> = m.submeshes.iter().map(|x| (x.start, x.count, x.material)).collect();
    assert_eq!(mats, [(0, 3, Some(0)), (3, 3, Some(1))]);
}

fn skin_doc(joints0: &[u16]) -> (String, Vec<u8>) {
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let j0 = d.u16s(joints0, 4, "VEC4");
    let w0 = d.f32s(&[0.5, 0.5, 0.0, 0.0, 0.25, 0.25, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 4, "VEC4");
    let j1 = d.u16s(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 4, "VEC4");
    let w1 = d.f32s(&[0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 4, "VEC4");
    let root = json!({
        "scenes": [{ "nodes": [0, 1] }],
        "nodes": [
            { "name": "body", "mesh": 0, "skin": 0, "translation": [5.0, 0.0, 0.0] },
            { "name": "j0", "children": [2], "translation": [0.0, 0.0, 1.0] },
            { "name": "j1", "children": [3], "translation": [0.0, 1.0, 0.0], "extras": { "tag": "tip" } },
            { "name": "attach", "mesh": 1, "translation": [0.0, 0.0, 2.0] },
        ],
        "skins": [{ "joints": [2, 1], "name": "rig" }],
        "meshes": [
            { "primitives": [{ "attributes": { "POSITION": pos, "JOINTS_0": j0, "WEIGHTS_0": w0, "JOINTS_1": j1, "WEIGHTS_1": w1 } }] },
            { "primitives": [{ "attributes": { "POSITION": pos } }] },
        ],
    });
    d.finish(root, None)
}

#[test]
fn skins_are_reordered_parents_first_and_weight_sets_merged() {
    let t = Tmp::new("skin");
    let (text, _) = skin_doc(&[0, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0]);
    let out = import(&t.write("s.gltf", text));
    let s = &out.scene;
    let sk = &s.skeletons[0];
    assert_eq!(sk.name, "rig");
    let names: Vec<_> = sk.bones.iter().map(|b| (b.name.as_str(), b.parent_index, b.id)).collect();
    assert_eq!(names, [("j0", -1, 1), ("j1", 0, 2)], "joint list was child-first");
    assert_eq!(sk.bones[0].rest_local.t, [0.0, 0.0, 1.0]);
    assert_eq!(sk.bones[1].rest_local.t, [0.0, 1.0, 0.0]);
    assert_eq!((sk.bones[0].length, sk.bones[1].length), (1.0, 1.0));
    let infl: Vec<Vec<(u32, f32)>> = s.meshes[0]
        .skin
        .as_ref()
        .unwrap()
        .influences_per_vertex
        .iter()
        .map(|v| v.iter().map(|i| (i.bone_index, i.weight)).collect())
        .collect();
    assert_eq!(infl, vec![vec![(1, 0.5), (0, 0.5)], vec![(0, 0.5), (1, 0.5)], vec![(1, 1.0)]]);
    let body = s.nodes.iter().find(|n| n.name == "body").unwrap();
    assert_eq!(body.local, bw_math::Trs::IDENTITY, "skinned mesh node transform is ignored by glTF");
    assert_eq!(body.skeleton, Some(sk.id));
    let attach = s.nodes.iter().find(|n| n.name == "attach").unwrap();
    assert_eq!((attach.parent, attach.local.t), (None, [0.0, 1.0, 3.0]), "re-rooted at world transform");
    assert_eq!(s.extensions.data["gltf:bone:0:2:extras"], json!({ "tag": "tip" }));
    let c = codes(&out.report);
    for want in ["GLTF_DUPLICATE_JOINT", "GLTF_NODE_UNDER_JOINT", "BONE_LENGTH_DERIVED"] {
        assert!(c.contains(&want), "{want}: {}", out.report.to_text());
    }
    assert!(!out.report.has_errors(), "{}", out.report.to_text());

    // Round trip keeps the bone ids and the extras.
    let o = t.0.join("o.glb");
    reg().export(s, &o, OpOptions::default()).unwrap();
    assert_same(s, &import(&o).scene, "synthetic skin");
}

#[test]
fn primitive_and_skin_extras_are_kept_in_the_bag() {
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let j0 = d.u16s(&[0; 12], 4, "VEC4");
    let w0 = d.f32s(&[1.0, 0.0, 0.0, 0.0].repeat(3), 4, "VEC4");
    let root = json!({
        "extensionsUsed": ["EXT_bonewrite_test"],
        "scenes": [{ "nodes": [0, 1] }],
        "nodes": [{ "name": "body", "mesh": 0, "skin": 0 }, { "name": "j0" }],
        "skins": [{ "joints": [1], "skeleton": 1, "extras": { "rig": "a" }, "extensions": { "EXT_bonewrite_test": { "k": 1 } } }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": pos, "JOINTS_0": j0, "WEIGHTS_0": w0 },
            "extras": { "lod": 2 },
            "extensions": { "EXT_bonewrite_test": { "variant": 3 } },
        }]}],
    });
    let (text, _) = d.finish(root, None);
    let t = Tmp::new("primbag");
    let out = import(&t.write("p.gltf", text));
    let bag = &out.scene.extensions.data;
    assert_eq!(bag["gltf:mesh:0:primitive:0:extras"], json!({ "lod": 2 }), "{bag:?}");
    assert_eq!(bag["gltf:mesh:0:primitive:0:extensions"], json!({ "EXT_bonewrite_test": { "variant": 3 } }));
    assert_eq!(bag["gltf:skin:0:extras"], json!({ "rig": "a" }));
    assert_eq!(bag["gltf:skin:0:extensions"], json!({ "EXT_bonewrite_test": { "k": 1 } }));
    assert_eq!(bag["gltf:skin:0:skeleton"], json!({ "node": 1, "name": "j0" }));
    // Kept through export (scene extras) and re-import.
    let o = t.0.join("o.glb");
    reg().export(&out.scene, &o, OpOptions::default()).unwrap();
    assert_same(&out.scene, &import(&o).scene, "primitive bag");
}

#[test]
fn joint_index_out_of_range_is_rejected() {
    let t = Tmp::new("jrange");
    let (text, _) = skin_doc(&[0, 7, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0]);
    let (code, report) = plugin_err(reg().import(&t.write("s.gltf", text), OpOptions::default()));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(codes(&report).contains(&"GLTF_JOINT_RANGE"), "{}", report.to_text());
}

#[test]
fn external_buffers_go_through_the_capability_gate() {
    let t = Tmp::new("ext");
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let root = json!({ "scenes": [{ "nodes": [0] }], "nodes": [{ "mesh": 0 }], "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos } }] }] });
    let (text, bin) = d.finish(root.clone(), Some("sub%20dir/tri.bin"));
    t.write("sub dir/tri.bin", &bin);
    let ok = import(&t.write("in/../a.gltf", &text));
    assert_eq!(ok.scene.meshes[0].positions.len(), 3);

    let outside = Tmp::new("outside");
    outside.write("tri.bin", &bin);
    let rel = format!("../{}/tri.bin", outside.0.file_name().unwrap().to_string_lossy());
    let mut d = Doc::default();
    d.f32s(&TRI, 3, "VEC3");
    let (text, _) = d.finish(root.clone(), Some(&rel));
    let (code, report) = plugin_err(reg().import(&t.write("b.gltf", text), OpOptions::default()));
    assert_eq!(code, RIG_ERR_PERMISSION);
    assert!(codes(&report).contains(&"CAPABILITY_DENIED"), "{}", report.to_text());

    let mut d = Doc::default();
    d.f32s(&TRI, 3, "VEC3");
    let (text, _) = d.finish(root.clone(), Some("missing.bin"));
    let (code, report) = plugin_err(reg().import(&t.write("c.gltf", text), OpOptions::default()));
    assert_eq!(code, RIG_ERR_NOT_FOUND, "{}", report.to_text());
    assert!(codes(&report).contains(&"GLTF_BUFFER"));

    let mut d = Doc::default();
    d.f32s(&TRI, 3, "VEC3");
    let (text, _) = d.finish(root, Some("data:application/octet-stream;base64,@@@@"));
    let (code, report) = plugin_err(reg().import(&t.write("d.gltf", text), OpOptions::default()));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(codes(&report).contains(&"GLTF_BUFFER"));
}

#[test]
fn accessor_ranges_are_checked_before_reading() {
    let t = Tmp::new("acc");
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    d.accessors[pos]["count"] = 1000.into();
    let root = json!({ "nodes": [{ "mesh": 0 }], "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos } }] }] });
    let (text, _) = d.finish(root, None);
    let (code, report) = plugin_err(reg().import(&t.write("a.gltf", text), OpOptions::default()));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(codes(&report).contains(&"GLTF_ACCESSOR"), "{}", report.to_text());

    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let idx = d.u16s(&[0, 1, 9], 1, "SCALAR");
    let root = json!({ "nodes": [{ "mesh": 0 }], "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos }, "indices": idx }] }] });
    let (text, _) = d.finish(root, None);
    let (_, report) = plugin_err(reg().import(&t.write("b.gltf", text), OpOptions::default()));
    assert!(codes(&report).contains(&"GLTF_INDEX_RANGE"), "{}", report.to_text());

    let mut d = Doc::default();
    let pos = d.u16s(&[0; 9], 3, "VEC3");
    let root = json!({ "nodes": [{ "mesh": 0 }], "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos } }] }] });
    let (text, _) = d.finish(root, None);
    let (_, report) = plugin_err(reg().import(&t.write("c.gltf", text), OpOptions::default()));
    assert!(codes(&report).iter().any(|c| c.starts_with("GLTF_")), "{}", report.to_text());
}

#[test]
fn scene_option_selects_and_validates() {
    let t = Tmp::new("scene");
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let root = json!({
        "scene": 0,
        "scenes": [{ "nodes": [0] }, { "nodes": [1] }],
        "nodes": [{ "name": "first", "mesh": 0 }, { "name": "second", "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos } }] }],
    });
    let (text, _) = d.finish(root, None);
    let p = t.write("s.gltf", text);
    let a = import(&p);
    assert_eq!(a.scene.nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["first"]);
    assert!(codes(&a.report).contains(&"GLTF_SCENE_SKIPPED"));
    let o = |j: &str| OpOptions { options_json: Some(j.into()), ..Default::default() };
    let b = reg().import(&p, o(r#"{"scene":1}"#)).unwrap();
    assert_eq!(b.scene.nodes[0].name, "second");
    let (code, _) = plugin_err(reg().import(&p, o(r#"{"scene":5}"#)));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(matches!(reg().import(&p, o(r#"{"scene":-1}"#)), Err(HostError::Options(_))));
}
