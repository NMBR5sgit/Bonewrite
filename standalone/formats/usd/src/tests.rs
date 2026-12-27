//! Unit and round-trip tests (ADR-0058): USDA text helpers and parser, USDZ
//! package layout, IR -> USD -> IR round trips through the real plugin host,
//! foreign-space import, composition reports, USDC errors, determinism.

use super::*;
use bw_core::FidelityReport;
use bw_ir::{BoneKey, ConstraintKind, IrConstraint, IrImage, IrMaterial, IrScene, IrTextureRef, Target};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use bw_roundtrip::{DiffOptions, round_trip};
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

fn fixture(name: &str) -> IrScene {
    import(&fixtures().join(format!("{name}.glb"))).scene
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

fn export(scene: &IrScene, out: &Path) -> FidelityReport {
    reg().export(scene, out, OpOptions::default()).unwrap_or_else(|e| panic!("export {}: {e:?}", out.display())).report
}

fn plugin_err(r: Result<ImportOutcome, HostError>) -> FidelityReport {
    match r {
        Err(HostError::Plugin { report, .. }) => report,
        other => panic!("expected a plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_usd_{tag}_{}_{n}", std::process::id()));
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

fn close(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-5)
}

// ------------------------------------------------------------------ USDA text

#[test]
fn sanitize_and_unique_names() {
    assert_eq!(usda::sanitize("Spine"), "Spine");
    assert_eq!(usda::sanitize("mixamorig:Hips"), "mixamorig_Hips");
    assert_eq!(usda::sanitize("1st bone/L.001"), "_1st_bone_L_001");
    assert_eq!(usda::sanitize(""), "_");
    assert_eq!(usda::sanitize("Knochen\u{e4}"), "Knochen_");
    let mut n = usda::Names::default();
    n.reserve("Skeleton");
    assert_eq!(n.take("Skeleton"), "Skeleton_1");
    assert_eq!(n.take("a b"), "a_b");
    assert_eq!(n.take("a:b"), "a_b_1");
    assert_eq!(n.take("a_b"), "a_b_2");
}

#[test]
fn number_and_string_tokens_read_back_exactly() {
    for v in [0.0f32, 1.0, -2.5, 0.1, 1.0e-7, 3.4028235e38, f32::MIN_POSITIVE, 0.333_333_34] {
        assert_eq!(usda::f32s(v).parse::<f32>().unwrap(), v, "{v}");
    }
    for v in [0.1f64, 1.0 / 3.0, 1.0e300, -0.0] {
        assert_eq!(usda::f64s(v).parse::<f64>().unwrap(), v, "{v}");
    }
    assert_eq!(usda::f32s(2.0), "2");
    assert_eq!(usda::f32s(f32::INFINITY), "inf");
    assert_eq!(usda::asset("tex/a.png"), "@tex/a.png@");
    assert_eq!(usda::asset("odd@name.png"), "@@@odd@name.png@@@");
    let tricky = "quote \" back \\ tab \t nl \n bell \u{7} \u{e9}";
    let text = format!("#usda 1.0\n(\n    doc = {}\n)\n", usda::quote(tricky));
    let layer = usda::parse(text.as_bytes()).unwrap();
    assert_eq!(layer.meta("doc").and_then(usda::Value::as_str), Some(tricky));
    assert_eq!(usda::tokens(&["a", "b c"]), "[\"a\", \"b c\"]");
    assert_eq!(usda::matrix(&bw_math::IDENTITY), "( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) )");
}

#[test]
fn parser_reads_prims_paths_and_time_samples() {
    let text = r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Z"
)

def Xform "World" (
    kind = "component"
)
{
    double3 xformOp:translate.timeSamples = {
        0: (1, 2, 3),
        12.5: (4, 5, 6),
    }
    uniform token[] xformOpOrder = ["xformOp:translate"]
    rel material:binding = </World/Looks/M>
    float inputs:x.connect = </World/Looks/M.outputs:y>

    def Scope "Looks"
    {
        def Material "M" {}
    }
}
"#;
    let layer = usda::parse(text.as_bytes()).unwrap();
    assert_eq!(layer.meta("upAxis").and_then(usda::Value::as_str), Some("Z"));
    let w = &layer.prims[0];
    assert_eq!((w.spec, w.ty.as_str(), w.name.as_str()), (usda::Spec::Def, "Xform", "World"));
    let t = w.prop("xformOp:translate").unwrap();
    let s = t.samples.as_ref().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[1].0, 12.5);
    assert_eq!(s[1].1.floats().unwrap(), vec![4.0, 5.0, 6.0]);
    assert_eq!(w.prop("xformOpOrder").unwrap().default.as_ref().unwrap().strings(), vec!["xformOp:translate"]);
    let rel = w.prop("material:binding").unwrap();
    assert!(rel.is_rel);
    assert_eq!(rel.targets.as_ref().unwrap().paths(), vec!["/World/Looks/M"]);
    assert_eq!(w.prop("inputs:x").unwrap().connect.as_ref().unwrap().paths(), vec!["/World/Looks/M.outputs:y"]);
    assert_eq!(w.child("Looks").unwrap().child("M").unwrap().ty, "Material");

    for bad in ["#usda 1.0\ndef Xform \"A\" {", "#usda 1.0\ndef \"A\" { float x = }", "#usda 2.0\n", "not usd"] {
        assert!(usda::parse(bad.as_bytes()).is_err(), "{bad:?}");
    }
}

