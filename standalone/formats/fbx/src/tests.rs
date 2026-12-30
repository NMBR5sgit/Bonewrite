//! fmt_fbx tests through the real plugin host (capability gate, IR
//! validation): IR → FBX → IR round trips over every glTF fixture, writer
//! structure and determinism, hand-written ASCII FBX files that exercise the
//! space conversion and skin mapping, and malformed input.

use super::*;
use crate::binary;
use bw_ir::{IrMesh, IrScene};
use bw_math::{Mat4, Trs, mat4_inverse, mat4_mul, mat4_transform_point};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::path::{Path, PathBuf};

pub(crate) fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r
}

pub(crate) fn import(p: &Path) -> ImportOutcome {
    reg().import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

pub(crate) fn codes(r: &bw_core::FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

pub(crate) struct Tmp(PathBuf);
impl Tmp {
    pub(crate) fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_fbx_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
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
        .filter(|p| p.extension().is_some_and(|e| e == "glb") && !p.to_string_lossy().contains("malformed"))
        .collect();
    v.sort();
    assert!(v.len() >= 10, "fixture set incomplete: {v:?}");
    v
}

pub(crate) fn export_fbx(scene: &IrScene, out: &Path) -> bw_core::FidelityReport {
    reg().export(scene, out, OpOptions::default()).unwrap_or_else(|e| panic!("export {}: {e:?}", out.display())).report
}

// ------------------------------------------------------------------ comparison

fn mdiff(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}
fn tdiff(a: &Trs, b: &Trs) -> f64 {
    mdiff(&a.to_mat4(), &b.to_mat4())
}
fn close3(a: &[[f32; 3]], b: &[[f32; 3]], tol: f32) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.iter().zip(y).all(|(p, q)| (p - q).abs() <= tol * (1.0 + p.abs())))
}
fn close_n<const N: usize>(a: &[[f32; N]], b: &[[f32; N]], tol: f32) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.iter().zip(y).all(|(p, q)| (p - q).abs() <= tol * (1.0 + p.abs())))
}

fn sorted_influences(m: &IrMesh) -> Vec<Vec<(u32, f32)>> {
    let Some(s) = &m.skin else { return vec![] };
    s.influences_per_vertex
        .iter()
        .map(|v| {
            let mut x: Vec<(u32, f32)> = v.iter().filter(|i| i.weight > 0.0).map(|i| (i.bone_index, i.weight)).collect();
            x.sort_by_key(|i| i.0);
            x
        })
        .collect()
}

/// Everything the FBX mapping promises to keep (ADR-0016).
fn assert_equivalent(a: &IrScene, b: &IrScene, ctx: &str) {
    assert_eq!(a.materials.len(), b.materials.len(), "{ctx}: materials");
    for (x, y) in a.materials.iter().zip(&b.materials) {
        assert_eq!(x.name, y.name, "{ctx}");
        assert!(close_n(&[x.base_color], &[y.base_color], 1e-6), "{ctx}: material {} color {:?} vs {:?}", x.name, x.base_color, y.base_color);
        assert!((x.metallic - y.metallic).abs() < 1e-6 && (x.roughness - y.roughness).abs() < 1e-6, "{ctx}: material {}", x.name);
    }

    assert_eq!(a.skeletons.len(), b.skeletons.len(), "{ctx}: skeletons");
    for (x, y) in a.skeletons.iter().zip(&b.skeletons) {
        assert_eq!(x.name, y.name, "{ctx}");
        assert_eq!(x.bones.len(), y.bones.len(), "{ctx}: bones of {}", x.name);
        for (p, q) in x.bones.iter().zip(&y.bones) {
            let c = format!("{ctx}: bone {}", p.name);
            assert_eq!((p.id, p.parent_index, &p.name), (q.id, q.parent_index, &q.name), "{c}");
            assert!(tdiff(&p.rest_local, &q.rest_local) < 1e-6, "{c}: rest {:?} vs {:?}", p.rest_local, q.rest_local);
            assert!(tdiff(&p.bind_local, &q.bind_local) < 1e-5, "{c}: bind {:?} vs {:?}", p.bind_local, q.bind_local);
            assert!((p.length - q.length).abs() < 1e-9 && (p.roll - q.roll).abs() < 1e-9, "{c}: length/roll");
            assert_eq!((p.deform, p.role), (q.deform, q.role), "{c}");
        }
    }

    assert_eq!(a.meshes.len(), b.meshes.len(), "{ctx}: meshes");
    for (x, y) in a.meshes.iter().zip(&b.meshes) {
        let c = format!("{ctx}: mesh {}", x.name);
        assert_eq!(x.name, y.name, "{c}");
        assert_eq!(x.indices, y.indices, "{c}: indices");
        assert!(close3(&x.positions, &y.positions, 1e-6), "{c}: positions");
        assert!(close3(&x.normals, &y.normals, 1e-6), "{c}: normals {} vs {}", x.normals.len(), y.normals.len());
        assert_eq!(x.uvs.len(), y.uvs.len(), "{c}: uv sets");
        for (u, v) in x.uvs.iter().zip(&y.uvs) {
            assert!(close_n(u, v, 1e-6), "{c}: uvs");
        }
        assert_eq!(x.colors.len(), y.colors.len(), "{c}: color sets");
        for (u, v) in x.colors.iter().zip(&y.colors) {
            assert!(close_n(u, v, 1e-6), "{c}: colors");
        }
        assert_eq!(x.tangents.len(), y.tangents.len(), "{c}: tangents");
        for (t, u) in x.tangents.iter().zip(&y.tangents) {
            assert!(t[..3].iter().zip(u).all(|(p, q)| (p - q).abs() < 1e-6) && t[3].signum() == u[3].signum(), "{c}: tangent {t:?} vs {u:?}");
        }
        if x.submeshes.iter().any(|s| s.material.is_some()) {
            assert_eq!(x.submeshes, y.submeshes, "{c}: submeshes");
        }
        assert_eq!(x.blend_shapes.len(), y.blend_shapes.len(), "{c}: morphs");
        for (p, q) in x.blend_shapes.iter().zip(&y.blend_shapes) {
            assert_eq!(p.name, q.name, "{c}");
            assert!(close3(&p.position_deltas, &q.position_deltas, 1e-6), "{c}: morph {} deltas", p.name);
            assert_eq!(p.normal_deltas.is_some(), q.normal_deltas.is_some(), "{c}: morph {} normals", p.name);
            if let (Some(n), Some(m)) = (&p.normal_deltas, &q.normal_deltas) {
                assert!(close3(n, m, 1e-6), "{c}: morph {} normal deltas", p.name);
            }
            assert!((p.default_weight - q.default_weight).abs() < 1e-6, "{c}: morph {} weight", p.name);
        }
        assert_eq!(x.skin.is_some(), y.skin.is_some(), "{c}: skin");
        if let (Some(s), Some(t)) = (&x.skin, &y.skin) {
            let (wa, wb) = (sorted_influences(x), sorted_influences(y));
            assert_eq!(wa.len(), wb.len(), "{c}");
            for (v, (p, q)) in wa.iter().zip(&wb).enumerate() {
                assert!(p.len() == q.len() && p.iter().zip(q).all(|(i, j)| i.0 == j.0 && (i.1 - j.1).abs() < 1e-6), "{c}: vertex {v} weights {p:?} vs {q:?}");
            }
            assert_eq!(s.inverse_bind_matrices.len(), t.inverse_bind_matrices.len(), "{c}");
            for (b, (p, q)) in s.inverse_bind_matrices.iter().zip(&t.inverse_bind_matrices).enumerate() {
                assert!(mdiff(p, q) < 1e-5, "{c}: IBM {b} {p:?} vs {q:?}");
            }
            let si = a.skeletons.iter().position(|k| k.id == s.skeleton);
            let ti = b.skeletons.iter().position(|k| k.id == t.skeleton);
            assert_eq!(si, ti, "{c}: skin skeleton");
        }
    }

    assert_eq!(a.nodes.len(), b.nodes.len(), "{ctx}: nodes");
    let pos = |s: &IrScene, id: Option<bw_ir::NodeId>| id.and_then(|i| s.nodes.iter().position(|n| n.id == i));
    for (x, y) in a.nodes.iter().zip(&b.nodes) {
        let c = format!("{ctx}: node {}", x.name);
        assert_eq!(x.name, y.name, "{c}");
        assert_eq!(pos(a, x.parent), pos(b, y.parent), "{c}: parent");
        assert!(tdiff(&x.local, &y.local) < 1e-6, "{c}: local {:?} vs {:?}", x.local, y.local);
        let mi = |s: &IrScene, m: Option<bw_ir::MeshId>| m.and_then(|m| s.meshes.iter().position(|k| k.id == m));
        let ki = |s: &IrScene, k: Option<bw_ir::SkeletonId>| k.and_then(|k| s.skeletons.iter().position(|q| q.id == k));
        assert_eq!(mi(a, x.mesh), mi(b, y.mesh), "{c}: mesh");
        // FBX stores no skeleton reference on nodes: it is the skinned mesh's skeleton.
        let want = ki(a, x.skeleton).filter(|_| x.mesh.and_then(|m| a.meshes.iter().find(|k| k.id == m)).is_some_and(|m| m.skin.is_some()));
        assert_eq!(want, ki(b, y.skeleton), "{c}: skeleton");
    }
}

