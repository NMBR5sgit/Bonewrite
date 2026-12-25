//! 3MF exporter tests through the real plugin host: IR → 3MF → IR round
//! trips (meshes, hierarchy, units/axes, textures, metadata), package
//! structure, byte-identical determinism and report coverage.

use super::*;
use bw_core::FidelityReport;
use bw_ir::{
    AnimPath, AnimTarget, Influence, Interpolation, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrImage, IrMaterial, IrMesh, IrNode, IrScene,
    IrSkeleton, IrSkinBinding, IrTextureRef, IrUvTransform, Submesh, WrapMode,
};
use bw_math::{Mat4, Trs, mat4_mul, mat4_transform_point, quat_from_axis_angle};
use bw_plugin_host::{ExportOutcome, HostError, OpOptions, Registry};
use std::io::Read as _;
use std::path::{Path, PathBuf};

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_3mfx_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn export(s: &IrScene, path: &Path) -> ExportOutcome {
    reg().export(s, path, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn import(path: &Path) -> (IrScene, FidelityReport) {
    let o = reg().import(path, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"));
    (o.scene, o.report)
}

/// The package entries in archive order.
fn entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let bytes = std::fs::read(path).unwrap();
    let mut za = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..za.len())
        .map(|i| {
            let mut f = za.by_index(i).unwrap();
            let mut d = Vec::new();
            f.read_to_end(&mut d).unwrap();
            (f.name().unwrap().into_owned(), d)
        })
        .collect()
}

fn part(e: &[(String, Vec<u8>)], name: &str) -> String {
    String::from_utf8(e.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} missing")).1.clone()).unwrap()
}

struct Round {
    x: ExportOutcome,
    back: IrScene,
    rep: FidelityReport,
    parts: Vec<(String, Vec<u8>)>,
}

fn round(s: &IrScene, tag: &str) -> Round {
    let t = Tmp::new(tag);
    let p = t.path("out.3mf");
    let x = export(s, &p);
    let parts = entries(&p);
    let (back, rep) = import(&p);
    Round { x, back, rep, parts }
}

fn node(id: u32, name: &str, parent: Option<u32>, local: Trs, mesh: Option<u32>) -> IrNode {
    IrNode { id, name: name.into(), parent, local, mesh, skeleton: None, tags: vec![], visible: true }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-5 * a.abs().max(b.abs()).max(1.0)
}

fn world(s: &IrScene, i: usize) -> Mat4 {
    let n = &s.nodes[i];
    let l = n.local.to_mat4();
    match n.parent {
        Some(p) => mat4_mul(&world(s, s.nodes.iter().position(|x| x.id == p).unwrap()), &l),
        None => l,
    }
}

/// World-space triangles of every mesh node, as sorted corner lists.
fn world_tris(s: &IrScene) -> Vec<[[i64; 3]; 3]> {
    let mut out = Vec::new();
    for (i, n) in s.nodes.iter().enumerate() {
        let Some(m) = n.mesh else { continue };
        let w = world(s, i);
        let m = &s.meshes[m as usize];
        for t in m.indices.as_chunks::<3>().0 {
            let c = t.map(|v| mat4_transform_point(&w, m.positions[v as usize].map(f64::from)).map(|x| (x * 1e5).round() as i64));
            // Rotate so the smallest corner leads (winding kept).
            let k = (0..3).min_by_key(|&k| c[k]).unwrap();
            out.push([c[k], c[(k + 1) % 3], c[(k + 2) % 3]]);
        }
    }
    out.sort();
    out
}

/// Closed, outward-wound unit cube with flat normals (24 corners).
fn cube() -> IrMesh {
    let p = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0]];
    let faces: [([usize; 4], [f32; 3]); 6] = [
        ([0, 3, 2, 1], [0.0, 0.0, -1.0]),
        ([4, 5, 6, 7], [0.0, 0.0, 1.0]),
        ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
        ([2, 3, 7, 6], [0.0, 1.0, 0.0]),
        ([1, 2, 6, 5], [1.0, 0.0, 0.0]),
        ([0, 4, 7, 3], [-1.0, 0.0, 0.0]),
    ];
    let mut m = IrMesh { id: 0, name: "Cube".into(), ..Default::default() };
    for (f, n) in faces {
        let b = m.positions.len() as u32;
        for v in f {
            m.positions.push(p[v]);
            m.normals.push(n);
        }
        m.indices.extend([b, b + 1, b + 2, b, b + 2, b + 3]);
    }
    m.submeshes = vec![Submesh { start: 0, count: 36, material: None }];
    m
}

