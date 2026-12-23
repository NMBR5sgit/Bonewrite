use super::*;
use bw_ir::{Influence, IrNode, IrSkinBinding};
use bw_math::Trs;
use serde_json::json;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r.register_builtin(fmt_fbx::ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("bw_roundtrip_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Tmp(d)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn node(id: u32, name: &str, parent: Option<u32>) -> IrNode {
    IrNode { id, name: name.into(), parent, local: Trs::IDENTITY, mesh: None, skeleton: None, tags: vec![], visible: true }
}

fn scene() -> IrScene {
    import(&fixtures().join("chain_3bone.glb"))
}

fn import(p: &Path) -> IrScene {
    reg().import(p, OpOptions::default()).unwrap().scene
}

#[test]
fn identical_scenes_have_no_differences() {
    let s = scene();
    assert!(diff_scenes(&s, &s.clone(), &DiffOptions::default()).is_empty());
}

#[test]
fn equivalent_representations_are_not_differences() {
    let mut a = IrScene { nodes: vec![node(0, "root", None), node(1, "arm", Some(0))], ..Default::default() };
    a.nodes[1].local.r = [0.0, 0.6, 0.0, 0.8];
    let mut b = a.clone();
    // Renumbered and reordered nodes, negated quaternion.
    b.nodes = vec![node(7, "arm", Some(9)), node(9, "root", None)];
    b.nodes[0].local.r = [0.0, -0.6, 0.0, -0.8];
    assert_eq!(diff_scenes(&a, &b, &DiffOptions::default()), vec![]);

    // Influence order and explicit zero weights.
    let mut m = bw_ir::IrMesh { positions: vec![[0.0; 3]], indices: vec![], ..Default::default() };
    let inf = |bone_index, weight| Influence { bone_index, weight };
    m.skin = Some(IrSkinBinding { skeleton: 0, influences_per_vertex: vec![vec![inf(0, 0.25), inf(1, 0.75)]], inverse_bind_matrices: vec![] });
    let mut a = IrScene::default();
    a.meshes.push(m.clone());
    m.skin.as_mut().unwrap().influences_per_vertex = vec![vec![inf(1, 0.75), inf(2, 0.0), inf(0, 0.25)]];
    let mut b = IrScene::default();
    b.meshes.push(m);
    assert_eq!(diff_scenes(&a, &b, &DiffOptions::default()), vec![]);

    // A whole-mesh submesh without a material is the same as none; partial
    // or material-carrying ones are not.
    let mesh = |subs: Vec<bw_ir::Submesh>| IrScene { meshes: vec![bw_ir::IrMesh { indices: vec![0, 1, 2], submeshes: subs, ..Default::default() }], ..Default::default() };
    let sub = |count, material| bw_ir::Submesh { start: 0, count, material };
    let none = mesh(vec![]);
    assert!(diff_scenes(&none, &mesh(vec![sub(3, None)]), &DiffOptions::default()).is_empty());
    assert!(!diff_scenes(&none, &mesh(vec![sub(3, Some(0))]), &DiffOptions::default()).is_empty());
    assert!(!diff_scenes(&none, &mesh(vec![sub(2, None)]), &DiffOptions::default()).is_empty());
}

#[test]
fn every_kind_of_difference_is_reported_with_its_path() {
    let a = scene();
    let mut b = a.clone();
    b.meshes[0].positions[1][2] += 0.5;
    b.meshes[0].normals.pop();
    b.materials.clear();
    b.extensions.data.insert("x:new".into(), json!(1));
    b.nodes[0].name = "re named".into();
    let d = diff_scenes(&a, &b, &DiffOptions::default());
    let find = |p: &str| d.iter().find(|x| x.path == p).unwrap_or_else(|| panic!("{p} not in {d:#?}"));
    let pos = find("meshes[0].positions[1][2]");
    assert_eq!(pos.kind, DiffKind::Changed);
    assert!((pos.delta.unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(find("meshes[0].normals").kind, DiffKind::Length);
    assert_eq!(find("extensions.data[\"x:new\"]").kind, DiffKind::Added);
    // Plain names are dotted, others quoted.
    let old = format!("nodes.{}", a.nodes[0].name);
    assert_eq!(find(&old).kind, DiffKind::Missing);
    assert_eq!(find("nodes[\"re named\"]").kind, DiffKind::Added);
    if !a.materials.is_empty() {
        assert_eq!(find("materials").kind, DiffKind::Length);
    }
    // Sorted by path: deterministic.
    let again = diff_scenes(&a, &b, &DiffOptions::default());
    assert_eq!(d, again);
}

#[test]
fn tolerance_and_ignore_rules() {
    let a = scene();
    let mut b = a.clone();
    b.meshes[0].positions[0][0] += 1e-7;
    b.source_metadata.source_path = Some("elsewhere".into());
    assert!(diff_scenes(&a, &b, &DiffOptions::default()).is_empty());
    let strict = DiffOptions { abs_tol: 0.0, rel_tol: 0.0, ignore: vec![] };
    let d = diff_scenes(&a, &b, &strict);
    assert!(d.iter().any(|x| x.path == "source_metadata.source_path"), "{d:#?}");
    assert!(d.iter().any(|x| x.path == "meshes[0].positions[0][0]"), "{d:#?}");
    // Ignoring a path covers what is below it but not look-alike siblings.
    let o = DiffOptions { ignore: vec!["meshes".into()], ..strict.clone() };
    assert!(!diff_scenes(&a, &b, &o).iter().any(|x| x.path.starts_with("meshes")));
    let o = DiffOptions { ignore: vec!["mesh".into()], ..strict };
    assert!(diff_scenes(&a, &b, &o).iter().any(|x| x.path.starts_with("meshes")));
}

#[test]
fn grouping_by_pattern() {
    assert_eq!(pattern("meshes[0].positions[12][1]"), "meshes[*].positions[*][*]");
    assert_eq!(pattern("nodes[\"a/b\"].local.t[0]"), "nodes[\"a/b\"].local.t[*]");
    let a = scene();
    let mut b = a.clone();
    for p in &mut b.meshes[0].positions {
        p[1] += 0.25;
    }
    b.meshes[0].positions[0][1] += 0.25;
    let g = summarize(&diff_scenes(&a, &b, &DiffOptions::default()));
    assert_eq!(g.len(), 1, "{g:#?}");
    assert_eq!(g[0].pattern, "meshes[*].positions[*][*]");
    assert_eq!(g[0].count, a.meshes[0].positions.len());
    assert!((g[0].max_delta.unwrap() - 0.5).abs() < 1e-6);
}

#[test]
fn degenerate_scenes_do_not_panic() {
    let a = IrScene { nodes: vec![node(0, "loop", Some(1)), node(1, "loop", Some(0)), node(2, "dup", None), node(3, "dup", None)], ..Default::default() };
    let b = IrScene::default();
    let d = diff_scenes(&a, &b, &DiffOptions::default());
    assert_eq!(d.iter().filter(|x| x.kind == DiffKind::Missing).count(), 4, "{d:#?}");
    assert!(d.iter().any(|x| x.path == "nodes[\"dup#2\"]"));
}

#[test]
fn glb_round_trip_is_lossless_and_reported() {
    let t = Tmp::new("glb");
    let rt = round_trip(&reg(), &scene(), &t.0.join("out.glb"), &DiffOptions::default()).unwrap();
    assert!(rt.is_lossless(), "{}", rt.to_text());
    assert_eq!(rt.exporter, rt.importer);
    assert!(rt.to_text().starts_with("round trip via out.glb"), "{}", rt.to_text());
    let j = rt.to_json();
    assert_eq!(j["lossless"], true);
    assert_eq!(j["file"], "out.glb");
}

#[test]
fn lossy_round_trip_is_grouped_and_never_silent() {
    let t = Tmp::new("fbx");
    let mut s = scene();
    s.extensions.data.insert("custom:thing".into(), json!({ "a": 1 }));
    let rt = round_trip(&reg(), &s, &t.0.join("out.fbx"), &DiffOptions::default()).unwrap();
    assert!(!rt.is_lossless());
    assert!(rt.differences.iter().any(|d| d.path == "extensions.data[\"custom:thing\"]" && d.kind == DiffKind::Missing), "{}", rt.to_text());
    assert!(!rt.is_silent_loss(), "{}", rt.to_text());
    assert!(rt.to_text().contains("FBX_EXTENSIONS_DROPPED"), "{}", rt.to_text());
    assert_eq!(rt.to_json()["silent_loss"], false);
}

#[test]
fn silent_loss_is_flagged() {
    let mut rt = RoundTrip {
        file: "x".into(),
        exporter: "e".into(),
        importer: "i".into(),
        export: FidelityReport::new("export", "e"),
        import: FidelityReport::new("import", "i"),
        differences: vec![Difference { path: "a".into(), kind: DiffKind::Changed, left: json!(1), right: json!(2), delta: Some(1.0) }],
    };
    assert!(rt.is_silent_loss());
    assert!(rt.to_text().contains("SILENT LOSS"), "{}", rt.to_text());
    rt.export.read("A", "read only");
    assert!(rt.is_silent_loss(), "Read entries do not explain a change");
    rt.export.dropped("B", "b");
    assert!(!rt.is_silent_loss());
}

#[test]
fn host_errors_are_returned_not_panicked() {
    let t = Tmp::new("err");
    assert!(round_trip(&reg(), &scene(), &t.0.join("out.unknownext"), &DiffOptions::default()).is_err());
}