/// Record names, property kinds, strings, integers and array lengths; floats
/// are left out.
fn shape(nodes: &[binary::Node]) -> Vec<String> {
    let mut out = Vec::new();
    for n in nodes {
        let props: Vec<String> = n
            .props
            .iter()
            .map(|p| match p {
                binary::Prop::F32(_) | binary::Prop::F64(_) => "f".into(),
                binary::Prop::F32s(v) => format!("f[{}]", v.len()),
                binary::Prop::F64s(v) => format!("f[{}]", v.len()),
                other => format!("{other:?}"),
            })
            .collect();
        out.push(format!("{}({})", n.name, props.join(",")));
        out.extend(shape(&n.children).into_iter().map(|c| format!("  {c}")));
    }
    out
}

fn first_difference(a: &[binary::Node], b: &[binary::Node], path: &str) -> String {
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let here = format!("{path}/{}[{i}]", x.name);
        // Debug text distinguishes -0.0 from 0.0, `==` does not.
        if x.name != y.name || format!("{:?}", x.props) != format!("{:?}", y.props) {
            return format!("{here}: {:?} vs {} {:?}", x.props, y.name, y.props);
        }
        if format!("{:?}", x.children) != format!("{:?}", y.children) {
            return first_difference(&x.children, &y.children, &here);
        }
    }
    format!("{path}: {} vs {} children", a.len(), b.len())
}

/// glTF fixtures whose node layout FBX represents directly (skinned meshes
/// on identity roots, skeletons referenced only by their skinned meshes).
fn fbx_shaped(s: &IrScene) -> bool {
    s.nodes.iter().all(|n| {
        let skinned = n.mesh.and_then(|m| s.meshes.iter().find(|k| k.id == m)).is_some_and(|m| m.skin.is_some());
        n.skeleton.is_none() || skinned
    })
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_recognises_binary_and_ascii_fbx() {
    assert_eq!(sniff(b"Kaydara FBX Binary  \x00\x1a\x00"), 100);
    assert_eq!(sniff(b"; FBX 7.4.0 project file\n"), 90);
    assert_eq!(sniff(b"\xEF\xBB\xBF\n  FBXHeaderExtension:  {"), 70);
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 0);
    assert_eq!(sniff(b"{\"asset\":{}}"), 0);
    assert_eq!(sniff(b""), 0);
}

#[test]
fn euler_matches_fbx_xyz_order() {
    let ax = |v: [f64; 3], a: f64| bw_math::quat_from_axis_angle(v, a.to_radians());
    for (x, y, z) in [(10.0, 20.0, 30.0), (-170.0, 45.0, 5.0), (0.0, 90.0, 0.0), (33.0, -90.0, 12.0), (0.0, 0.0, 0.0)] {
        // eEulerXYZ: X applied first → R = Rz · Ry · Rx.
        let q = bw_math::quat_mul(ax([0.0, 0.0, 1.0], z), bw_math::quat_mul(ax([0.0, 1.0, 0.0], y), ax([1.0, 0.0, 0.0], x)));
        let e = write::euler_xyz_deg(q);
        let back = bw_math::quat_mul(ax([0.0, 0.0, 1.0], e[2]), bw_math::quat_mul(ax([0.0, 1.0, 0.0], e[1]), ax([1.0, 0.0, 0.0], e[0])));
        let m = |q| Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
        assert!(mdiff(&m(q), &m(back)) < 1e-9, "({x},{y},{z}) → {e:?}");
    }
}

// ------------------------------------------------------------------ round trips

#[test]
fn every_gltf_fixture_round_trips_through_fbx() {
    let tmp = Tmp::new("rt");
    let mut exact = 0;
    for path in glb_fixtures() {
        let src = import(&path);
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let out = tmp.path(&format!("{name}.fbx"));
        let xr = export_fbx(&src.scene, &out);
        let ctx = format!("{}\nexport:\n{}", path.display(), xr.to_text());
        assert!(!xr.has_errors(), "{ctx}");
        let back = import(&out);
        let ctx = format!("{ctx}\nimport:\n{}", back.report.to_text());
        assert!(!back.report.has_errors(), "{ctx}");
        assert_eq!(back.plugin_id, PLUGIN_ID);
        assert_eq!(back.scene.source_metadata.format.as_deref(), Some("fbx"));
        assert!(!codes(&back.report).contains(&"FBX_SPACE_CONVERTED"), "{ctx}: our files are canonical");
        assert!(!codes(&back.report).contains(&"BONE_LENGTH_DERIVED"), "{ctx}: lengths travel as user properties");
        if fbx_shaped(&src.scene) {
            assert_equivalent(&src.scene, &back.scene, &ctx);
            exact += 1;
        }

        // A second trip changes nothing beyond float noise (Euler angles and
        // matrix products are not bit-exact, so bytes may differ).
        let again = tmp.path(&format!("{name}.2.fbx"));
        export_fbx(&back.scene, &again);
        let (t1, t2) = (binary::decode(&std::fs::read(&out).unwrap()).unwrap(), binary::decode(&std::fs::read(&again).unwrap()).unwrap());
        assert_eq!(shape(&t1), shape(&t2), "{ctx}\nsecond trip changed the file structure: {}", first_difference(&t1, &t2, ""));
        let third = import(&again);
        assert_equivalent(&back.scene, &third.scene, &format!("{ctx}\nsecond trip"));
    }
    assert!(exact >= 8, "only {exact} fixtures compared exactly");
}

#[test]
fn export_is_deterministic_and_structurally_valid() {
    let tmp = Tmp::new("det");
    let src = import(&fixtures().join("skinned_blend6.glb"));
    let (a, b) = (tmp.path("a.fbx"), tmp.path("b.fbx"));
    export_fbx(&src.scene, &a);
    export_fbx(&src.scene, &b);
    let bytes = std::fs::read(&a).unwrap();
    assert_eq!(bytes, std::fs::read(&b).unwrap(), "byte-identical output");

    let top = binary::decode(&bytes).unwrap();
    let names: Vec<&str> = top.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(
        names,
        ["FBXHeaderExtension", "FileId", "CreationTime", "Creator", "GlobalSettings", "Documents", "References", "Definitions", "Objects", "Connections", "Takes"]
    );
    let gs = top[4].child("Properties70").unwrap();
    let setting = |k: &str| gs.children.iter().find(|p| p.props[0].as_str() == Some(k)).and_then(|p| p.props[4].as_f64());
    assert_eq!(setting("UpAxis"), Some(1.0));
    assert_eq!(setting("FrontAxis"), Some(2.0));
    assert_eq!(setting("CoordAxis"), Some(0.0));
    assert_eq!(setting("UnitScaleFactor"), Some(100.0));
    assert!(top[3].props[0].as_str().unwrap().starts_with(CREATOR_PREFIX));

    let objects = &top[8];
    let class = |n: &binary::Node| n.props.get(2).and_then(|p| p.as_str()).map(str::to_string);
    let bones: usize = src.scene.skeletons.iter().map(|s| s.bones.len()).sum();
    assert_eq!(objects.children_named("Model").filter(|m| class(m).as_deref() == Some("LimbNode")).count(), bones);
    assert_eq!(objects.children_named("Geometry").filter(|m| class(m).as_deref() == Some("Mesh")).count(), src.scene.meshes.len());
    let skins = src.scene.meshes.iter().filter(|m| m.skin.is_some()).count();
    assert_eq!(objects.children_named("Deformer").filter(|m| class(m).as_deref() == Some("Skin")).count(), skins);
    assert_eq!(objects.children_named("Pose").count(), usize::from(skins > 0));
    // Every connection names objects that exist (or the root, 0).
    let mut ids: std::collections::HashSet<i64> = objects.children.iter().filter_map(|o| o.props.first().and_then(|p| p.as_i64())).collect();
    ids.insert(0);
    for c in &top[9].children {
        assert!(ids.contains(&c.props[1].as_i64().unwrap()) && ids.contains(&c.props[2].as_i64().unwrap()), "{c:?}");
    }
}