fn cube_scene() -> IrScene {
    IrScene {
        meshes: vec![cube()],
        nodes: vec![
            node(0, "Assembly", None, Trs { t: [0.5, 1.0, -2.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.7), s: [2.0, 2.0, 2.0] }, None),
            node(1, "Cube", Some(0), Trs { t: [0.25, 0.0, 0.0], r: quat_from_axis_angle([1.0, 0.0, 0.0], -0.3), s: [1.0, 0.5, 1.0] }, Some(0)),
        ],
        ..Default::default()
    }
}

#[test]
fn cube_hierarchy_units_and_axes_round_trip() {
    let s = cube_scene();
    let r = round(&s, "cube");
    let names: Vec<&str> = r.parts.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["[Content_Types].xml", "_rels/.rels", "3D/3dmodel.model"]);
    let rels = part(&r.parts, "_rels/.rels");
    assert!(
        rels.contains("<Relationship Target=\"/3D/3dmodel.model\" Id=\"rel0\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/>"),
        "{rels}"
    );
    let ct = part(&r.parts, "[Content_Types].xml");
    assert!(ct.contains("<Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>"), "{ct}");
    let model = part(&r.parts, "3D/3dmodel.model");
    assert!(model.contains("<model unit=\"millimeter\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">"), "{model}");
    assert!(model.contains("type=\"model\" name=\"Cube\""), "closed cube is a model object: {model}");
    // Millimetres, Z-up: IR (1, 1, 1) m is (1000, -1000, 1000).
    assert!(model.contains("<vertex x=\"1000\" y=\"-1000\" z=\"1000\"/>"), "{model}");
    assert_eq!(r.back.meshes.len(), 1);
    assert_eq!(r.back.meshes[0].positions.len(), 8, "24 corners welded to 8 vertices");
    assert_eq!(r.back.meshes[0].indices.len(), 36);
    assert_eq!(r.back.nodes.len(), 2);
    assert_eq!(r.back.nodes[0].name, "Assembly");
    assert_eq!(r.back.nodes[1].name, "Cube");
    assert_eq!(r.back.nodes[1].parent, Some(r.back.nodes[0].id));
    for (a, b) in s.nodes.iter().zip(&r.back.nodes) {
        let (la, lb) = (a.local.to_mat4(), b.local.to_mat4());
        assert!(la.iter().zip(lb).all(|(x, y)| close(*x, y)), "{la:?} {lb:?}");
    }
    assert_eq!(world_tris(&s), world_tris(&r.back), "same world-space triangles, same winding");
    for c in ["3MF_UNITS_WRITTEN", "3MF_AXES_CONVERTED", "3MF_NORMALS_DROPPED", "3MF_VERTICES_WELDED"] {
        assert!(has(&r.x.report, c), "{c}: {}", r.x.report.to_text());
    }
    assert!(entry(&r.x.report, "3MF_VERTICES_WELDED").message.starts_with("16 vertex(es)"));
    assert!(!has(&r.x.report, "3MF_NOT_MANIFOLD"));
    assert!(!has(&r.x.report, "3MF_NODE_NAMES_DROPPED"));
    assert!(has(&r.rep, "3MF_READ"));
}

#[test]
fn shared_meshes_split_nodes_and_unplaced_meshes() {
    let mut s = cube_scene();
    // The parent also carries the mesh (split), a second instance is renamed, a mesh has no node.
    s.nodes[0].mesh = Some(0);
    s.nodes.push(node(2, "Other", None, Trs { t: [3.0, 0.0, 0.0], ..Trs::IDENTITY }, Some(0)));
    s.nodes.push(node(3, "Empty", Some(0), Trs::IDENTITY, None));
    let mut lone = cube();
    lone.name = "Lone".into();
    s.meshes.push(lone);
    let r = round(&s, "shared");
    assert_eq!(r.back.meshes.len(), 2, "one object per mesh, shared by instances");
    assert_eq!(world_tris(&s).len() + 12, world_tris(&r.back).len(), "the unplaced mesh is added once");
    for c in ["3MF_MESH_NODES_SPLIT", "3MF_NODE_NAMES_DROPPED", "3MF_MESH_WITHOUT_NODE", "3MF_EMPTY_NODES_DROPPED"] {
        assert!(has(&r.x.report, c), "{c}: {}", r.x.report.to_text());
    }
    let model = part(&r.parts, "3D/3dmodel.model");
    assert_eq!(model.matches("<item ").count(), 3, "{model}");
    let mut want = world_tris(&s);
    let lone_tris = world_tris(&IrScene { meshes: vec![cube()], nodes: vec![node(0, "x", None, Trs::IDENTITY, Some(0))], ..Default::default() });
    want.extend(lone_tris);
    want.sort();
    assert_eq!(want, world_tris(&r.back));
}

/// Two-triangle quad (open: not manifold), material 0 textured on UV set 1
/// with a transform, material 1 plain.
fn textured_scene() -> IrScene {
    let png: Vec<u8> = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels".to_vec();
    let quad = IrMesh {
        id: 0,
        name: "Quad".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
        uvs: vec![vec![[0.0; 2]; 4], vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]],
        indices: vec![0, 1, 2, 2, 1, 3],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }, Submesh { start: 3, count: 3, material: Some(1) }],
        ..Default::default()
    };
    let mut tex = IrTextureRef { uv_set: 1, ..IrTextureRef::new(0) };
    tex.sampler.wrap_u = WrapMode::ClampToEdge;
    tex.sampler.wrap_v = WrapMode::MirroredRepeat;
    tex.transform = Some(IrUvTransform { offset: [0.5, 0.0], rotation: 0.0, scale: [0.5, 1.0] });
    IrScene {
        meshes: vec![quad],
        materials: vec![
            IrMaterial { name: "skin".into(), base_color: [1.0; 4], base_color_texture: Some(tex), roughness: 1.0, ..IrMaterial::default() },
            IrMaterial { name: "plain".into(), base_color: [0.2, 0.4, 0.6, 1.0], roughness: 1.0, ..IrMaterial::default() },
        ],
        images: vec![IrImage { name: "albedo.png".into(), mime_type: "image/png".into(), data: png, uri: None }],
        nodes: vec![node(0, "Quad", None, Trs::IDENTITY, Some(0))],
        ..Default::default()
    }
}