// ------------------------------------------------------------------ round trips

#[test]
fn every_fixture_round_trips_losslessly_through_usda_usdc_and_usdz() {
    let t = Tmp::new("rt");
    let mut fails = Vec::new();
    for f in glb_fixtures() {
        let scene = import(&f).scene;
        for ext in ["usda", "usdc", "usdz"] {
            let out = t.path(&format!("{}.{ext}", f.file_stem().unwrap().to_string_lossy()));
            let rt = round_trip(&reg(), &scene, &out, &DiffOptions::default()).unwrap_or_else(|e| panic!("{}: {e:?}", out.display()));
            assert!(!rt.import.has_errors() && !rt.export.has_errors(), "{}", rt.to_text());
            assert!(!rt.export.entries.iter().any(|e| e.code == "USD_USDC_NOT_WRITTEN"), "{}", rt.to_text());
            if !rt.is_lossless() {
                fails.push(rt.to_text());
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

#[test]
fn skeleton_weights_blend_shapes_and_clips_survive() {
    let t = Tmp::new("parts");
    for (name, ext) in [("skinned_blend4", "usda"), ("morph_cube", "usdz"), ("quadruped_skeleton", "usda")] {
        let a = fixture(name);
        let p = t.path(&format!("{name}.{ext}"));
        export(&a, &p);
        let b = import(&p).scene;
        assert_eq!(a.skeletons.len(), b.skeletons.len(), "{name}");
        for (x, y) in a.skeletons.iter().zip(&b.skeletons) {
            assert_eq!(x.bones.iter().map(|b| &b.name).collect::<Vec<_>>(), y.bones.iter().map(|b| &b.name).collect::<Vec<_>>());
        }
        for (x, y) in a.meshes.iter().zip(&b.meshes) {
            assert_eq!(x.skin.as_ref().map(|s| &s.influences_per_vertex), y.skin.as_ref().map(|s| &s.influences_per_vertex), "{name}");
            assert_eq!(x.blend_shapes.len(), y.blend_shapes.len());
            for (s, u) in x.blend_shapes.iter().zip(&y.blend_shapes) {
                assert_eq!((&s.name, &s.position_deltas), (&u.name, &u.position_deltas));
            }
        }
        assert_eq!(a.animations.iter().map(|c| &c.name).collect::<Vec<_>>(), b.animations.iter().map(|c| &c.name).collect::<Vec<_>>());
    }
    // The written USD itself names the UsdSkel schemas the spec defines.
    let text = std::fs::read_to_string(t.path("skinned_blend4.usda")).unwrap();
    for s in [
        "def SkelRoot ",
        "def Skeleton ",
        "def SkelAnimation ",
        "uniform matrix4d[] bindTransforms",
        "uniform matrix4d[] restTransforms",
        "primvars:skel:jointIndices",
        "primvars:skel:jointWeights",
        "primvars:skel:geomBindTransform",
        "rel skel:skeleton",
        "rel skel:animationSource",
        "upAxis = \"Y\"",
        "metersPerUnit = 1",
        "timeCodesPerSecond = 24",
    ] {
        assert!(text.contains(s), "missing {s:?}");
    }
    assert!(!text.contains('\r') && !text.starts_with('\u{feff}'));
}

#[test]
fn weights_are_sorted_normalised_and_reported() {
    let t = Tmp::new("w");
    let mut s = fixture("skinned_blend4");
    let skin = s.meshes[0].skin.as_mut().unwrap();
    let max = skin.influences_per_vertex.iter().map(Vec::len).max().unwrap();
    for inf in &mut skin.influences_per_vertex {
        inf.reverse();
        for w in inf.iter_mut() {
            w.weight *= 0.5;
        }
    }
    let p = t.path("w.usda");
    let rep = export(&s, &p);
    assert!(codes(&rep).contains(&"USD_WEIGHTS_NORMALIZED"), "{}", rep.to_text());
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains(&format!("elementSize = {max}")), "elementSize must be the most influences per vertex ({max})");
    let back = import(&p).scene;
    for inf in &back.meshes[0].skin.as_ref().unwrap().influences_per_vertex {
        let sum: f32 = inf.iter().map(|i| i.weight).sum();
        assert!((sum - 1.0).abs() < 1e-5, "{inf:?}");
        assert!(inf.windows(2).all(|w| w[0].weight >= w[1].weight), "sorted by weight: {inf:?}");
    }
}

#[test]
fn sanitised_names_and_rig_data_come_back() {
    let t = Tmp::new("rig");
    let mut s = fixture("chain_3bone");
    s.skeletons[0].bones[1].name = "mixamorig:Spine 01".into();
    s.skeletons[0].bones[2].name = "mixamorig:Spine 01".replace(' ', "/");
    let sk = &s.skeletons[0];
    let key = |i: usize| BoneKey { skeleton: sk.id, bone: sk.bones[i].id };
    s.rig.constraints.push(IrConstraint {
        id: 7,
        name: "copy rot".into(),
        owner: key(2),
        enabled: true,
        influence: 0.5,
        kind: ConstraintKind::CopyTransform { source: Target::bone(key(0)), location: false, rotation: true, scale: false },
        properties: Default::default(),
    });
    for ext in ["usda", "usdz"] {
        let rt = round_trip(&reg(), &s, &t.path(&format!("rig.{ext}")), &DiffOptions::default()).unwrap();
        assert!(rt.is_lossless(), "{}", rt.to_text());
        let ex = codes(&rt.export);
        assert!(ex.contains(&"USD_JOINTS_SANITIZED") && ex.contains(&"USD_RIG_IN_CUSTOMDATA"), "{}", rt.to_text());
        assert!(codes(&rt.import).contains(&"USD_RIG_DATA_RESTORED"), "{}", rt.to_text());
    }
    let text = std::fs::read_to_string(t.path("rig.usda")).unwrap();
    let joints = text.lines().find(|l| l.contains("uniform token[] joints =")).unwrap();
    assert!(joints.contains("/mixamorig_Spine_01/mixamorig_Spine_01\""), "sanitised joint path elements: {joints}");
    let names = text.lines().find(|l| l.contains("uniform token[] jointNames =")).unwrap();
    assert!(names.contains("\"mixamorig:Spine 01\"") && names.contains("\"mixamorig:Spine/01\""), "originals kept: {names}");
    // Siblings with names that sanitise alike get unique suffixes.
    let mut s2 = fixture("quadruped_skeleton");
    let sk = &mut s2.skeletons[0];
    let n = sk.bones.len() as i32;
    let p = (0..n).find(|&p| sk.bones.iter().filter(|c| c.parent_index == p).count() >= 2).expect("a bone with two children");
    let kids: Vec<usize> = (0..sk.bones.len()).filter(|&i| sk.bones[i].parent_index == p).take(2).collect();
    sk.bones[kids[0]].name = "leg L".into();
    sk.bones[kids[1]].name = "leg:L".into();
    let p2 = t.path("sib.usda");
    let rep = export(&s2, &p2);
    assert!(codes(&rep).contains(&"USD_JOINTS_SANITIZED"));
    let text = std::fs::read_to_string(&p2).unwrap();
    assert!(text.contains("/leg_L\"") && text.contains("/leg_L_1\""), "unique sibling joint names");
    assert!(round_trip(&reg(), &s2, &t.path("sib2.usda"), &DiffOptions::default()).unwrap().is_lossless());
}

/// `b`'s nodes, meshes and skeletons appended to `a` with fresh ids (its
/// clips, materials and extension bag are left out).
fn merge(a: &mut IrScene, mut b: IrScene) {
    let dn = a.nodes.iter().map(|n| n.id + 1).max().unwrap_or(0);
    let dm = a.meshes.iter().map(|m| m.id + 1).max().unwrap_or(0);
    let ds = a.skeletons.iter().map(|s| s.id + 1).max().unwrap_or(0);
    for n in &mut b.nodes {
        n.id += dn;
        n.parent = n.parent.map(|p| p + dn);
        n.mesh = n.mesh.map(|m| m + dm);
        n.skeleton = n.skeleton.map(|s| s + ds);
    }
    for m in &mut b.meshes {
        m.id += dm;
        if let Some(s) = m.skin.as_mut() {
            s.skeleton += ds;
        }
        for sm in &mut m.submeshes {
            sm.material = None;
        }
    }
    for s in &mut b.skeletons {
        s.id += ds;
    }
    a.nodes.extend(b.nodes);
    a.meshes.extend(b.meshes);
    a.skeletons.extend(b.skeletons);
}

#[test]
fn each_skeleton_gets_its_own_skel_root_and_static_meshes_stay_outside() {
    let t = Tmp::new("multi");
    let mut s = fixture("chain_3bone");
    merge(&mut s, fixture("skinned_blend4"));
    merge(&mut s, fixture("extras_cube"));
    assert_eq!(s.skeletons.len(), 2);
    for ext in ["usda", "usdz"] {
        let rt = round_trip(&reg(), &s, &t.path(&format!("multi.{ext}")), &DiffOptions::default()).unwrap();
        assert!(rt.is_lossless(), "{}", rt.to_text());
    }
    let layer = usda::parse(&std::fs::read(t.path("multi.usda")).unwrap()).unwrap();
    // (path, type, inside a SkelRoot) for every prim.
    fn walk(p: &usda::Prim, path: &str, in_root: bool, out: &mut Vec<(String, String, bool)>) {
        let me = format!("{path}/{}", p.name);
        out.push((me.clone(), p.ty.clone(), in_root));
        for c in &p.children {
            walk(c, &me, in_root || p.ty == "SkelRoot", out);
        }
    }
    let mut all = Vec::new();
    for p in &layer.prims {
        walk(p, "", false, &mut all);
    }
    let roots: Vec<_> = all.iter().filter(|p| p.1 == "SkelRoot").collect();
    assert_eq!(roots.len(), 2, "{all:?}");
    assert!(all.iter().filter(|p| p.1 == "Skeleton").all(|p| p.2), "skeletons live in SkelRoots: {all:?}");
    let cube = all.iter().find(|p| p.0.ends_with("/extras_cube")).unwrap();
    assert!(!cube.2, "an unskinned mesh is not put under a SkelRoot: {cube:?}");
}

fn png() -> Vec<u8> {
    // A real 1x1 RGBA PNG, so readers that decode images accept it.
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08,
        0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00,
        0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn textured() -> IrScene {
    let mut s = fixture("morph_cube");
    s.images.push(IrImage { name: "Body Color".into(), mime_type: "image/png".into(), data: png(), uri: None });
    let mut m = IrMaterial::basic("painted", [0.5, 0.25, 1.0, 1.0], 0.25, 0.75);
    m.base_color_texture = Some(IrTextureRef::new(0));
    m.metallic_roughness_texture = Some(IrTextureRef::new(0));
    m.emissive_factor = [0.5, 0.0, 0.0];
    s.materials = vec![m, IrMaterial::basic("plain", [0.2, 0.8, 0.2, 1.0], 0.0, 0.5)];
    // Two materials on one mesh: the second half of the triangles is 'plain'.
    let mesh = &mut s.meshes[0];
    let tris = mesh.indices.len() as u32 / 3;
    let half = tris / 2 * 3;
    mesh.submeshes =
        vec![bw_ir::Submesh { start: 0, count: half, material: Some(0) }, bw_ir::Submesh { start: half, count: tris * 3 - half, material: Some(1) }];
    s
}

#[test]
fn preview_surface_materials_and_textures_round_trip() {
    let t = Tmp::new("mat");
    let s = textured();
    for ext in ["usda", "usdz"] {
        let p = t.path(&format!("m.{ext}"));
        let rt = round_trip(&reg(), &s, &p, &DiffOptions::default()).unwrap();
        assert!(rt.is_lossless(), "{}", rt.to_text());
    }
    let text = std::fs::read_to_string(t.path("m.usda")).unwrap();
    for id in ["UsdPreviewSurface", "UsdUVTexture", "UsdPrimvarReader_float2", "familyName = \"materialBind\"", "def GeomSubset ", "texCoord2f[] primvars:st"] {
        assert!(text.contains(id), "missing {id}");
    }
    assert_eq!(std::fs::read(t.path("m_body_color.png")).unwrap(), png(), "sibling texture written next to the layer");
}

// ------------------------------------------------------------------ USDZ

fn u16le(b: &[u8], o: usize) -> usize {
    usize::from(u16::from_le_bytes([b[o], b[o + 1]]))
}
fn u32le(b: &[u8], o: usize) -> usize {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize
}

#[test]
fn usdz_layout_follows_the_spec() {
    let t = Tmp::new("z");
    let p = t.path("pkg.usdz");
    export(&textured(), &p);
    let b = std::fs::read(&p).unwrap();
    let mut off = 0;
    let mut names = Vec::new();
    while b[off..].starts_with(usdz::ZIP_MAGIC) {
        let flags = u16le(&b, off + 6);
        let method = u16le(&b, off + 8);
        let size = u32le(&b, off + 18);
        assert_eq!(size, u32le(&b, off + 22), "stored: compressed size = size");
        let (n, e) = (u16le(&b, off + 26), u16le(&b, off + 28));
        let name = String::from_utf8(b[off + 30..off + 30 + n].to_vec()).unwrap();
        let data = off + 30 + n + e;
        assert_eq!(method, 0, "{name}: entries are stored");
        assert_eq!(flags & 0x8, 0, "{name}: no data descriptor");
        assert_eq!(flags & 0x1, 0, "{name}: not encrypted");
        assert_eq!(data % 64, 0, "{name}: data is 64-byte aligned");
        names.push(name);
        off = data + size;
    }
    assert!(names[0].ends_with(".usda"), "the layer is the first entry: {names:?}");
    assert!(names.iter().any(|n| n.starts_with("textures/tex_") && n.ends_with(".png")), "{names:?}");
    assert_eq!(usdz::read(&b).unwrap().compressed.len(), 0);
}

#[test]
fn exports_are_deterministic() {
    let (t1, t2) = (Tmp::new("det"), Tmp::new("det"));
    for s in [textured(), fixture("quadruped_skeleton")] {
        for ext in ["usda", "usdc", "usdz"] {
            let (a, b) = (t1.path(&format!("x.{ext}")), t2.path(&format!("x.{ext}")));
            export(&s, &a);
            export(&s, &b);
            assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap(), "{ext}: two exports differ");
        }
    }
}

// ------------------------------------------------------------------ foreign files

const ZUP_CM: &str = r#"#usda 1.0
(
    defaultPrim = "World"
    metersPerUnit = 0.01
    upAxis = "Z"
)

def Xform "World"
{
    double3 xformOp:translate = (0, 0, 200)
    uniform token[] xformOpOrder = ["xformOp:translate"]

    def Mesh "Quad"
    {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(0, 0, 0), (100, 0, 0), (100, 0, 100), (0, 0, 100)]
    }

    def SkelRoot "Rig"
    {
        def Skeleton "Skel"
        {
            uniform token[] joints = ["a", "a/b"]
            uniform matrix4d[] bindTransforms = [( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ), ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 50, 1) )]
            uniform matrix4d[] restTransforms = [( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ), ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 50, 1) )]
        }
    }
}
"#;