#[test]
fn validate_reports_what_fbx_cannot_carry() {
    let tmp = Tmp::new("val");
    let mut scene = import(&fixtures().join("chain_3bone.glb")).scene;
    scene.extensions.data.insert("custom:thing".into(), serde_json::json!({"a": 1}));
    let r = export_fbx(&scene, &tmp.path("x.fbx"));
    assert!(codes(&r).contains(&"FBX_EXTENSIONS_DROPPED"), "{}", r.to_text());

    // A mesh no node references still gets written.
    let mut scene = import(&fixtures().join("chain_3bone.glb")).scene;
    scene.nodes.retain(|n| n.mesh.is_none());
    let meshes = scene.meshes.len();
    let out = tmp.path("unplaced.fbx");
    let r = export_fbx(&scene, &out);
    assert!(codes(&r).contains(&"FBX_UNPLACED_MESH"), "{}", r.to_text());
    assert_eq!(import(&out).scene.meshes.len(), meshes);
}

#[test]
fn kept_properties_are_written_back_and_reread() {
    use serde_json::json;
    let tmp = Tmp::new("props");
    let mut scene = import(&fixtures().join("chain_3bone.glb")).scene;
    scene.extensions.data.clear();
    let props = json!({
        "Tag": { "type": "string", "value": "hero", "user": true },
        "Weight": { "type": "number", "value": 2.5, "user": true },
        "Count": { "type": "int", "value": 7, "user": true },
        "Big": { "type": "int", "value": 9_000_000_000i64, "user": true },
        "On": { "type": "bool", "value": true, "user": true },
        "Dir": { "type": "vector", "value": [1.0, 2.0, 3.0], "user": true },
        "Tint": { "type": "color", "value": [0.25, 0.5, 1.0], "user": true },
        "Glow": { "type": "color_alpha", "value": [0.1, 0.2, 0.3, 0.4], "user": true },
    });
    let node = scene.nodes[0].name.clone();
    let bone = scene.skeletons[0].bones[1].id;
    scene.extensions.data.insert("fbx:node:0:props".into(), props.clone());
    scene.extensions.data.insert(format!("fbx:bone:0:{bone}:props"), props.clone());
    // EmissiveColor is a mapped material field now (the emissive factor); use an unmapped property.
    let emissive = json!({ "SpecularColor": { "type": "color", "value": [1.0, 0.5, 0.0], "user": false } });
    let has_material = !scene.materials.is_empty();
    if has_material {
        scene.extensions.data.insert("fbx:material:0:props".into(), emissive.clone());
    }
    // Entries for elements that do not exist, or malformed ones, are reported.
    scene.extensions.data.insert("fbx:node:999:props".into(), props.clone());
    scene.extensions.data.insert("fbx:node:1:props".into(), json!({ "Bad": { "type": "vector", "value": [1.0] } }));
    let out = tmp.path("props.fbx");
    let r = export_fbx(&scene, &out);
    let dropped = r.entries.iter().find(|e| e.code == "FBX_EXTENSIONS_DROPPED").unwrap_or_else(|| panic!("{}", r.to_text()));
    assert!(dropped.message.starts_with("1 "), "{}", r.to_text());
    assert!(codes(&r).contains(&"FBX_PROPERTIES_INVALID"), "{}", r.to_text());

    let back = import(&out);
    assert!(codes(&back.report).contains(&"FBX_PROPERTIES_KEPT"), "{}", back.report.to_text());
    let bag = &back.scene.extensions.data;
    let ni = back.scene.nodes.iter().position(|n| n.name == node).unwrap();
    assert_eq!(bag[&format!("fbx:node:{ni}:props")], props, "{bag:?}");
    assert_eq!(bag[&format!("fbx:bone:0:{bone}:props")], props);
    if has_material {
        assert_eq!(bag["fbx:material:0:props"], emissive);
    }
    // A Bonewrite-written file re-exports with nothing dropped.
    let r = export_fbx(&back.scene, &tmp.path("again.fbx"));
    assert!(!codes(&r).contains(&"FBX_EXTENSIONS_DROPPED"), "{}", r.to_text());
}

// ------------------------------------------------------------------ foreign files

/// Blender-style Z-up centimetre file: a quad skinned to a two-bone chain.
const ZUP_CM_SKINNED: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension:  {
	FBXHeaderVersion: 1003
	FBXVersion: 7400
}
GlobalSettings:  {
	Version: 1000
	Properties70:  {
		P: "UpAxis", "int", "Integer", "",2
		P: "UpAxisSign", "int", "Integer", "",1
		P: "FrontAxis", "int", "Integer", "",1
		P: "FrontAxisSign", "int", "Integer", "",-1
		P: "CoordAxis", "int", "Integer", "",0
		P: "CoordAxisSign", "int", "Integer", "",1
		P: "UnitScaleFactor", "double", "Number", "",1
	}
}
Objects:  {
	Geometry: 100, "Geometry::Quad", "Mesh" {
		Vertices: *12 {
			a: 0,0,0,100,0,0,100,0,100,0,0,100
		}
		PolygonVertexIndex: *4 {
			a: 0,1,2,-4
		}
		GeometryVersion: 124
		LayerElementUV: 0 {
			Version: 101
			Name: "UVMap"
			MappingInformationType: "ByPolygonVertex"
			ReferenceInformationType: "IndexToDirect"
			UV: *8 {
				a: 0,0,1,0,1,1,0,1
			}
			UVIndex: *4 {
				a: 0,1,2,3
			}
		}
		Layer: 0 {
			Version: 100
			LayerElement:  {
				Type: "LayerElementUV"
				TypedIndex: 0
			}
		}
	}
	Model: 200, "Model::Quad", "Mesh" {
		Version: 232
	}
	NodeAttribute: 500, "NodeAttribute::Root", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	NodeAttribute: 501, "NodeAttribute::Tip", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	Model: 400, "Model::Root", "LimbNode" {
		Version: 232
	}
	Model: 401, "Model::Tip", "LimbNode" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,0,100
		}
	}
	Deformer: 300, "Deformer::Skin", "Skin" {
		Version: 101
	}
	Deformer: 301, "SubDeformer::Root", "Cluster" {
		Version: 100
		Indexes: *2 {
			a: 0,1
		}
		Weights: *2 {
			a: 1,1
		}
		Transform: *16 {
			a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1
		}
		TransformLink: *16 {
			a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1
		}
	}
	Deformer: 302, "SubDeformer::Tip", "Cluster" {
		Version: 100
		Indexes: *2 {
			a: 2,3
		}
		Weights: *2 {
			a: 1,1
		}
		Transform: *16 {
			a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,-100,1
		}
		TransformLink: *16 {
			a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,100,1
		}
	}
}
Connections:  {
	C: "OO",100,200
	C: "OO",200,0
	C: "OO",500,400
	C: "OO",501,401
	C: "OO",400,0
	C: "OO",401,400
	C: "OO",300,100
	C: "OO",301,300
	C: "OO",302,300
	C: "OO",400,301
	C: "OO",401,302
}
"#;

fn bone_worlds(s: &bw_ir::IrSkeleton) -> Vec<Mat4> {
    let mut w: Vec<Mat4> = Vec::new();
    for b in &s.bones {
        let l = b.rest_local.to_mat4();
        w.push(match usize::try_from(b.parent_index).ok() {
            Some(p) => mat4_mul(&w[p], &l),
            None => l,
        });
    }
    w
}