#[test]
fn textures_base_materials_and_package_parts() {
    let s = textured_scene();
    let r = round(&s, "tex");
    let names: Vec<&str> = r.parts.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["[Content_Types].xml", "_rels/.rels", "3D/3dmodel.model", "3D/_rels/3dmodel.model.rels", "3D/Textures/0_albedo.png"]);
    assert_eq!(r.parts[4].1, s.images[0].data);
    let mrels = part(&r.parts, "3D/_rels/3dmodel.model.rels");
    assert!(
        mrels.contains("Target=\"/3D/Textures/0_albedo.png\" Id=\"rel1\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dtexture\""),
        "{mrels}"
    );
    assert!(part(&r.parts, "[Content_Types].xml").contains("<Default Extension=\"png\" ContentType=\"image/png\"/>"));
    let model = part(&r.parts, "3D/3dmodel.model");
    assert!(model.contains("xmlns:m=\"http://schemas.microsoft.com/3dmanufacturing/material/2015/02\""), "{model}");
    assert!(
        model.contains("<basematerials id=\"1\">\n   <base name=\"skin\" displaycolor=\"#FFFFFFFF\"/>\n   <base name=\"plain\" displaycolor=\"#7CAACBFF\"/>"),
        "{model}"
    );
    assert!(
        model.contains(
            "<m:texture2d id=\"2\" path=\"/3D/Textures/0_albedo.png\" contenttype=\"image/png\" tilestyleu=\"clamp\" tilestylev=\"mirror\" filter=\"auto\"/>"
        ),
        "{model}"
    );
    assert!(model.contains("<m:texture2dgroup id=\"3\" texid=\"2\">"), "{model}");
    // u' = 0.5 u + 0.5, v flipped: corner (1, 0) -> (1, 1).
    assert!(model.contains("<m:tex2coord u=\"1\" v=\"1\"/>"), "{model}");
    assert!(model.contains("type=\"surface\" name=\"Quad\" pid=\"3\" pindex=\"0\""), "{model}");
    assert!(model.contains("<triangle v1=\"0\" v2=\"1\" v3=\"2\" pid=\"3\" p1=\"0\" p2=\"1\" p3=\"2\"/>"), "{model}");
    assert!(model.contains("<triangle v1=\"2\" v2=\"1\" v3=\"3\" pid=\"1\" p1=\"1\"/>"), "{model}");
    for c in ["3MF_TEXTURES_WRITTEN", "3MF_UV_TRANSFORM_BAKED", "3MF_MATERIALS_AS_BASE", "3MF_NOT_MANIFOLD", "3MF_UV_SETS_DROPPED"] {
        assert!(has(&r.x.report, c), "{c}: {}", r.x.report.to_text());
    }
    // Read back: the textured triangle keeps its (transformed) UVs and image.
    let m = &r.back.meshes[0];
    let tr = r.back.materials.iter().find_map(|mt| mt.base_color_texture.as_ref()).expect("texture read back");
    assert_eq!(r.back.images[tr.image as usize].data, s.images[0].data);
    assert_eq!(tr.sampler.wrap_u, WrapMode::ClampToEdge);
    assert_eq!(tr.sampler.wrap_v, WrapMode::MirroredRepeat);
    let sub = m.submeshes.iter().find(|sm| sm.material.is_some_and(|k| r.back.materials[k as usize].base_color_texture.is_some())).unwrap();
    let want = [[0.5f32, 0.0], [1.0, 0.0], [0.5, 1.0]];
    for (c, &v) in m.indices[sub.start as usize..(sub.start + sub.count) as usize].iter().enumerate() {
        assert_eq!(m.uvs[0][v as usize], want[c]);
    }
    // The plain material's base material is reported, not silently lost, on import.
    assert!(r.rep.entries.iter().any(|e| e.code == "3MF_MATERIALS_DROPPED"), "{}", r.rep.to_text());
}