#[test]
fn z_up_centimetres_are_converted_to_y_up_metres() {
    let t = Tmp::new("zup");
    let out = import(&t.write("zup.usda", ZUP_CM));
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    assert!(codes(&out.report).contains(&"USD_SPACE_CONVERTED"), "{}", out.report.to_text());
    assert!(codes(&out.report).contains(&"USD_MESH_TRIANGULATED"));
    let s = &out.scene;
    let world = s.nodes.iter().find(|n| n.name == "World").unwrap();
    assert!(close(world.local.t.map(|x| x as f32), [0.0, 2.0, 0.0]), "Z 200 cm -> Y 2 m: {:?}", world.local.t);
    let quad = &s.meshes[0];
    assert_eq!(quad.indices.len(), 6);
    let want = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
    for w in want {
        assert!(quad.positions.iter().any(|p| close(*p, w)), "{w:?} in {:?}", quad.positions);
    }
    let bones = &s.skeletons[0].bones;
    assert_eq!(bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert!(close(bones[1].rest_local.t.map(|x| x as f32), [0.0, 0.5, 0.0]), "{:?}", bones[1].rest_local.t);
    assert_eq!(s.source_metadata.source_up_axis, Some(bw_math::UpAxis::Z));
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(0.01));

    // Unauthored metersPerUnit means centimetres, and says so.
    let out = import(&t.write("nounits.usda", ZUP_CM.replace("    metersPerUnit = 0.01\n", "")));
    assert!(codes(&out.report).contains(&"USD_UNITS_FALLBACK"), "{}", out.report.to_text());
    assert!(close(out.scene.nodes.iter().find(|n| n.name == "World").unwrap().local.t.map(|x| x as f32), [0.0, 2.0, 0.0]));
}