#[test]
fn zup_centimetre_skinned_file_converts_to_canonical_space() {
    let tmp = Tmp::new("zup");
    let p = tmp.write("zup.fbx", ZUP_CM_SKINNED);
    let out = import(&p);
    let ctx = out.report.to_text();
    assert!(!out.report.has_errors(), "{ctx}");
    let c = codes(&out.report);
    for code in ["FBX_SPACE_CONVERTED", "FBX_TRIANGULATED", "FBX_UV_FLIPPED", "BONE_LENGTH_DERIVED"] {
        assert!(c.contains(&code), "{code} missing:\n{ctx}");
    }
    let s = &out.scene;
    assert_eq!(s.source_metadata.source_up_axis, Some(bw_math::UpAxis::Z));
    assert!((s.source_metadata.source_unit_scale_meters.unwrap() - 0.01).abs() < 1e-12);
    assert_eq!(s.extensions.data["fbx:source"]["up_axis"], "z");

    assert_eq!(s.meshes.len(), 1);
    let m = &s.meshes[0];
    assert_eq!(m.positions.len(), 4);
    assert_eq!(m.indices.len(), 6);
    let want = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
    assert!(close3(&m.positions, &want, 1e-6), "{:?}", m.positions);
    // UV origin flipped to top-left.
    assert!(close_n(&m.uvs[0], &[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]], 1e-6), "{:?}", m.uvs[0]);

    assert_eq!(s.skeletons.len(), 1);
    let sk = &s.skeletons[0];
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["Root", "Tip"]);
    assert_eq!(sk.bones[1].parent_index, 0);
    // ufbx folds the axis change into the root bone; worlds are canonical.
    let tip = bone_worlds(sk)[1];
    assert!(bw_math::length(bw_math::sub([tip[12], tip[13], tip[14]], [0.0, 1.0, 0.0])) < 1e-9, "{tip:?}");
    assert!((sk.bones[0].length - 1.0).abs() < 1e-9 && (sk.bones[1].length - 1.0).abs() < 1e-9);
    assert!(sk.bones.iter().all(|b| b.deform));

    // At rest (= bind) the skin places the mesh at its rig node (an identity
    // root): IBMs are absolute (ibm = inv(bind_world)), so w[b] · ibm[b] = I.
    let skin = m.skin.as_ref().unwrap();
    let w = bone_worlds(sk);
    for (v, p) in m.positions.iter().enumerate() {
        let p = p.map(f64::from);
        let want = p;
        let mut acc = [0.0; 3];
        for i in &skin.influences_per_vertex[v] {
            let q = mat4_transform_point(&mat4_mul(&w[i.bone_index as usize], &skin.inverse_bind_matrices[i.bone_index as usize]), p);
            acc = bw_math::add(acc, bw_math::scale(q, f64::from(i.weight)));
        }
        assert!(acc.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "vertex {v}: {acc:?} vs {want:?}");
    }
    assert_eq!(skin.influences_per_vertex[2], vec![bw_ir::Influence { bone_index: 1, weight: 1.0 }]);

    // The skinned mesh node is an identity root carrying mesh and skeleton.
    let n = s.nodes.iter().find(|n| n.mesh.is_some()).unwrap();
    assert!(n.parent.is_none() && n.skeleton == Some(sk.id) && tdiff(&n.local, &Trs::IDENTITY) < 1e-12);

    // And it survives a trip through our writer unchanged.
    let back = tmp.path("back.fbx");
    export_fbx(s, &back);
    assert_equivalent(s, &import(&back).scene, "zup re-export");
}

#[test]
fn static_hierarchy_and_node_under_bone() {
    let text = r#"; FBX 7.4.0 project file
FBXHeaderExtension:  {
	FBXHeaderVersion: 1003
	FBXVersion: 7400
}
GlobalSettings:  {
	Version: 1000
	Properties70:  {
		P: "UpAxis", "int", "Integer", "",1
		P: "UpAxisSign", "int", "Integer", "",1
		P: "FrontAxis", "int", "Integer", "",2
		P: "FrontAxisSign", "int", "Integer", "",1
		P: "CoordAxis", "int", "Integer", "",0
		P: "CoordAxisSign", "int", "Integer", "",1
		P: "UnitScaleFactor", "double", "Number", "",100
	}
}
Objects:  {
	NodeAttribute: 10, "NodeAttribute::B", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	Model: 1, "Model::Group", "Null" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",1,2,3
		}
	}
	Model: 2, "Model::Child", "Null" {
		Version: 232
		Properties70:  {
			P: "Lcl Rotation", "Lcl Rotation", "", "A",0,90,0
		}
	}
	Model: 3, "Model::B", "LimbNode" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,5,0
		}
	}
	Model: 4, "Model::Prop", "Null" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,1,0
		}
	}
}
Connections:  {
	C: "OO",1,0
	C: "OO",2,1
	C: "OO",10,3
	C: "OO",3,0
	C: "OO",4,3
}
"#;
    let tmp = Tmp::new("static");
    let out = import(&tmp.write("s.fbx", text));
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    assert!(codes(&out.report).contains(&"FBX_NODE_UNDER_BONE"), "{}", out.report.to_text());
    let s = &out.scene;
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Group", "Child", "Prop"]);
    assert_eq!(s.nodes[1].parent, Some(s.nodes[0].id));
    assert!(tdiff(&s.nodes[0].local, &Trs { t: [1.0, 2.0, 3.0], ..Trs::IDENTITY }) < 1e-9);
    let q = bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    assert!(tdiff(&s.nodes[1].local, &Trs { r: q, ..Trs::IDENTITY }) < 1e-9, "{:?}", s.nodes[1].local);
    // Re-rooted under the scene with the bone's world baked in.
    assert!(s.nodes[2].parent.is_none());
    assert!(tdiff(&s.nodes[2].local, &Trs { t: [0.0, 6.0, 0.0], ..Trs::IDENTITY }) < 1e-9);
    assert_eq!(s.skeletons.len(), 1);
    assert!(!s.skeletons[0].bones[0].deform, "no cluster drives it");
    // Canonical file: no conversion report.
    assert!(!codes(&out.report).contains(&"FBX_SPACE_CONVERTED"));
}

// ------------------------------------------------------------------ malformed

fn plugin_err(r: Result<ImportOutcome, HostError>) -> (i32, bw_core::FidelityReport) {
    match r {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}

#[test]
fn malformed_files_fail_cleanly() {
    let tmp = Tmp::new("bad");
    let src = import(&fixtures().join("skinned_blend6.glb"));
    let good = tmp.path("good.fbx");
    export_fbx(&src.scene, &good);
    let bytes = std::fs::read(&good).unwrap();

    let only_header = tmp.write("head.fbx", &bytes[..27]);
    let (code, report) = plugin_err(reg().import(&only_header, OpOptions::default()));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(codes(&report).contains(&"FBX_PARSE"), "{}", report.to_text());

    // Truncation and corruption anywhere: an error or a valid scene, never a panic.
    let r = reg();
    for cut in [40, 200, bytes.len() / 3, bytes.len() / 2, bytes.len() - 200] {
        let p = tmp.write("cut.fbx", &bytes[..cut]);
        if let Ok(o) = r.import(&p, OpOptions::default()) {
            assert!(!o.report.has_errors());
        }
    }
    let mut flipped = bytes.clone();
    for i in (40..flipped.len()).step_by(97) {
        flipped[i] ^= 0xa5;
    }
    let p = tmp.write("flip.fbx", &flipped);
    let _ = r.import(&p, OpOptions::default());

    let ascii = tmp.write("bad_ascii.fbx", "; FBX 7.4.0 project file\nObjects: { Geometry: 1, \"Geometry::x\", \"Mesh\" { Vertices: *9 { a: 0,0 } PolygonVertexIndex: *3 { a: 0,1,-9 } } }\n");
    let _ = r.import(&ascii, OpOptions::default());

    // Not FBX at all: no importer claims it.
    let junk = tmp.write("junk.fbx", b"hello world, definitely not a model");
    assert!(r.import(&junk, OpOptions::default()).is_err());
}

// ------------------------------------------------------------------ Blender fixtures

/// (name, parent name) for every bone, sorted.
fn bone_parents(s: &IrScene) -> Vec<(String, Option<String>)> {
    let mut v: Vec<_> = s.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| (b.name.clone(), usize::try_from(b.parent_index).ok().map(|p| k.bones[p].name.clone())))).collect();
    v.sort();
    v
}