#[test]
fn metadata_round_trips_and_unknown_names_are_reported() {
    let mut s = cube_scene();
    s.extensions.data.insert("3mf:metadata".into(), serde_json::json!({"Title": "Plate <1>", "Custom": "x"}));
    s.extensions.data.insert("vendor:thing".into(), serde_json::json!({"a": 1}));
    let r = round(&s, "meta");
    assert!(part(&r.parts, "3D/3dmodel.model").contains("<metadata name=\"Title\">Plate &lt;1&gt;</metadata>"));
    assert_eq!(r.back.extensions.data["3mf:metadata"], serde_json::json!({"Title": "Plate <1>"}));
    assert!(entry(&r.x.report, "3MF_METADATA_DROPPED").message.ends_with(": Custom"));
    assert!(entry(&r.x.report, "3MF_EXTENSIONS_DROPPED").message.starts_with("1 extension"));
    assert!(has(&r.x.report, "3MF_METADATA_WRITTEN"));
}

/// Skinned, morphing, animated strip: everything 3MF cannot carry.
fn rig_scene() -> IrScene {
    let tip = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
    let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
    let mesh = IrMesh {
        id: 0,
        name: "Strip".into(),
        positions: vec![[0.0, 0.0, 0.0], [0.2, 0.0, 0.0], [0.0, 1.0, 0.0], [0.2, 1.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 5],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 5],
        colors: vec![vec![[1.0; 4]; 5]],
        indices: vec![0, 1, 2, 2, 1, 3, 2, 4, 3, 0, 1, 9, 3, 1, 0, 0],
        submeshes: vec![Submesh { start: 0, count: 12, material: Some(0) }],
        blend_shapes: vec![IrBlendShape { name: "Bend".into(), position_deltas: vec![[0.1, 0.0, 0.0]; 5], normal_deltas: None, default_weight: 0.0 }],
        skin: Some(IrSkinBinding {
            skeleton: 0,
            influences_per_vertex: vec![one(0), one(0), one(1), one(1), one(1)],
            inverse_bind_matrices: vec![bw_math::IDENTITY, bw_math::mat4_inverse(&tip.to_mat4()).unwrap()],
        }),
        ..Default::default()
    };
    IrScene {
        meshes: vec![mesh],
        materials: vec![IrMaterial { name: "m\u{7}".into(), metallic: 0.5, roughness: 0.25, ..IrMaterial::default() }],
        skeletons: vec![IrSkeleton {
            id: 0,
            name: "Armature".into(),
            bones: vec![IrBone::new(0, -1, "Hip", Trs::IDENTITY, 1.0), IrBone::new(1, 0, "Tip", tip, 1.0)],
            root_count: 1,
        }],
        nodes: vec![node(0, "Strip", None, Trs::IDENTITY, Some(0)), node(1, "Locator", None, Trs::IDENTITY, None)],
        animations: vec![IrAnimationClip {
            name: "Wave".into(),
            channels: vec![IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 0, bone_id: 1 },
                path: AnimPath::Translation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 1.0],
                values: vec![0.0, 1.0, 0.0, 0.0, 2.0, 0.0],
            }],
        }],
        ..Default::default()
    }
}