/// `morph_cube_blender_cm.usda` is Blender 5.3's USD export of our own
/// `morph_cube.glb` in centimetres (Z-up, a x100 root scale, a DomeLight, a
/// joint-less skeleton driving the blend shapes) with no Bonewrite data.
#[test]
fn blender_usd_export_imports_like_the_original() {
    let src = fixture("morph_cube");
    let out = import(&fixtures().join("morph_cube_blender_cm.usda"));
    let text = out.report.to_text();
    assert!(!out.report.has_errors(), "{text}");
    let c = codes(&out.report);
    for code in ["USD_SPACE_CONVERTED", "USD_UV_FLIPPED", "USD_PRIM_UNSUPPORTED"] {
        assert!(c.contains(&code), "{code}: {text}");
    }
    assert!(!c.contains(&"USD_RIG_DATA_RESTORED"), "no Bonewrite data in a Blender file");
    let s = &out.scene;
    assert_eq!(s.meshes.len(), 1);
    let (a, b) = (&src.meshes[0], &s.meshes[0]);
    assert_eq!(a.indices.len(), b.indices.len(), "same triangles");
    assert_eq!(a.blend_shapes.iter().map(|x| &x.name).collect::<Vec<_>>(), b.blend_shapes.iter().map(|x| &x.name).collect::<Vec<_>>());
    // World-space rest positions: through the skin when Blender bound one.
    let node_world = |sc: &IrScene, mesh: u32| {
        let mut n = sc.nodes.iter().find(|n| n.mesh == Some(mesh));
        let mut m = bw_math::IDENTITY;
        while let Some(x) = n {
            m = bw_math::mat4_mul(&x.local.to_mat4(), &m);
            n = x.parent.and_then(|p| sc.nodes.iter().find(|y| y.id == p));
        }
        m
    };
    let src_world = node_world(&src, src.meshes[0].id);
    let world = |m: &bw_ir::IrMesh, v: usize| -> [f32; 3] {
        let p = m.positions[v].map(f64::from);
        let p = if m.skin.is_none() { bw_math::mat4_transform_point(&src_world, p) } else { p };
        let q = match &m.skin {
            Some(k) => {
                let mut acc = [0.0; 3];
                for i in &k.influences_per_vertex[v] {
                    let r = bw_math::mat4_transform_point(&k.inverse_bind_matrices[i.bone_index as usize], p);
                    let sk = s.skeletons.iter().find(|x| x.id == k.skeleton).unwrap();
                    let mut w = sk.bones[i.bone_index as usize].bind_local.to_mat4();
                    let mut j = sk.bones[i.bone_index as usize].parent_index;
                    while j >= 0 {
                        w = bw_math::mat4_mul(&sk.bones[j as usize].bind_local.to_mat4(), &w);
                        j = sk.bones[j as usize].parent_index;
                    }
                    let owner = s.nodes.iter().find(|n| n.skeleton == Some(sk.id)).map(|n| n.id);
                    let mut o = bw_math::IDENTITY;
                    let mut n = owner.and_then(|id| s.nodes.iter().find(|n| n.id == id));
                    while let Some(x) = n {
                        o = bw_math::mat4_mul(&x.local.to_mat4(), &o);
                        n = x.parent.and_then(|p| s.nodes.iter().find(|y| y.id == p));
                    }
                    let r = bw_math::mat4_transform_point(&bw_math::mat4_mul(&o, &w), r);
                    for k in 0..3 {
                        acc[k] += r[k] * f64::from(i.weight);
                    }
                }
                acc
            }
            None => p,
        };
        q.map(|x| x as f32)
    };
    for v in 0..a.positions.len() {
        let pa = world(a, v);
        assert!((0..b.positions.len()).any(|u| close(world(b, u), pa)), "glTF vertex {pa:?} missing from the Blender USD import");
    }
    // Deltas live in the mesh's own space, like its points: once the rigid
    // skin's scale (Blender's x100 root) is applied they keep their size.
    let len = |d: [f32; 3]| (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let sub = |x: [f32; 3], y: [f32; 3]| [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
    let far = (1..b.positions.len()).max_by(|&i, &j| len(sub(b.positions[i], b.positions[0])).total_cmp(&len(sub(b.positions[j], b.positions[0])))).unwrap();
    let scale = len(sub(world(b, far), world(b, 0))) / len(sub(b.positions[far], b.positions[0]));
    for (x, y) in a.blend_shapes.iter().zip(&b.blend_shapes) {
        let mx = |s: &bw_ir::IrBlendShape| s.position_deltas.iter().map(|d| len(*d)).fold(0.0, f32::max);
        assert!((mx(x) - mx(y) * scale).abs() < 1e-4, "{}: {} vs {} x {scale}", x.name, mx(x), mx(y));
    }
    // And the foreign scene survives our own USD round trip.
    let t = Tmp::new("blender");
    let rt = round_trip(&reg(), s, &t.path("again.usda"), &DiffOptions::default()).unwrap();
    assert!(rt.is_lossless(), "{}", rt.to_text());
}

#[test]
fn local_composition_arcs_are_followed_and_others_reported() {
    let t = Tmp::new("comp");
    t.write(
        "part.usda",
        "#usda 1.0\n(\n    defaultPrim = \"Part\"\n)\n\ndef Xform \"Part\"\n{\n    def Mesh \"Tri\"\n    {\n        int[] faceVertexCounts = [3]\n        int[] faceVertexIndices = [0, 1, 2]\n        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]\n    }\n}\n",
    );
    let root = "#usda 1.0\n(\n    metersPerUnit = 1\n    upAxis = \"Y\"\n)\n\ndef Xform \"World\"\n{\n    def \"Local\" (\n        prepend references = @./part.usda@\n    )\n    {\n    }\n    def \"Remote\" (\n        prepend payload = @https://example.com/asset.usda@\n    )\n    {\n    }\n    def \"Missing\" (\n        prepend references = @./nope.usda@\n    )\n    {\n    }\n}\n";
    let out = import(&t.write("root.usda", root));
    let text = out.report.to_text();
    assert!(!out.report.has_errors(), "{text}");
    assert!(out.scene.meshes.iter().any(|m| m.indices.len() == 3), "the referenced mesh arrives: {text}");
    let c = codes(&out.report);
    assert!(c.contains(&"USD_COMPOSITION_FLATTENED"), "{text}");
    let unsupported: Vec<_> = out.report.entries.iter().filter(|e| e.code == "USD_COMPOSITION_UNSUPPORTED").collect();
    assert!(unsupported.iter().any(|e| e.message.contains("payload") && e.message.contains("https://example.com/asset.usda")), "{text}");
    assert!(out.report.entries.iter().any(|e| e.code == "USD_COMPOSITION_UNRESOLVED" && e.message.contains("nope.usda")), "{text}");
}

/// Each pxr-written `.usdc` imports to the same scene as the `.usda` pxr
/// saved from the same stage (ADR-0075 oracle), with the same report apart
/// from the Crate notice.
#[test]
fn usdc_imports_like_the_usda_pxr_saved() {
    let dir = fixtures().join("usdc");
    for (bin, text) in [
        ("skinned_anim.usdc", "skinned_anim.usda"),
        ("hierarchy.usdc", "hierarchy.usda"),
        ("textured.usdz", "textured_usda/textured.usda"),
        ("values_default.usdc", "values_default.usda"),
    ] {
        let a = import(&dir.join(bin));
        let b = import(&dir.join(text));
        let d = bw_roundtrip::diff_scenes(&b.scene, &a.scene, &DiffOptions::default());
        assert!(d.is_empty(), "{bin}: {} differences, first {:?}", d.len(), d.iter().take(5).collect::<Vec<_>>());
        let ca: Vec<_> = codes(&a.report).into_iter().filter(|c| *c != "USD_USDC_LAYER").collect();
        assert_eq!(ca, codes(&b.report), "{bin}:\n{}\n--\n{}", a.report.to_text(), b.report.to_text());
        assert!(codes(&a.report).contains(&"USD_USDC_LAYER"), "{bin}");
    }
    let s = import(&dir.join("skinned_anim.usdc")).scene;
    assert!(!s.skeletons.is_empty() && !s.animations.is_empty() && s.meshes.iter().any(|m| !m.blend_shapes.is_empty()), "skinned fixture content");
}

/// A `.usdc` export holds the same layer as the `.usda` export: both
/// import to one scene, with the same export and import reports.
#[test]
fn usdc_export_matches_usda_export() {
    let t = Tmp::new("usdc_x");
    for s in [textured(), fixture("skinned_blend4"), fixture("morph_cube")] {
        let (a, c) = (t.path("x.usda"), t.path("x.usdc"));
        let (ra, rc) = (export(&s, &a), export(&s, &c));
        assert_eq!(codes(&ra), codes(&rc), "{}\n--\n{}", ra.to_text(), rc.to_text());
        let bytes = std::fs::read(&c).unwrap();
        assert!(bytes.starts_with(b"PXR-USDC\x00\x08\x00"), "Crate 0.8.0");
        let (ia, ic) = (import(&a), import(&c));
        let d = bw_roundtrip::diff_scenes(&ia.scene, &ic.scene, &DiffOptions::default());
        assert!(d.is_empty(), "{} differences, first {:?}", d.len(), d.first());
        let cc: Vec<_> = codes(&ic.report).into_iter().filter(|c| *c != "USD_USDC_LAYER").collect();
        assert_eq!(codes(&ia.report), cc);
        let ta = usda::parse(&std::fs::read(&a).unwrap()).unwrap();
        let d = crate::usdc::tests::diff_layers(&usdc::parse(&bytes).unwrap().layer, &ta);
        assert!(d.is_empty(), "{}", d.join("\n"));
    }
}

#[test]
fn bad_usdc_versions_and_broken_layers_fail_clearly() {
    let t = Tmp::new("usdc");
    // Crate 0.0.0: well formed bootstrap, unsupported version (ADR-0075).
    let mut bytes = USDC_MAGIC.to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 0, 0, 8, 0, 0]);
    bytes.resize(128, 0);
    for name in ["a.usdc", "a.usd"] {
        let report = plugin_err(reg().import(&t.write(name, &bytes), OpOptions::default()));
        let e = report.entries.iter().find(|e| e.code == "USD_USDC_VERSION_UNSUPPORTED").unwrap_or_else(|| panic!("{}", report.to_text()));
        assert!(e.message.contains("0.0.0") && e.message.contains("not supported"), "{}", e.message);
    }
    // A supported version with a table of contents outside the file.
    bytes[9] = 8;
    bytes[16..24].copy_from_slice(&1_000_000u64.to_le_bytes());
    let report = plugin_err(reg().import(&t.write("c.usdc", &bytes), OpOptions::default()));
    assert!(codes(&report).contains(&"USD_PARSE_ERROR"), "{}", report.to_text());
    let report = plugin_err(reg().import(&t.write("bad.usda", "#usda 1.0\ndef Xform \"A\" {"), OpOptions::default()));
    assert!(codes(&report).contains(&"USD_PARSE_ERROR"), "{}", report.to_text());
    let report = plugin_err(reg().import(&t.write("bad.usdz", b"PK\x03\x04garbage"), OpOptions::default()));
    assert!(codes(&report).contains(&"USD_USDZ_INVALID"), "{}", report.to_text());
}