/// The Blender-authored `.fbx` and `_demo.fbx` fixtures against the shared
/// `.expected.json` goldens (written from the GLB twins) and the recorded
/// header survey in `fbx_axis_unit_report.json`.
#[test]
fn blender_fbx_fixtures_match_goldens() {
    let axes: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(fixtures().join("fbx_axis_unit_report.json")).unwrap()).unwrap();
    let mut files: Vec<PathBuf> = std::fs::read_dir(fixtures()).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "fbx")).collect();
    files.sort();
    let (mut checked, mut demos) = (0, 0);
    for path in &files {
        let out = import(path);
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let ctx = format!("{file}\n{}", out.report.to_text());
        assert!(!out.report.has_errors(), "{ctx}");
        let s = &out.scene;
        assert_eq!(s.source_metadata.format.as_deref(), Some("fbx"), "{ctx}");
        assert!(bw_ir::validate(s).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{ctx}");

        let head = &axes[&file];
        if let Some(label) = head["UpAxis_label"].as_str() {
            let sign = if head["UpAxisSign"].as_i64() == Some(-1) { "-" } else { "" };
            assert_eq!(s.extensions.data[crate::read::SOURCE_KEY]["up_axis"], format!("{sign}{}", label.to_lowercase()), "{ctx}");
            assert_eq!(s.extensions.data[crate::read::SOURCE_KEY]["version"], head["fbx_version"], "{ctx}");
            let unit = head["UnitScaleFactor"].as_f64().unwrap() * 0.01;
            assert!((s.extensions.data[crate::read::SOURCE_KEY]["unit_meters"].as_f64().unwrap() - unit).abs() < 1e-12, "{ctx}");
        }

        let stem = file.trim_end_matches(".fbx");
        let demo = stem.ends_with("_demo");
        if demo {
            demos += 1;
            // Animation is imported now (baked clips), no longer dropped.
            assert!(codes(&out.report).contains(&"FBX_ANIMATION_RESAMPLED"), "baked actions must be reported as resampled: {ctx}");
            assert!(!codes(&out.report).contains(&"FBX_ANIMATION_DROPPED"), "{ctx}");
            assert!(!s.animations.is_empty(), "{ctx}");
        }
        let Ok(text) = std::fs::read_to_string(fixtures().join(format!("{}.expected.json", stem.trim_end_matches("_demo")))) else { continue };
        let exp: serde_json::Value = serde_json::from_str(&text).unwrap();
        if let Some(bones) = exp["bones"].as_array() {
            let mut want: Vec<(String, Option<String>)> =
                bones.iter().map(|b| (b["name"].as_str().unwrap().to_string(), b["parent"].as_u64().map(|p| bones[p as usize]["name"].as_str().unwrap().to_string()))).collect();
            want.sort();
            assert_eq!(bone_parents(s), want, "{ctx}");
        }
        if let Some(n) = exp["root_count"].as_u64() {
            assert_eq!(s.skeletons.iter().map(|k| u64::from(k.root_count)).sum::<u64>(), n, "{ctx}");
        }
        let infl: Vec<&Vec<bw_ir::Influence>> = s.meshes.iter().filter_map(|m| m.skin.as_ref()).flat_map(|k| &k.influences_per_vertex).collect();
        if let Some(n) = exp["max_influences_per_vertex"].as_u64() {
            assert_eq!(infl.iter().map(|v| v.len() as u64).max().unwrap_or(0), n, "{ctx}");
        }
        if let (Some(lo), Some(hi)) = (exp["weight_sum_min"].as_f64(), exp["weight_sum_max"].as_f64()) {
            for v in infl.iter().filter(|v| !v.is_empty()) {
                let sum: f64 = v.iter().map(|i| f64::from(i.weight)).sum();
                assert!(sum > lo - 1e-3 && sum < hi + 1e-3, "weight sum {sum} outside [{lo}, {hi}]: {ctx}");
            }
        }
        if exp["skinned"] == true {
            assert!(s.meshes.iter().any(|m| m.skin.is_some()), "{ctx}");
        }
        // The FBX and its GLB twin describe the same rig.
        let glb = import(&fixtures().join(format!("{}.glb", stem.trim_end_matches("_demo"))));
        assert_eq!(bone_parents(&glb.scene), bone_parents(s), "{ctx}");
        checked += 1;
    }
    assert!(checked >= 14 && demos >= 6, "checked {checked}, demos {demos}");
}
// ------------------------------------------------------------------ textures and animation (ABI v2)

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-test-png-bytes-";
const JPG: &[u8] = b"\xFF\xD8\xFF\xE0-test-jpeg-bytes-";

/// The chain fixture with its material fully textured: embedded PNG and
/// JPEG, one pixel-less image, a UV transform, clamp wrap and the extras.
fn textured_scene() -> IrScene {
    use bw_ir::{AlphaMode, IrImage, IrSampler, IrTextureRef, IrUvTransform, WrapMode};
    let mut s = import(&fixtures().join("chain_3bone.glb")).scene;
    s.images = vec![
        IrImage { name: "albedo".into(), mime_type: "image/png".into(), data: PNG.to_vec(), uri: Some("tex/albedo.png".into()) },
        IrImage { name: "rm".into(), mime_type: "image/jpeg".into(), data: JPG.to_vec(), uri: None },
        IrImage { name: "gone".into(), mime_type: "image/png".into(), data: vec![], uri: Some("tex/gone.png".into()) },
    ];
    // Two UV sets so the textures have something to read.
    s.meshes[0].uvs = vec![vec![[0.0, 0.0]; s.meshes[0].positions.len()]; 2];
    let m = &mut s.materials[0];
    m.base_color_texture = Some(IrTextureRef {
        image: 0,
        uv_set: 0,
        sampler: IrSampler { wrap_u: WrapMode::ClampToEdge, wrap_v: WrapMode::Repeat, mag_filter: None, min_filter: None },
        transform: Some(IrUvTransform { offset: [0.25, 0.5], rotation: 0.4, scale: [2.0, 2.0] }),
    });
    m.metallic_roughness_texture = Some(IrTextureRef::new(1));
    m.normal_texture = Some(IrTextureRef::new(1));
    m.occlusion_texture = Some(IrTextureRef::new(2));
    m.emissive_texture = Some(IrTextureRef { transform: Some(IrUvTransform { offset: [0.1, 0.2], rotation: 0.0, scale: [2.0, 3.0] }), ..IrTextureRef::new(0) });
    m.emissive_factor = [1.0, 0.5, 0.25];
    m.alpha_mode = AlphaMode::Mask;
    m.alpha_cutoff = 0.3;
    m.double_sided = true;
    m.normal_scale = 0.5;
    m.occlusion_strength = 0.25;
    s
}

#[test]
fn textured_round_trip_keeps_slots_images_and_extras() {
    use bw_ir::TextureSlot;
    let tmp = Tmp::new("tex");
    let a = textured_scene();
    let out = tmp.path("tex.fbx");
    let r = export_fbx(&a, &out);
    let c = codes(&r);
    for want in ["FBX_TEXTURE_PRIVATE_SLOT", "FBX_IMAGE_REFERENCE_ONLY", "FBX_MATERIAL_EXTRAS_PRIVATE"] {
        assert!(c.contains(&want), "{want}: {}", r.to_text());
    }
    assert!(!c.contains(&"EXPORT_IMAGES_DROPPED"), "a v2 exporter reports for itself: {}", r.to_text());

    let back = import(&out);
    let b = &back.scene;
    let bt = back.report.to_text();
    assert!(codes(&back.report).contains(&"FBX_IMAGE_MISSING"), "{bt}");
    let (ma, mb) = (&a.materials[0], &b.materials[0]);
    assert_eq!((ma.alpha_mode, ma.double_sided), (mb.alpha_mode, mb.double_sided), "{bt}");
    for (x, y) in [(ma.alpha_cutoff, mb.alpha_cutoff), (ma.normal_scale, mb.normal_scale), (ma.occlusion_strength, mb.occlusion_strength)] {
        assert!((x - y).abs() < 1e-6, "{bt}");
    }
    assert!(close_n(&[ma.emissive_factor], &[mb.emissive_factor], 1e-6), "{:?} vs {:?}", ma.emissive_factor, mb.emissive_factor);
    assert!(close_n(&[ma.base_color], &[mb.base_color], 1e-6));
    for slot in TextureSlot::ALL {
        let (ta, tb) = (slot_ref(ma, slot), slot_ref(mb, slot));
        let (ta, tb) = (ta.unwrap_or_else(|| panic!("source {slot:?}")), tb.unwrap_or_else(|| panic!("{slot:?} lost: {bt}")));
        let (ia, ib) = (&a.images[ta.image as usize], &b.images[tb.image as usize]);
        assert_eq!(ia.data, ib.data, "{slot:?} image bytes");
        assert_eq!(ia.mime_type, ib.mime_type, "{slot:?}");
        assert_eq!((ta.uv_set, ta.sampler.wrap_u, ta.sampler.wrap_v), (tb.uv_set, tb.sampler.wrap_u, tb.sampler.wrap_v), "{slot:?}");
        match (ta.transform, tb.transform) {
            (None, None) => {}
            (Some(x), Some(y)) => {
                let d = x.offset.iter().zip(y.offset).map(|(p, q)| (p - q).abs()).chain(x.scale.iter().zip(y.scale).map(|(p, q)| (p - q).abs())).chain([(x.rotation - y.rotation).abs()]);
                assert!(d.fold(0.0, f32::max) < 1e-4, "{slot:?}: {x:?} vs {y:?}");
            }
            other => panic!("{slot:?}: transform {other:?}"),
        }
    }
    // The pixel-less image keeps its uri.
    let gone = &b.images[slot_ref(mb, TextureSlot::Occlusion).unwrap().image as usize];
    assert!(gone.data.is_empty() && gone.uri.as_deref() == Some("tex/gone.png"), "{:?}", gone.uri);
}