#[test]
fn losses_are_reported_with_counts() {
    let s = rig_scene();
    let r = round(&s, "rig");
    let x = &r.x.report;
    for (c, start) in [
        ("3MF_SKELETONS_DROPPED", "1 skeleton(s) with 2 bone(s)"),
        ("3MF_ANIMATIONS_DROPPED", "1 animation clip(s) with 1 channel(s)"),
        ("3MF_SKINS_DROPPED", "skin weights of 1 mesh(es)"),
        ("3MF_MORPHS_DROPPED", "1 morph target(s)"),
        ("3MF_NORMALS_DROPPED", "normals of 1 mesh(es)"),
        ("3MF_TANGENTS_DROPPED", "tangents of 1 mesh(es)"),
        ("3MF_COLORS_DROPPED", "vertex colours of 1 mesh(es)"),
        ("3MF_TRAILING_INDICES", "1 trailing"),
        ("3MF_BAD_TRIANGLES", "1 triangle(s)"),
        ("3MF_DEGENERATE_TRIANGLES", "1 triangle(s)"),
        ("3MF_VERTICES_WELDED", "1 vertex(es)"),
        ("3MF_EMPTY_NODES_DROPPED", "1 node(s)"),
        ("3MF_NAMES_SANITIZED", "1 name(s)"),
        ("3MF_DEFAULT_MATERIAL_ADDED", "a base material"),
    ] {
        assert!(entry(x, c).message.starts_with(start), "{c}: {}", entry(x, c).message);
    }
    assert!(entry(x, "3MF_MATERIALS_AS_BASE").message.ends_with("not written: metallic, roughness"), "{}", x.to_text());
    // The welded duplicate makes triangle 2 (2, 4, 3) the same as (2, 2, 3): dropped;
    // the last triangle has no material and gets the default base.
    assert_eq!(r.back.meshes[0].indices.len(), 9);
    assert!(r.back.skeletons.is_empty() && r.back.animations.is_empty());
    let model = part(&r.parts, "3D/3dmodel.model");
    assert!(model.contains("<base name=\"m_\""), "{model}");
    assert!(model.contains("<base name=\"default\" displaycolor=\"#E7E7E7FF\"/>"), "{model}");
}

#[test]
fn export_is_byte_identical_and_reports_each_issue_once() {
    let s = textured_scene();
    let (a, b) = (Tmp::new("det_a"), Tmp::new("det_b"));
    let xa = export(&s, &a.path("x.3mf"));
    let xb = export(&s, &b.path("x.3mf"));
    assert_eq!(std::fs::read(a.path("x.3mf")).unwrap(), std::fs::read(b.path("x.3mf")).unwrap());
    assert_eq!(xa.report.to_text(), xb.report.to_text());
    let codes: Vec<&str> = xa.report.entries.iter().filter(|e| e.code.starts_with("3MF_")).map(|e| e.code.as_str()).collect();
    let unique: std::collections::BTreeSet<&str> = codes.iter().copied().collect();
    assert_eq!(codes.len(), unique.len(), "{}", xa.report.to_text());
}

#[test]
fn a_scene_without_triangles_is_refused() {
    let s = IrScene { nodes: vec![node(0, "Empty", None, Trs::IDENTITY, None)], ..Default::default() };
    let t = Tmp::new("empty");
    let p = t.path("x.3mf");
    match reg().export(&s, &p, OpOptions::default()) {
        // Pre-flight (validate) already sees the error and blocks the export.
        Err(HostError::ExportBlocked { report } | HostError::Plugin { report, .. }) => assert!(has(&report, "3MF_NO_GEOMETRY"), "{}", report.to_text()),
        other => panic!("expected a refused export, got {other:?}"),
    }
    assert!(!p.exists());
}

#[test]
fn non_finite_values_are_replaced_and_reported() {
    let mut s = cube_scene();
    s.meshes[0].positions[0] = [f32::NAN, 0.0, 0.0];
    s.nodes[1].local.t[0] = f64::INFINITY;
    let t = Tmp::new("nan");
    let x = export(&s, &t.path("x.3mf"));
    assert!(entry(&x.report, "3MF_NON_FINITE_VALUES").message.starts_with("2 non-finite"), "{}", x.report.to_text());
    let model = part(&entries(&t.path("x.3mf")), "3D/3dmodel.model");
    assert!(!model.contains("NaN") && !model.contains("inf"), "{model}");
}
