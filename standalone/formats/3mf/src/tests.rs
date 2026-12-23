//! fmt_3mf tests through the real plugin host. Every package is built in
//! memory with the `zip` writer (fixed timestamps, so bytes are stable).

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::IrScene;
use bw_math::{Mat4, mat4_mul, mat4_transform_point};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::io::Write;
use std::path::{Path, PathBuf};

const NS: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/><Default Extension="png" ContentType="image/png"/></Types>"#;
const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

fn forced(json: Option<&str>) -> OpOptions {
    OpOptions { plugin_id: Some(PLUGIN_ID.into()), options_json: json.map(str::to_string), ..Default::default() }
}

fn import(p: &Path) -> ImportOutcome {
    reg().import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn import_err(p: &Path, json: Option<&str>) -> (i32, FidelityReport) {
    match reg().import(p, forced(json)) {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_3mf_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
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

// ------------------------------------------------------------------ builders

/// A ZIP with the given entries, deflated, fixed timestamps.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).last_modified_time(zip::DateTime::default());
    for (name, data) in entries {
        w.start_file(*name, o).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// (name, decompressed bytes) of every entry, in archive order.
fn zip_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..z.len())
        .map(|i| {
            let mut f = z.by_index(i).unwrap();
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut data).unwrap();
            (f.name().unwrap().into_owned(), data)
        })
        .collect()
}

/// A conforming package around one root model part plus extra entries.
fn package(model: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let mut e: Vec<(&str, &[u8])> = vec![("[Content_Types].xml", CONTENT_TYPES.as_bytes()), ("_rels/.rels", RELS.as_bytes()), ("3D/3dmodel.model", model.as_bytes())];
    e.extend_from_slice(extra);
    zip_of(&e)
}

fn model(unit: &str, extra_ns: &str, resources: &str, build: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="{unit}" xml:lang="en-US" xmlns="{NS}"{extra_ns}><resources>{resources}</resources><build>{build}</build></model>"#)
}

fn mesh_xml(v: &[[f64; 3]], t: &[[u32; 3]]) -> String {
    let mut s = String::from("<mesh><vertices>");
    for p in v {
        s.push_str(&format!(r#"<vertex x="{}" y="{}" z="{}"/>"#, p[0], p[1], p[2]));
    }
    s.push_str("</vertices><triangles>");
    for i in t {
        s.push_str(&format!(r#"<triangle v1="{}" v2="{}" v3="{}"/>"#, i[0], i[1], i[2]));
    }
    s.push_str("</triangles></mesh>");
    s
}

/// Axis-aligned box from the origin to `size`, outward-facing CCW.
fn box_mesh(size: [f64; 3]) -> String {
    let [x, y, z] = size;
    let v = [[0.0, 0.0, 0.0], [x, 0.0, 0.0], [x, y, 0.0], [0.0, y, 0.0], [0.0, 0.0, z], [x, 0.0, z], [x, y, z], [0.0, y, z]];
    let t = [[0, 2, 1], [0, 3, 2], [4, 5, 6], [4, 6, 7], [0, 1, 5], [0, 5, 4], [1, 2, 6], [1, 6, 5], [2, 3, 7], [2, 7, 6], [3, 0, 4], [3, 4, 7]];
    mesh_xml(&v, &t)
}

fn object(id: u32, name: Option<&str>, body: &str) -> String {
    match name {
        Some(n) => format!(r#"<object id="{id}" name="{n}" type="model">{body}</object>"#),
        None => format!(r#"<object id="{id}" type="model">{body}</object>"#),
    }
}

fn write_pkg(tag: &str, bytes: &[u8]) -> (Tmp, PathBuf) {
    let t = Tmp::new(tag);
    let p = t.write("t.3mf", bytes);
    (t, p)
}

fn import_bytes(tag: &str, bytes: &[u8]) -> ImportOutcome {
    let (_t, p) = write_pkg(tag, bytes);
    import(&p)
}

fn err_bytes(tag: &str, bytes: &[u8], json: Option<&str>) -> (i32, FidelityReport) {
    let (_t, p) = write_pkg(tag, bytes);
    import_err(&p, json)
}

/// World matrix of node `i` (parents first).
fn world(s: &IrScene, i: usize) -> Mat4 {
    let n = &s.nodes[i];
    let l = n.local.to_mat4();
    match n.parent {
        Some(p) => mat4_mul(&world(s, s.nodes.iter().position(|m| m.id == p).unwrap()), &l),
        None => l,
    }
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
}

fn f64v(p: [f32; 3]) -> [f64; 3] {
    p.map(f64::from)
}

// ------------------------------------------------------------------ fixture

/// `assets/fixtures/parts_plate.3mf`: a base plate, a peg and a wedge, and
/// a "peg pair" assembly instancing the peg twice through components.
/// Our own deterministic geometry, released under MIT OR Apache-2.0.
fn parts_plate() -> Vec<u8> {
    let wedge = mesh_xml(&[[0.0, 0.0, 0.0], [20.0, 0.0, 0.0], [0.0, 10.0, 0.0], [0.0, 0.0, 15.0]], &[[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]]);
    let resources = [
        object(1, Some("base plate"), &box_mesh([80.0, 60.0, 4.0])),
        object(2, Some("peg"), &box_mesh([6.0, 6.0, 20.0])),
        object(3, Some("wedge"), &wedge),
        object(4, Some("peg pair"), r#"<components><component objectid="2"/><component objectid="2" transform="1 0 0 0 1 0 0 0 1 12 0 0"/></components>"#),
    ]
    .concat();
    let build = concat!(
        r#"<item objectid="1"/>"#,
        r#"<item objectid="4" transform="1 0 0 0 1 0 0 0 1 10 10 4"/>"#,
        r#"<item objectid="3" transform="0 1 0 -1 0 0 0 0 1 60 20 4"/>"#,
    );
    let mut m = model("millimeter", "", &resources, build);
    m = m.replace(
        "<resources>",
        r#"<metadata name="Title">Parts plate</metadata><metadata name="Designer">Bonewrite</metadata><metadata name="LicenseTerms">MIT OR Apache-2.0</metadata><resources>"#,
    );
    package(&m, &[])
}

#[test]
fn fixture_is_current_and_imports() {
    let path = fixtures().join("parts_plate.3mf");
    let bytes = parts_plate();
    if std::env::var_os("BW_BLESS").is_some() {
        std::fs::write(&path, &bytes).unwrap();
    }
    // Compared by entry, not by byte: the zip crate records the host system
    // in each central directory entry, so Windows and Linux write different
    // bytes for the same package.
    let committed = std::fs::read(&path).expect("fixture missing: run with BW_BLESS=1");
    assert_eq!(zip_entries(&committed), zip_entries(&bytes), "parts_plate.3mf is stale: run with BW_BLESS=1");
    let out = import(&path);
    let s = &out.scene;
    assert_eq!(s.meshes.len(), 3);
    assert_eq!(s.nodes.len(), 5, "plate, pair + 2 pegs, wedge");
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["base plate", "peg pair", "peg", "peg", "wedge"]);
    assert_eq!(s.nodes[2].mesh, s.nodes[3].mesh);
    assert_eq!(s.nodes[2].parent, Some(s.nodes[1].id));
    assert_eq!(s.extensions.data["3mf:metadata"]["Title"], "Parts plate");
    assert!(entry(&out.report, "3MF_READ").message.contains("5 node(s)"));
    assert!(!out.report.entries.iter().any(|e| e.category == Category::Error));
}

// ------------------------------------------------------------------ mapping

#[test]
fn minimal_cube() {
    let m = model("millimeter", "", &object(1, Some("cube"), &box_mesh([10.0, 20.0, 30.0])), r#"<item objectid="1"/>"#);
    let out = import_bytes("cube", &package(&m, &[]));
    let s = &out.scene;
    assert_eq!(s.meshes.len(), 1);
    assert_eq!(s.meshes[0].positions.len(), 8);
    assert_eq!(s.meshes[0].indices.len(), 36);
    assert!(s.meshes[0].normals.is_empty() && s.meshes[0].uvs.is_empty());
    assert_eq!(s.nodes.len(), 1);
    assert_eq!(s.nodes[0].name, "cube");
    assert_eq!(s.nodes[0].mesh, Some(s.meshes[0].id));
    assert!(s.skeletons.is_empty());
    assert_eq!(s.source_metadata.format.as_deref(), Some("3mf"));
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(1e-3));
    let r = &out.report;
    assert_eq!(entry(r, "3MF_READ").category, Category::Read);
    assert!(entry(r, "3MF_READ").message.contains("8 vertices, 12 triangles"));
    assert_eq!(entry(r, "3MF_AXES").category, Category::Converted);
    assert_eq!(entry(r, "3MF_UNITS").category, Category::Converted);
    assert_eq!(entry(r, "3MF_LANGUAGE_DROPPED").category, Category::Dropped);
}

#[test]
fn units_scale_to_metres() {
    for (unit, scale) in [("millimeter", 1e-3), ("inch", 0.0254), ("micron", 1e-6), ("centimeter", 1e-2), ("foot", 0.3048), ("meter", 1.0)] {
        let m = model(unit, "", &object(1, None, &mesh_xml(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[[0, 1, 2]])), r#"<item objectid="1"/>"#);
        let out = import_bytes("unit", &package(&m, &[]));
        let p = out.scene.meshes[0].positions[1];
        assert!((f64::from(p[0]) - scale).abs() < 1e-7 * scale, "{unit}: {p:?}");
        assert_eq!(out.scene.source_metadata.source_unit_scale_meters, Some(scale));
    }
    let m = model("parsec", "", &object(1, None, &box_mesh([1.0; 3])), r#"<item objectid="1"/>"#);
    let (code, r) = err_bytes("badunit", &package(&m, &[]), None);
    assert_eq!(code, RIG_ERR_FORMAT);
    assert_eq!(entry(&r, "3MF_UNIT").category, Category::Error);
}

#[test]
fn z_up_becomes_y_up() {
    let v = [[0.0, 0.0, 0.0], [1.0, 2.0, 3.0], [0.0, 0.0, 1.0]];
    let m = model("meter", "", &object(1, None, &mesh_xml(&v, &[[0, 1, 2]])), r#"<item objectid="1"/>"#);
    let out = import_bytes("axes", &package(&m, &[]));
    let p = &out.scene.meshes[0].positions;
    assert_eq!(f64v(p[1]), [1.0, 3.0, -2.0], "(x, y, z) -> (x, z, -y)");
    assert_eq!(f64v(p[2]), [0.0, 1.0, 0.0], "3MF up (+Z) is canonical up (+Y)");
    assert_eq!(out.scene.source_metadata.source_up_axis, Some(bw_math::UpAxis::Z));
    assert_eq!(entry(&out.report, "3MF_UNITS").category, Category::Read);
}

#[test]
fn row_vector_transform_translation_and_rotation() {
    // 90° about +Z (row-vector: x-axis row (0 1 0), y-axis row (-1 0 0)), then +(10, 20, 30) mm.
    let v = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let m = model("millimeter", "", &object(1, None, &mesh_xml(&v, &[[0, 1, 2]])), r#"<item objectid="1" transform="0 1 0 -1 0 0 0 0 1 10 20 30"/>"#);
    let out = import_bytes("xf", &package(&m, &[]));
    let s = &out.scene;
    let w = world(s, 0);
    let q = |i: usize| mat4_transform_point(&w, f64v(s.meshes[0].positions[i]));
    // 3MF world: (1,0,0) -> (10,21,30) mm; (0,1,0) -> (9,20,30) mm; Y-up = (x, z, -y).
    assert!(close(q(0), [0.010, 0.030, -0.020]), "{:?}", q(0));
    assert!(close(q(1), [0.010, 0.030, -0.021]), "{:?}", q(1));
    assert!(close(q(2), [0.009, 0.030, -0.020]), "{:?}", q(2));
    let n = &s.nodes[0].local;
    assert!(close(n.s, [1.0; 3]));
    assert!(!has(&out.report, "3MF_SHEAR") && !has(&out.report, "3MF_MIRRORED"));
}

#[test]
fn shear_and_mirror_are_reported() {
    let m = model(
        "millimeter",
        "",
        &object(1, None, &box_mesh([1.0; 3])),
        r#"<item objectid="1" transform="1 0.5 0 0 1 0 0 0 1 0 0 0"/><item objectid="1" transform="-1 0 0 0 1 0 0 0 1 0 0 0"/>"#,
    );
    let out = import_bytes("shear", &package(&m, &[]));
    assert_eq!(entry(&out.report, "3MF_SHEAR").category, Category::Approximated);
    assert_eq!(entry(&out.report, "3MF_MIRRORED").category, Category::Warning);
}

#[test]
fn components_nested_and_shared() {
    let res = [
        object(1, Some("leaf"), &box_mesh([1.0; 3])),
        object(2, Some("mid"), r#"<components><component objectid="1" transform="1 0 0 0 1 0 0 0 1 0 0 5"/></components>"#),
        object(3, Some("top"), r#"<components><component objectid="2" transform="1 0 0 0 1 0 0 0 1 100 0 0"/><component objectid="1"/></components>"#),
    ]
    .concat();
    let m = model("millimeter", "", &res, r#"<item objectid="3"/><item objectid="1" transform="1 0 0 0 1 0 0 0 1 0 50 0"/>"#);
    let out = import_bytes("comp", &package(&m, &[]));
    let s = &out.scene;
    assert_eq!(s.meshes.len(), 1, "one mesh per object, shared by every instance");
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["top", "mid", "leaf", "leaf", "leaf"]);
    assert!(s.nodes.iter().filter(|n| n.name == "leaf").all(|n| n.mesh == Some(s.meshes[0].id)));
    assert!(s.nodes[0].mesh.is_none() && s.nodes[1].mesh.is_none());
    assert_eq!(s.nodes[1].parent, Some(s.nodes[0].id));
    assert_eq!(s.nodes[2].parent, Some(s.nodes[1].id));
    assert_eq!(s.nodes[4].parent, None);
    // top -> mid (+100 x) -> leaf (+5 z): origin at (100, 0, 5) mm -> Y-up (0.1, 0.005, 0).
    let o = mat4_transform_point(&world(s, 2), [0.0; 3]);
    assert!(close(o, [0.1, 0.005, 0.0]), "{o:?}");
    let o = mat4_transform_point(&world(s, 4), [0.0; 3]);
    assert!(close(o, [0.0, 0.0, -0.05]), "{o:?}");
    assert!(entry(&out.report, "3MF_READ").message.contains("(1 shared by several nodes)"));
}

#[test]
fn component_cycle_and_missing_object_are_errors() {
    let res = [
        object(1, None, r#"<components><component objectid="2"/></components>"#),
        object(2, None, r#"<components><component objectid="1"/></components>"#),
    ]
    .concat();
    let (code, r) = err_bytes("cycle", &package(&model("millimeter", "", &res, r#"<item objectid="1"/>"#), &[]), None);
    assert_eq!(code, RIG_ERR_FORMAT);
    assert_eq!(entry(&r, "3MF_COMPONENT_CYCLE").category, Category::Error);

    let res = object(1, None, r#"<components><component objectid="9"/></components>"#);
    let (_, r) = err_bytes("missing", &package(&model("millimeter", "", &res, r#"<item objectid="1"/><item objectid="7"/>"#), &[]), None);
    assert!(r.entries.iter().filter(|e| e.code == "3MF_MISSING_OBJECT").count() == 2, "{}", r.to_text());
}

#[test]
fn prusaslicer_vendor_names() {
    let res = [object(1, None, &box_mesh([1.0; 3])), object(2, None, r#"<components><component objectid="1"/></components>"#), object(3, None, &box_mesh([2.0; 3]))].concat();
    let m = model("millimeter", r#" xmlns:slic3rpe="http://schemas.slic3r.org/3mf/2017/06""#, &res, r#"<item objectid="2" printable="1"/><item objectid="3"/>"#);
    let cfg = br#"<?xml version="1.0" encoding="UTF-8"?>
<config><object id="2" instances_count="1"><metadata type="object" key="name" value="elbowpeg.stl"/><volume firstid="0" lastid="11"><metadata type="volume" key="volume_type" value="ModelPart"/></volume></object></config>"#;
    let out = import_bytes("prusa", &package(&m, &[("Metadata/Slic3r_PE_model.config", cfg), ("Metadata/Slic3r_PE.config", b"; generated by PrusaSlicer")]));
    let names: Vec<&str> = out.scene.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["elbowpeg.stl", "object 1", "object 3"]);
    let r = &out.report;
    assert_eq!(entry(r, "3MF_VENDOR_NAMES").category, Category::Converted);
    assert_eq!(entry(r, "3MF_GENERATED_NAMES").category, Category::Converted);
    assert!(entry(r, "3MF_VENDOR_SETTINGS_DROPPED").message.contains("PrusaSlicer"));
    assert!(entry(r, "3MF_VENDOR_FILES_DROPPED").message.contains("Metadata/Slic3r_PE.config"));
    assert!(entry(r, "3MF_ATTRIBUTES_DROPPED").message.contains("item@printable"));
    assert!(!has(r, "3MF_VENDOR_VOLUME_TYPES"));
}

#[test]
fn dropped_data_is_reported() {
    let tri_with_props = r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/><vertex x="0" y="0" z="1"/></vertices><triangles><triangle v1="0" v2="2" v3="1" pid="5" p1="0"/><triangle v1="0" v2="1" v3="3" v:flag="x"/><triangle v1="1" v2="1" v3="3"/></triangles><b:beamlattice radius="1"/></mesh>"#;
    let res = [
        r##"<basematerials id="5"><base name="red" displaycolor="#FF0000"/></basematerials>"##.to_string(),
        r##"<m:colorgroup id="6"><m:color color="#00FF00"/></m:colorgroup>"##.to_string(),
        format!(r#"<object id="1" name="a" pid="5" pindex="0" s:slicestackid="3" partnumber="X1">{tri_with_props}<metadatagroup><metadata name="note">n</metadata></metadatagroup></object>"#),
        r#"<object id="2" name="support" type="support"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>"#.to_string(),
        object(3, Some("unused"), &box_mesh([1.0; 3])),
        r#"<v:extra/>"#.to_string(),
    ]
    .concat();
    let ns = r#" xmlns:m="http://schemas.microsoft.com/3dmanufacturing/material/2015/02" xmlns:b="http://schemas.microsoft.com/3dmanufacturing/beamlattice/2017/02" xmlns:s="http://schemas.microsoft.com/3dmanufacturing/slice/2015/07" xmlns:v="urn:example:vendor""#;
    let mut m = model("millimeter", ns, &res, r#"<item objectid="1"/><item objectid="2"/>"#);
    m = m.replace("<resources>", r#"<metadata name="Title">T &amp; U</metadata><metadata name="Title">dup</metadata><metadata name="Designer" preserve="1"></metadata><!-- c --><resources>"#);
    let out = import_bytes("drop", &package(&m, &[("Metadata/thumbnail.png", b"\x89PNG"), ("Metadata/notes.xml", b"<x/>"), ("3D/Textures/t.png", b"\x89PNG"), ("misc/readme.txt", b"hi")]));
    let r = &out.report;
    let dropped = |c: &str| assert_eq!(entry(r, c).category, Category::Dropped, "{c}");
    for c in [
        "3MF_MATERIALS_DROPPED",
        "3MF_TRIANGLE_PROPERTIES_DROPPED",
        "3MF_BEAM_LATTICE_DROPPED",
        "3MF_SLICES_DROPPED",
        "3MF_ELEMENTS_DROPPED",
        "3MF_ATTRIBUTES_DROPPED",
        "3MF_PARTNUMBERS_DROPPED",
        "3MF_OBJECT_METADATA_DROPPED",
        "3MF_METADATA_ATTRIBUTES_DROPPED",
        "3MF_XML_COMMENTS_DROPPED",
        "3MF_THUMBNAILS_DROPPED",
        "3MF_VENDOR_FILES_DROPPED",
        "3MF_TEXTURES_DROPPED",
        "3MF_PARTS_DROPPED",
        "3MF_UNREFERENCED_OBJECTS",
        "3MF_DEGENERATE_TRIANGLES",
        "3MF_LANGUAGE_DROPPED",
    ] {
        dropped(c);
    }
    assert!(entry(r, "3MF_MATERIALS_DROPPED").message.contains("basematerials"));
    assert!(entry(r, "3MF_MATERIALS_DROPPED").message.contains("m:colorgroup"));
    assert!(entry(r, "3MF_ATTRIBUTES_DROPPED").message.contains("triangle@v:flag"));
    assert!(entry(r, "3MF_UNKNOWN_NAMESPACES").message.contains("urn:example:vendor"));
    assert_eq!(entry(r, "3MF_OBJECT_TYPE").category, Category::Warning);
    assert!(entry(r, "3MF_OBJECT_TYPE").message.contains("support"));
    assert_eq!(entry(r, "3MF_METADATA_DUPLICATE").category, Category::Warning);
    assert_eq!(entry(r, "3MF_METADATA").category, Category::Converted);
    let md = &out.scene.extensions.data["3mf:metadata"];
    assert_eq!(md["Title"], "T & U");
    assert_eq!(md["Designer"], "");
    // The degenerate triangle is gone; the other two remain.
    assert_eq!(out.scene.meshes[0].indices.len(), 6);
    assert_eq!(out.scene.meshes.len(), 2, "the unreferenced object is not output");
}

#[test]
fn bad_indices_are_an_error_not_a_panic() {
    for tri in [r#"v1="0" v2="1" v3="99""#, r#"v1="0" v2="1""#, r#"v1="0" v2="-1" v3="2""#, r#"v1="0" v2="1" v3="4294967296""#] {
        let body = format!(r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle {tri}/></triangles></mesh>"#);
        let (code, r) = err_bytes("idx", &package(&model("millimeter", "", &object(1, Some("bad"), &body), r#"<item objectid="1"/>"#), &[]), None);
        assert_eq!(code, RIG_ERR_FORMAT);
        let e = entry(&r, "3MF_BAD_OBJECT");
        assert_eq!(e.category, Category::Error);
        assert!(e.message.contains("object 1 ('bad')"), "{}", e.message);
    }
    let body = r#"<mesh><vertices><vertex x="0" y="nan" z="0"/></vertices><triangles/></mesh>"#;
    let (_, r) = err_bytes("nan", &package(&model("millimeter", "", &object(1, None, body), r#"<item objectid="1"/>"#), &[]), None);
    assert!(entry(&r, "3MF_BAD_OBJECT").message.contains("invalid coordinate"));
    let (_, r) = err_bytes("tr", &package(&model("millimeter", "", &object(1, None, &box_mesh([1.0; 3])), r#"<item objectid="1" transform="1 0 0"/>"#), &[]), None);
    assert_eq!(entry(&r, "3MF_BAD_ITEM").category, Category::Error);
}

#[test]
fn missing_rels_falls_back_to_the_default_part() {
    let m = model("millimeter", "", &object(1, Some("c"), &box_mesh([1.0; 3])), r#"<item objectid="1"/>"#);
    let out = import_bytes("norels", &zip_of(&[("3D/3dmodel.model", m.as_bytes())]));
    assert_eq!(out.scene.meshes.len(), 1);
    assert_eq!(entry(&out.report, "3MF_RELS_MISSING").category, Category::Warning);
    assert_eq!(entry(&out.report, "3MF_CONTENT_TYPES_MISSING").category, Category::Warning);
    // A relationship to a part that does not exist is fatal.
    let rels = RELS.replace("/3D/3dmodel.model", "/3D/other.model");
    let (code, r) = err_bytes("norel", &zip_of(&[("_rels/.rels", rels.as_bytes()), ("3D/3dmodel.model", m.as_bytes())]), None);
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(entry(&r, "3MF_NO_MODEL").message.contains("3D/other.model"));
}

#[test]
fn production_paths_load_other_parts() {
    let sub = model("millimeter", "", &object(7, Some("sub"), &box_mesh([1.0; 3])), "");
    let root_res = r#"<object id="1" name="asm"><components><component objectid="7" p:path="/3D/sub.model" p:UUID="u1"/></components></object>"#;
    let ns = r#" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06" requiredextensions="p""#;
    let m = model("millimeter", ns, root_res, r#"<item objectid="1"/>"#);
    let out = import_bytes("prod", &package(&m, &[("3D/sub.model", sub.as_bytes())]));
    let names: Vec<&str> = out.scene.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["asm", "sub"]);
    assert_eq!(entry(&out.report, "3MF_UUIDS_DROPPED").category, Category::Dropped);
    assert!(entry(&out.report, "3MF_READ").message.contains("2 model part(s)"));
}

#[test]
fn unsupported_required_extension_is_refused() {
    let ns = r#" xmlns:b="http://schemas.microsoft.com/3dmanufacturing/beamlattice/2017/02" requiredextensions="b""#;
    let m = model("millimeter", ns, &object(1, None, &box_mesh([1.0; 3])), r#"<item objectid="1"/>"#);
    let (code, r) = err_bytes("req", &package(&m, &[]), None);
    assert_eq!(code, RIG_ERR_UNSUPPORTED);
    assert!(entry(&r, "3MF_REQUIRED_EXTENSION").message.contains("beam lattice"));
}

// ------------------------------------------------------------------ hostile

#[test]
fn truncated_zip_is_an_error() {
    let full = parts_plate();
    for len in [full.len() / 2, full.len() - 10, 30, 4] {
        let (code, r) = err_bytes("trunc", &full[..len], None);
        assert_eq!(code, RIG_ERR_FORMAT, "{len}");
        assert!(has(&r, "3MF_ZIP"), "{len}: {}", r.to_text());
    }
}

#[test]
fn zip_bomb_over_the_cap() {
    // 3 MiB of whitespace compresses to a few KiB; the cap is 1 MiB.
    let m = model("millimeter", "", &object(1, None, &box_mesh([1.0; 3])), r#"<item objectid="1"/>"#);
    let big = format!("{m}{}", " ".repeat(3 << 20));
    let bytes = package(&big, &[]);
    assert!(bytes.len() < 64 * 1024);
    let (code, r) = err_bytes("bomb", &bytes, Some(r#"{"max_uncompressed_mib":1}"#));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(entry(&r, "3MF_SIZE_LIMIT").message.contains("declares"), "{}", r.to_text());

    // The same entry with a lying (tiny) declared size: the capped reader stops it.
    let mut lying = bytes.clone();
    let declared = (big.len() as u32).to_le_bytes();
    let small = 100u32.to_le_bytes();
    let mut patched = 0;
    let mut i = 0;
    while i + 4 <= lying.len() {
        if lying[i..i + 4] == declared {
            lying[i..i + 4].copy_from_slice(&small);
            patched += 1;
        }
        i += 1;
    }
    assert_eq!(patched, 2, "local and central header");
    let (code, r) = err_bytes("liar", &lying, Some(r#"{"max_uncompressed_mib":1}"#));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(r.entries.iter().any(|e| e.category == Category::Error && (e.code == "3MF_SIZE_LIMIT" || e.code == "3MF_XML" || e.code == "3MF_ZIP")), "{}", r.to_text());
}

#[test]
fn not_a_zip() {
    let (code, r) = err_bytes("nozip", b"solid cube\nendsolid cube\n", None);
    assert_eq!(code, RIG_ERR_FORMAT);
    assert_eq!(entry(&r, "3MF_NOT_ZIP").category, Category::Error);
    // A ZIP without any model part.
    let (_, r) = err_bytes("empty", &zip_of(&[("readme.txt", b"x")]), None);
    assert!(has(&r, "3MF_NO_MODEL"));
}

#[test]
fn doctype_depth_and_bad_options_are_refused() {
    let m = format!("<?xml version=\"1.0\"?><!DOCTYPE model [<!ENTITY a \"aaaa\">]><model xmlns=\"{NS}\"/>");
    let (_, r) = err_bytes("dtd", &package(&m, &[]), None);
    assert!(has(&r, "3MF_DTD"));
    let deep = format!("<model xmlns=\"{NS}\"><resources>{}{}</resources></model>", "<x>".repeat(100), "</x>".repeat(100));
    let (_, r) = err_bytes("deep", &package(&deep, &[]), None);
    assert!(has(&r, "3MF_XML_DEPTH"));
    let (_, r) = err_bytes("xml", &package("<model><resources>", &[]), None);
    assert!(has(&r, "3MF_XML"));
    // The host validates options against the schema before the plugin runs.
    let (_t, p) = write_pkg("opt", &package(&deep, &[]));
    for bad in [r#"{"max_uncompressed_mib":0}"#, r#"{"max_uncompressed_mib":2048}"#, r#"{"other":1}"#] {
        assert!(matches!(reg().import(&p, forced(Some(bad))), Err(HostError::Options(_))), "{bad}");
    }
    // The plugin's own check backs the schema up.
    assert!(limits::Limits::from_options(r#"{"max_uncompressed_mib":0}"#).is_err());
    assert!(limits::Limits::from_options(r#"{"x":1}"#).is_err());
    assert!(limits::Limits::from_options("[]").is_err());
    assert_eq!(limits::Limits::from_options(r#"{"max_uncompressed_mib":2}"#).unwrap().total, 2 << 20);
}

#[test]
fn sniffing() {
    let pkg = parts_plate();
    assert_eq!(sniff(&pkg[..512.min(pkg.len())]), 90, "a 3D/ part name in the head");
    let opc = zip_of(&[("[Content_Types].xml", CONTENT_TYPES.as_bytes())]);
    assert_eq!(sniff(&opc), 50, "first entry [Content_Types].xml");
    let m = zip_of(&[("3D/3dmodel.model", b"<model/>")]);
    assert_eq!(sniff(&m[..m.len().min(512)]), 90);
    assert_eq!(sniff(&zip_of(&[("a.txt", b"x")])), 0);
    assert_eq!(sniff(b"solid x"), 0);
    assert_eq!(sniff(b""), 0);
}

#[test]
fn import_is_deterministic() {
    let path = fixtures().join("parts_plate.3mf");
    let (a, b) = (import(&path), import(&path));
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    assert_eq!(parts_plate(), parts_plate());
}