fn slot_ref(m: &bw_ir::IrMaterial, s: bw_ir::TextureSlot) -> Option<bw_ir::IrTextureRef> {
    use bw_ir::TextureSlot as S;
    match s {
        S::BaseColor => m.base_color_texture,
        S::MetallicRoughness => m.metallic_roughness_texture,
        S::Normal => m.normal_texture,
        S::Occlusion => m.occlusion_texture,
        S::Emissive => m.emissive_texture,
    }
}

#[test]
fn textured_export_is_deterministic_and_reimport_is_stable() {
    let tmp = Tmp::new("texdet");
    let a = textured_scene();
    let (o1, o2) = (tmp.path("1.fbx"), tmp.path("2.fbx"));
    export_fbx(&a, &o1);
    export_fbx(&a, &o2);
    assert_eq!(std::fs::read(&o1).unwrap(), std::fs::read(&o2).unwrap(), "identical bytes");
    let b = import(&o1).scene;
    let o3 = tmp.path("3.fbx");
    export_fbx(&b, &o3);
    let c = import(&o3).scene;
    assert_eq!(b.materials, c.materials, "second trip changed the materials");
    assert_eq!(b.images, c.images);
}

#[test]
fn missing_sibling_image_is_reported_and_kept_as_reference() {
    let tmp = Tmp::new("missing");
    let mut a = textured_scene();
    a.images[0].uri = Some("tex/albedo.png".into());
    let out = tmp.path("m.fbx");
    export_fbx(&a, &out);
    let back = import(&out);
    let i = back.scene.images.iter().find(|i| i.data.is_empty()).expect("pixel-less image");
    assert!(i.uri.is_some());
    assert!(codes(&back.report).contains(&"FBX_IMAGE_MISSING"), "{}", back.report.to_text());
    // A sibling file next to the .fbx is found.
    let mut a = textured_scene();
    a.images[2].data = vec![];
    let out = tmp.path("sib.fbx");
    export_fbx(&a, &out);
    tmp.write("gone.png", PNG);
    let back = import(&out);
    let found = back.scene.images.iter().any(|i| i.uri.as_deref() == Some("tex/gone.png") && i.data == PNG);
    assert!(found, "{}", back.report.to_text());
}

fn bone_channel(s: &IrScene, path: bw_ir::AnimPath, bone: usize) -> Option<&bw_ir::IrAnimChannel> {
    let id = s.skeletons[0].bones[bone].id;
    s.animations.iter().flat_map(|c| &c.channels).find(|c| c.path == path && c.target == bw_ir::AnimTarget::Bone { skeleton: 0, bone_id: id })
}

fn animated_scene() -> IrScene {
    use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip};
    let mut s = import(&fixtures().join("chain_3bone.glb")).scene;
    let (r0, r1) = (s.skeletons[0].bones[1].rest_local, s.skeletons[0].bones[0].rest_local);
    let q = |a: f64| -> [f32; 4] { [0.0, (a / 2.0).sin() as f32, 0.0, (a / 2.0).cos() as f32] };
    let tgt = |b: usize| AnimTarget::Bone { skeleton: 0, bone_id: s.skeletons[0].bones[b].id };
    let tr = |t: [f64; 3], d: f32| [t[0] as f32 + d, t[1] as f32, t[2] as f32];
    let mut ch = Vec::new();
    for (b, rest) in [(1usize, r0), (0usize, r1)] {
        let (t0, t1) = (tr(rest.t, 0.0), tr(rest.t, 0.1));
        ch.push(IrAnimChannel { target: tgt(b), path: AnimPath::Translation, interpolation: Interpolation::Linear, times: vec![0.0, 0.5, 1.0], values: [t0, t1, t0].concat() });
        ch.push(IrAnimChannel { target: tgt(b), path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: vec![0.0, 0.5, 1.0], values: [q(0.0), q(0.8), q(0.0)].concat() });
        ch.push(IrAnimChannel { target: tgt(b), path: AnimPath::Scale, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![1.0, 1.0, 1.0, 1.5, 1.5, 1.5] });
    }
    s.animations = vec![IrAnimationClip { name: "wave".into(), channels: ch }, IrAnimationClip { name: "idle".into(), channels: vec![] }];
    s
}

fn quat_close(a: &[f32], b: &[f32], tol: f32) -> bool {
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>().abs() > 1.0 - tol
}

#[test]
fn animation_round_trip_keeps_clip_values() {
    let tmp = Tmp::new("anim");
    let a = animated_scene();
    let out = tmp.path("a.fbx");
    let r = export_fbx(&a, &out);
    assert!(!codes(&r).iter().any(|c| c.contains("DROPPED") && c.starts_with("FBX_ANIMATION")), "{}", r.to_text());
    let back = import(&out);
    let b = &back.scene;
    let bt = back.report.to_text();
    assert!(codes(&back.report).contains(&"FBX_ANIMATION_RESAMPLED"), "{bt}");
    let wave = b.animations.iter().find(|c| c.name == "wave").unwrap_or_else(|| panic!("{bt}"));
    assert!(b.animations.iter().any(|c| c.name == "idle"), "empty stacks stay as clips");
    assert!(wave.channels.iter().all(|c| c.problem().is_none()));
    assert!((wave.end_time() - 1.0).abs() < 1e-3, "{}", wave.end_time());
    let src = a.animations.iter().find(|c| c.name == "wave").unwrap();
    for bone in [1usize, 0] {
        for path in [bw_ir::AnimPath::Translation, bw_ir::AnimPath::Rotation, bw_ir::AnimPath::Scale] {
            let id = a.skeletons[0].bones[bone].id;
            let x = src.channels.iter().find(|c| c.path == path && c.target == bw_ir::AnimTarget::Bone { skeleton: 0, bone_id: id }).unwrap();
            let y = bone_channel(b, path, bone).unwrap_or_else(|| panic!("bone {bone} {path:?} missing: {bt}"));
            for t in [0.0f32, 0.2, 0.5, 0.75, 1.0] {
                let (p, q) = (x.sample(t), y.sample(t));
                if path == bw_ir::AnimPath::Rotation {
                    assert!(quat_close(&p, &q, 1e-4), "bone {bone} rot @{t}: {p:?} vs {q:?}");
                } else {
                    assert!(p.iter().zip(&q).all(|(m, n)| (m - n).abs() < 2e-3), "bone {bone} {path:?} @{t}: {p:?} vs {q:?}");
                }
            }
        }
    }
}

#[test]
fn animation_export_is_deterministic_and_reimport_is_stable() {
    let tmp = Tmp::new("animdet");
    let a = animated_scene();
    let (o1, o2) = (tmp.path("1.fbx"), tmp.path("2.fbx"));
    export_fbx(&a, &o1);
    export_fbx(&a, &o2);
    assert_eq!(std::fs::read(&o1).unwrap(), std::fs::read(&o2).unwrap());
    let b = import(&o1).scene;
    let o3 = tmp.path("3.fbx");
    export_fbx(&b, &o3);
    let c = import(&o3).scene;
    assert_eq!(b.animations, c.animations, "second trip changed the clips");
}

#[test]
fn unwritable_animation_is_reported() {
    use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip};
    let tmp = Tmp::new("animdrop");
    let mut a = import(&fixtures().join("chain_3bone.glb")).scene;
    let id = a.skeletons[0].bones[1].id;
    // Cubic spline: written as linear through the key values (approximated).
    let v = [[0.0f32; 3], [0.0, 1.0, 0.0], [0.0; 3], [0.0; 3], [0.0, 2.0, 0.0], [0.0; 3]].concat();
    a.animations = vec![IrAnimationClip {
        name: "c".into(),
        channels: vec![
            IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: id }, path: AnimPath::Translation, interpolation: Interpolation::CubicSpline, times: vec![0.0, 1.0], values: v },
            IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: 9999 }, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: vec![0.0], values: vec![1.0; 3] },
        ],
    }];
    let r = export_fbx(&a, &tmp.path("c.fbx"));
    let c = codes(&r);
    assert!(c.contains(&"FBX_ANIMATION_CUBIC_AS_LINEAR"), "{}", r.to_text());
}

