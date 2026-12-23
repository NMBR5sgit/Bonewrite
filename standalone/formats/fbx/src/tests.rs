//! fmt_fbx tests through the real plugin host (capability gate, IR
//! validation): IR → FBX → IR round trips over every glTF fixture, writer
//! structure and determinism, hand-written ASCII FBX files that exercise the
//! space conversion and skin mapping, and malformed input.

use super::*;
use crate::binary;
use bw_ir::{IrMesh, IrScene};
use bw_math::{Mat4, Trs, mat4_mul, mat4_transform_point};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r
}

fn import(p: &Path) -> ImportOutcome {
    reg().import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn codes(r: &bw_core::FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_fbx_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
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

fn export_fbx(scene: &IrScene, out: &Path) -> bw_core::FidelityReport {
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
    let emissive = json!({ "EmissiveColor": { "type": "color", "value": [1.0, 0.5, 0.0], "user": false } });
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

    // At rest (= bind) the skin reproduces the stored positions.
    let skin = m.skin.as_ref().unwrap();
    let w = bone_worlds(sk);
    for (v, p) in m.positions.iter().enumerate() {
        let p = p.map(f64::from);
        let mut acc = [0.0; 3];
        for i in &skin.influences_per_vertex[v] {
            let q = mat4_transform_point(&mat4_mul(&w[i.bone_index as usize], &skin.inverse_bind_matrices[i.bone_index as usize]), p);
            acc = bw_math::add(acc, bw_math::scale(q, f64::from(i.weight)));
        }
        assert!(acc.iter().zip(p).all(|(a, b)| (a - b).abs() < 1e-6), "vertex {v}: {acc:?} vs {p:?}");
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
            assert!(codes(&out.report).contains(&"FBX_ANIMATION_DROPPED"), "baked actions must be reported: {ctx}");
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