#[test]
fn morph_weights_round_trip() {
    use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip};
    let tmp = Tmp::new("morph");
    let mut a = import(&fixtures().join("morph_cube.glb")).scene;
    let mi = a.meshes.iter().position(|m| m.blend_shapes.len() >= 2).expect("morph mesh");
    let n = a.meshes[mi].blend_shapes.len();
    let vals: Vec<f32> = (0..3).flat_map(|k| (0..n).map(move |j| (k as f32 + j as f32) * 0.25)).collect();
    a.animations = vec![IrAnimationClip {
        name: "mouth".into(),
        channels: vec![IrAnimChannel { target: AnimTarget::Morph { mesh: mi as u32 }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times: vec![0.0, 0.5, 1.0], values: vals }],
    }];
    let out = tmp.path("m.fbx");
    export_fbx(&a, &out);
    let back = import(&out);
    let bt = back.report.to_text();
    let y = back.scene.animations.iter().flat_map(|c| &c.channels).find(|c| c.path == AnimPath::Weights).unwrap_or_else(|| panic!("{bt}"));
    let x = &a.animations[0].channels[0];
    for t in [0.0f32, 0.25, 0.5, 1.0] {
        let (p, q) = (x.sample(t), y.sample(t));
        assert!(p.len() == q.len() && p.iter().zip(&q).all(|(m, k)| (m - k).abs() < 2e-3), "@{t}: {p:?} vs {q:?}\n{bt}");
    }
}

fn ascii_curve(id: i32, vals: &str) -> String {
    format!(
        "\tAnimationCurve: {id}, \"AnimCurve::\", \"\" {{\n\t\tDefault: 0\n\t\tKeyVer: 4008\n\t\tKeyTime: *2 {{\n\t\t\ta: 0,46186158000\n\t\t}}\n\t\tKeyValueFloat: *2 {{\n\t\t\ta: {vals}\n\t\t}}\n\t\tKeyAttrFlags: *1 {{\n\t\t\ta: 4\n\t\t}}\n\t\tKeyAttrDataFloat: *4 {{\n\t\t\ta: 0,0,0,0\n\t\t}}\n\t\tKeyAttrRefCount: *1 {{\n\t\t\ta: 2\n\t\t}}\n\t}}\n"
    )
}

/// A Z-up centimetre file with an animated bone: the keys get the same
/// conversion as the rest transforms. Root turns 90 degrees about the source
/// X axis, Tip slides from 100 cm to 200 cm along the source Z axis.
#[test]
fn animation_follows_the_space_conversion() {
    let tmp = Tmp::new("zanim");
    let node = |id: i32, name: &str| {
        format!("\tAnimationCurveNode: {id}, \"AnimCurveNode::{name}\", \"\" {{\n\t\tProperties70:  {{\n\t\t\tP: \"d|X\", \"Number\", \"\", \"A\",0\n\t\t\tP: \"d|Y\", \"Number\", \"\", \"A\",0\n\t\t\tP: \"d|Z\", \"Number\", \"\", \"A\",0\n\t\t}}\n\t}}\n")
    };
    let mut anim = String::from("\tAnimationStack: 700, \"AnimStack::Take 001\", \"\" {\n\t\tProperties70:  {\n\t\t\tP: \"LocalStart\", \"KTime\", \"Time\", \"\",0\n\t\t\tP: \"LocalStop\", \"KTime\", \"Time\", \"\",46186158000\n\t\t}\n\t}\n\tAnimationLayer: 701, \"AnimLayer::BaseLayer\", \"\" {\n\t}\n");
    anim += &node(710, "T");
    anim += &ascii_curve(711, "100,200");
    anim += &node(720, "R");
    anim += &ascii_curve(721, "0,90");
    let conns = "\tC: \"OO\",701,700\n\tC: \"OO\",710,701\n\tC: \"OP\",710,401,\"Lcl Translation\"\n\tC: \"OP\",711,710,\"d|Z\"\n\tC: \"OO\",720,701\n\tC: \"OP\",720,400,\"Lcl Rotation\"\n\tC: \"OP\",721,720,\"d|X\"\n";
    let text = ZUP_CM_SKINNED.replace("\tDeformer: 300,", &format!("{anim}\tDeformer: 300,")).replace("\tC: \"OO\",100,200\n", &format!("\tC: \"OO\",100,200\n{conns}"));
    let p = tmp.write("z.fbx", text);
    let out = import(&p);
    let ctx = out.report.to_text();
    assert!(!out.report.has_errors(), "{ctx}");
    assert!(codes(&out.report).contains(&"FBX_ANIMATION_RESAMPLED"), "{ctx}");
    let s = &out.scene;
    assert_eq!(s.animations.len(), 1, "{ctx}");
    assert_eq!(s.animations[0].name, "Take 001");
    assert!((s.animations[0].end_time() - 1.0).abs() < 1e-3, "{}", s.animations[0].end_time());
    // Tip slides 1 m → 2 m along its own z axis (ufbx folds the axis change
    // into the root, so the tip's local frame stays the source one).
    let tip = bone_channel(s, bw_ir::AnimPath::Translation, 1).unwrap_or_else(|| panic!("{ctx}"));
    for (t, want) in [(0.0, [0.0, 0.0, 1.0]), (0.5, [0.0, 0.0, 1.5]), (1.0, [0.0, 0.0, 2.0])] {
        let v = tip.sample(t);
        assert!(v.iter().zip(want).all(|(a, b)| (a - b).abs() < 2e-3), "tip @{t}: {v:?}");
    }
    // Root turns about the X axis, so the tip lies flat (y = 0) afterwards and
    // keeps its distance from the root; in canonical space that is a rotation
    // of the root's folded local, not a naive axis copy.
    let root = bone_channel(s, bw_ir::AnimPath::Rotation, 0).unwrap_or_else(|| panic!("{ctx}"));
    let rq = root.sample(1.0);
    let local = Trs { t: [0.0; 3], r: [f64::from(rq[0]), f64::from(rq[1]), f64::from(rq[2]), f64::from(rq[3])], s: [1.0; 3] }.to_mat4();
    let tip_world = mat4_transform_point(&local, [0.0, 0.0, 1.0]);
    assert!(tip_world[1].abs() < 1e-3 && (bw_math::length(tip_world) - 1.0).abs() < 1e-3, "{tip_world:?}");
}
#[test]
fn damaged_texture_and_animation_records_never_panic() {
    let tmp = Tmp::new("dmg");
    let a = {
        let mut s = textured_scene();
        s.animations = animated_scene().animations;
        s
    };
    let out = tmp.path("d.fbx");
    export_fbx(&a, &out);
    let bytes = std::fs::read(&out).unwrap();
    // Flip bytes through the middle (where textures and curves live) and cut
    // the file at many points; every outcome is an Ok or a clean error.
    let mut state = 0x2545_f491u32;
    for k in 0..60 {
        let mut d = bytes.clone();
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let at = 27 + (state as usize) % (d.len() - 27);
        d[at] ^= 1 << (k % 8);
        if k % 4 == 3 {
            d.truncate(at);
        }
        let p = tmp.write(&format!("d{k}.fbx"), &d);
        let _ = reg().import(&p, OpOptions::default());
    }
}
/// (skeleton name, bone name) of a bone-targeted channel.
fn bone_key(s: &IrScene, c: &bw_ir::IrAnimChannel) -> Option<(String, String)> {
    let bw_ir::AnimTarget::Bone { skeleton, bone_id } = c.target else { return None };
    let sk = s.skeletons.iter().find(|k| k.id == skeleton)?;
    Some((sk.name.clone(), sk.bones.iter().find(|b| b.id == bone_id)?.name.clone()))
}

/// Channels compared by (skeleton, bone name, path), sampled at the union of
/// key times: the clip content must survive regardless of channel order or
/// bone-id renumbering. Returns a description of every difference.
fn compare_clips(a: &IrScene, b: &IrScene, tol: f32) -> Vec<String> {
    let mut diffs = Vec::new();
    if a.animations.len() != b.animations.len() {
        diffs.push(format!("clip count {} vs {}", a.animations.len(), b.animations.len()));
    }
    for (ca, cb) in a.animations.iter().zip(&b.animations) {
        if ca.name != cb.name {
            diffs.push(format!("clip name {} vs {}", ca.name, cb.name));
        }
        for x in &ca.channels {
            let Some(key) = bone_key(a, x) else { continue };
            let Some(y) = cb.channels.iter().find(|y| y.path == x.path && bone_key(b, y).as_ref() == Some(&key)) else {
                diffs.push(format!("{}: {key:?} {:?} missing", ca.name, x.path));
                continue;
            };
            let mut times: Vec<f32> = x.times.iter().chain(&y.times).copied().collect();
            times.sort_by(f32::total_cmp);
            times.dedup();
            for t in times {
                let (p, q) = (x.sample(t), y.sample(t));
                let ok = if x.path == bw_ir::AnimPath::Rotation { {
                    let s = if p.iter().zip(&q).map(|(m, n)| m * n).sum::<f32>() < 0.0 { -1.0 } else { 1.0 };
                    p.iter().zip(&q).all(|(m, n)| (m - s * n).abs() <= tol)
                } } else { p.iter().zip(&q).all(|(m, n)| (m - n).abs() <= tol) };
                if !ok {
                    diffs.push(format!("{}: {key:?} {:?} @{t}: {p:?} vs {q:?}", ca.name, x.path));
                    break;
                }
            }
        }
        let n = |c: &bw_ir::IrAnimationClip, s: &IrScene| c.channels.iter().filter(|c| bone_key(s, c).is_some()).count();
        if n(ca, a) != n(cb, b) {
            diffs.push(format!("{}: bone channels {} vs {}", ca.name, n(ca, a), n(cb, b)));
        }
    }
    diffs
}

#[test]
fn gltf_animation_round_trips_by_bone_name() {
    let tmp = Tmp::new("clips");
    for name in ["multiroot_skeleton.glb", "chain_3bone.glb"] {
        let a = import(&fixtures().join(name)).scene;
        let out = tmp.path(&format!("{name}.fbx"));
        let r = export_fbx(&a, &out);
        let back = import(&out);
        let diffs = compare_clips(&a, &back.scene, 1e-4);
        // Same channel order and the same bone ids at every position, so a
        // positional diff (the round-trip matrix) sees only real changes.
        let order = |s: &IrScene| s.animations.iter().map(|c| c.channels.iter().map(|c| (c.target, c.path)).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(order(&a), order(&back.scene), "{name}: channel order / bone ids");
        assert!(diffs.is_empty(), "{name}: {diffs:#?}\n{}\n{}", r.to_text(), back.report.to_text());
    }
}

/// A skinned chain whose skeleton also has an unweighted extra root bone (an
/// IK target: it gets no skin cluster), plus an unskinned, unparented prop.
fn rig_with_prop_scene() -> IrScene {
    let mut s = import(&fixtures().join("chain_3bone.glb")).scene;
    assert_eq!(s.skeletons.len(), 1);
    let sk = &mut s.skeletons[0];
    let mut ik = sk.bones[0].clone();
    ik.id = sk.next_bone_id();
    ik.name = "ik_target".into();
    ik.parent_index = -1;
    ik.deform = false;
    ik.rest_local = Trs { t: [0.5, 0.25, 0.0], ..Trs::IDENTITY };
    ik.bind_local = ik.rest_local;
    sk.bones.push(ik);
    sk.recount_roots();
    // IBMs are absolute (the inverse of each bone's bind chain world): the
    // extra root's bind world is its bind_local (a root chain starts at the
    // bone), so its IBM is inv(bind_local).
    let ibm = mat4_inverse(&Trs { t: [0.5, 0.25, 0.0], r: [0.0, 0.0, 0.0, 1.0], s: [1.0, 1.0, 1.0] }.to_mat4()).unwrap_or(bw_math::IDENTITY);
    for m in s.meshes.iter_mut() {
        if let Some(skin) = &mut m.skin {
            skin.inverse_bind_matrices.push(ibm);
        }
    }
    let mesh = s.next_mesh_id();
    s.meshes.push(IrMesh {
        id: mesh,
        name: "Prop".into(),
        positions: vec![[0.0, 0.0, 0.0], [0.2, 0.0, 0.0], [0.0, 0.2, 0.0], [0.0, 0.0, 0.2]],
        indices: vec![0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3],
        ..Default::default()
    });
    let id = s.next_node_id();
    s.nodes.push(bw_ir::IrNode { id, name: "Prop".into(), parent: None, local: Trs { t: [1.0, 2.0, 3.0], ..Trs::IDENTITY }, mesh: Some(mesh), skeleton: None, tags: vec![], visible: true });
    s
}

#[test]
fn unweighted_root_bone_and_unparented_mesh_round_trip_once() {
    let tmp = Tmp::new("prop");
    let src = rig_with_prop_scene();
    let fbx = tmp.path("rig.fbx");
    export_fbx(&src, &fbx);

    // Every Geometry hangs under exactly one Model, and the prop's Model is
    // a named root.
    let top = binary::decode(&std::fs::read(&fbx).unwrap()).unwrap();
    let objects = top.iter().find(|n| n.name == "Objects").unwrap();
    let conns = top.iter().find(|n| n.name == "Connections").unwrap();
    let id = |n: &binary::Node| n.props[0].as_i64().unwrap();
    let models: std::collections::HashMap<i64, String> = objects.children_named("Model").map(|m| (id(m), m.props[1].as_str().unwrap().split('\0').next().unwrap().to_string())).collect();
    let geoms: Vec<i64> = objects.children_named("Geometry").filter(|g| g.props[2].as_str() == Some("Mesh")).map(id).collect();
    assert_eq!(geoms.len(), 2);
    for g in &geoms {
        let owners: Vec<i64> = conns.children.iter().filter(|c| c.props[1].as_i64() == Some(*g)).filter_map(|c| c.props[2].as_i64()).filter(|t| models.contains_key(t)).collect();
        assert_eq!(owners.len(), 1, "geometry {g} owned by {owners:?}");
    }
    let prop_model = models.iter().find(|(_, n)| n.as_str() == "Prop").map(|(k, _)| *k).expect("Prop model");
    assert!(conns.children.iter().any(|c| c.props[1].as_i64() == Some(prop_model) && c.props[2].as_i64() == Some(0)), "Prop is a root model");

    // FBX → IR: one skeleton (the unweighted root stays in it), both meshes once.
    let back = import(&fbx).scene;
    assert_eq!(back.skeletons.len(), 1, "skeletons: {:?}", back.skeletons.iter().map(|s| (&s.name, s.bones.len())).collect::<Vec<_>>());
    let names = |s: &bw_ir::IrSkeleton| s.bones.iter().map(|b| b.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&back.skeletons[0]), names(&src.skeletons[0]));
    assert_eq!(back.skeletons[0].root_count, 2);
    assert_eq!(back.skeletons[0].name, src.skeletons[0].name);
    let mut mesh_names: Vec<&str> = back.meshes.iter().map(|m| m.name.as_str()).collect();
    mesh_names.sort_unstable();
    let mut want: Vec<&str> = src.meshes.iter().map(|m| m.name.as_str()).collect();
    want.sort_unstable();
    assert_eq!(mesh_names, want);
    let prop = back.meshes.iter().find(|m| m.name == "Prop").unwrap();
    assert!(prop.skin.is_none());
    let users: Vec<&bw_ir::IrNode> = back.nodes.iter().filter(|n| n.mesh == Some(prop.id)).collect();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].name, "Prop");
    assert_eq!(users[0].parent, None);
    assert!(tdiff(&users[0].local, &src.nodes.last().unwrap().local) < 1e-6, "{:?}", users[0].local);
    let worlds = |s: &bw_ir::IrSkeleton| bone_worlds(s);
    let (wa, wb) = (worlds(&src.skeletons[0]), worlds(&back.skeletons[0]));
    for (b, (x, y)) in wa.iter().zip(&wb).enumerate() {
        assert!(mdiff(x, y) < 1e-5, "bone {b} world moved");
    }

    // IR → glTF: a single skin, and the prop once.
    let glb = tmp.path("back.glb");
    reg().export(&back, &glb, OpOptions::default()).unwrap();
    let bytes = std::fs::read(&glb).unwrap();
    let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let json: serde_json::Value = serde_json::from_slice(&bytes[20..20 + len]).unwrap();
    assert_eq!(json["skins"].as_array().map(Vec::len), Some(1), "skins: {}", json["skins"]);
    let prop_nodes = json["nodes"].as_array().unwrap().iter().filter(|n| n["name"] == "Prop").count();
    assert_eq!(prop_nodes, 1);
    let again = import(&glb).scene;
    assert_eq!(again.skeletons.len(), 1);
    assert_eq!(again.meshes.iter().filter(|m| m.name == "Prop").count(), 1);
}

#[path = "tests_constraints.rs"]
mod constraints;
