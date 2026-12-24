//! fmt_ply tests through the real plugin host: the committed fixture, every
//! encoding and scalar type, lists and polygons, attributes, dropped data,
//! hostile input, export reports, round trips and determinism.

use super::*;
use crate::header::{Encoding, Header};
use bw_core::{Category, FidelityReport};
use bw_ir::{IrBlendShape, IrBone, IrMaterial, IrNode, IrScene, IrSkeleton};
use bw_math::Trs;
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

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
        let p = std::env::temp_dir().join(format!("bw_ply_{tag}_{}_{n}", std::process::id()));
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

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}
fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn import_bytes(bytes: &[u8]) -> Result<ImportOutcome, HostError> {
    let t = Tmp::new("imp");
    let p = t.write("m.ply", bytes);
    reg().import(&p, OpOptions::default())
}
fn ok(bytes: &[u8]) -> ImportOutcome {
    import_bytes(bytes).unwrap_or_else(|e| panic!("import failed: {e:?}"))
}
fn err_report(bytes: &[u8]) -> (i32, FidelityReport) {
    match import_bytes(bytes) {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected a plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}
fn assert_fails(bytes: &[u8], code: &str) {
    let (rc, r) = err_report(bytes);
    assert_eq!(rc, RIG_ERR_FORMAT);
    let e = entry(&r, code);
    assert_eq!(e.category, Category::Error, "{code}");
}

// ------------------------------------------------------------------ file builder

#[derive(Clone, Copy)]
enum D {
    S(&'static str),
    L(&'static str, &'static str),
}
struct El {
    name: &'static str,
    count: Option<u64>,
    props: Vec<(&'static str, D)>,
    /// rows -> properties -> values (a list property holds its items).
    rows: Vec<Vec<Vec<f64>>>,
}
impl El {
    fn new(name: &'static str, props: Vec<(&'static str, D)>, rows: Vec<Vec<Vec<f64>>>) -> Self {
        Self { name, count: None, props, rows }
    }
}

fn put(out: &mut Vec<u8>, ty: &str, v: f64, enc: Encoding) {
    if enc == Encoding::Ascii {
        out.extend_from_slice(format!("{v} ").as_bytes());
        return;
    }
    let le = enc == Encoding::Little;
    macro_rules! n {
        ($t:ty) => {
            out.extend_from_slice(&if le { (v as $t).to_le_bytes() } else { (v as $t).to_be_bytes() })
        };
    }
    match ty {
        "char" | "int8" => n!(i8),
        "uchar" | "uint8" => n!(u8),
        "short" | "int16" => n!(i16),
        "ushort" | "uint16" => n!(u16),
        "int" | "int32" => n!(i32),
        "uint" | "uint32" => n!(u32),
        "float" | "float32" => n!(f32),
        "double" | "float64" => n!(f64),
        other => panic!("test type {other}"),
    }
}

fn header_of(enc: Encoding, comments: &[&str], els: &[El]) -> String {
    let mut h = format!("ply\nformat {} 1.0\n", enc.keyword());
    for c in comments {
        h.push_str(&format!("{c}\n"));
    }
    for e in els {
        h.push_str(&format!("element {} {}\n", e.name, e.count.unwrap_or(e.rows.len() as u64)));
        for (n, d) in &e.props {
            match d {
                D::S(t) => h.push_str(&format!("property {t} {n}\n")),
                D::L(c, i) => h.push_str(&format!("property list {c} {i} {n}\n")),
            }
        }
    }
    h.push_str("end_header\n");
    h
}

fn build(enc: Encoding, comments: &[&str], els: &[El]) -> Vec<u8> {
    let mut out = header_of(enc, comments, els).into_bytes();
    for e in els {
        for row in &e.rows {
            for ((_, d), vals) in e.props.iter().zip(row) {
                match d {
                    D::S(t) => put(&mut out, t, vals[0], enc),
                    D::L(c, i) => {
                        put(&mut out, c, vals.len() as f64, enc);
                        vals.iter().for_each(|&v| put(&mut out, i, v, enc));
                    }
                }
            }
            if enc == Encoding::Ascii {
                out.push(b'\n');
            }
        }
    }
    out
}

const ENCODINGS: [Encoding; 3] = [Encoding::Ascii, Encoding::Little, Encoding::Big];
const TETRA: [[f64; 3]; 4] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
const TETRA_FACES: [[f64; 3]; 4] = [[0.0, 2.0, 1.0], [0.0, 1.0, 3.0], [1.0, 2.0, 3.0], [0.0, 3.0, 2.0]];

fn vertex_el(ty: &'static str, pts: &[[f64; 3]]) -> El {
    El::new(
        "vertex",
        vec![("x", D::S(ty)), ("y", D::S(ty)), ("z", D::S(ty))],
        pts.iter().map(|p| p.iter().map(|&v| vec![v]).collect()).collect(),
    )
}
fn face_el(cty: &'static str, ity: &'static str, faces: &[&[f64]]) -> El {
    El::new("face", vec![("vertex_indices", D::L(cty, ity))], faces.iter().map(|f| vec![f.to_vec()]).collect())
}
fn tetra_faces() -> Vec<&'static [f64]> {
    TETRA_FACES.iter().map(|f| &f[..]).collect()
}
fn tetra(enc: Encoding) -> Vec<u8> {
    build(enc, &[], &[vertex_el("float", &TETRA), face_el("uchar", "int", &tetra_faces())])
}

fn parse_all(bytes: &[u8]) -> Result<parse::Parsed, header::PlyError> {
    let h: Header = header::parse(bytes)?;
    parse::parse(bytes, &h)
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_requires_the_ply_line() {
    assert_eq!(sniff(b"ply\nformat ascii 1.0\n"), 100);
    assert_eq!(sniff(b"ply\r\nformat"), 100);
    assert_eq!(sniff(b"plyx\n"), 0);
    assert_eq!(sniff(b"solid cube"), 0);
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 0);
    assert_eq!(sniff(b""), 0);
}

// ------------------------------------------------------------------ fixture

#[test]
fn fixture_vertex_colors_imports_everything_it_carries() {
    let out = ok(&std::fs::read(fixtures().join("vertex_colors.ply")).unwrap());
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(!r.has_errors(), "{}", r.to_text());
    assert_eq!(s.meshes.len(), 1);
    assert_eq!(s.nodes.len(), 1);
    assert!(s.skeletons.is_empty() && s.materials.is_empty());
    let m = &s.meshes[0];
    assert_eq!(m.name, "m");
    assert_eq!(m.positions.len(), 5);
    assert_eq!(m.indices, vec![0, 1, 2, 0, 2, 3, 1, 4, 2], "quad fan + triangle");
    assert_eq!(m.normals.len(), 5);
    assert_eq!(m.normals[0], [0.0, 0.0, 1.0]);
    assert_eq!(m.uvs.len(), 1);
    assert_eq!(m.uvs[0][3], [0.0, 0.0], "v flipped: t = 1 -> 0");
    assert_eq!(m.uvs[0][0], [0.0, 1.0], "v flipped: t = 0 -> 1");
    assert_eq!(m.colors.len(), 1);
    assert_eq!(m.colors[0][0], [1.0, 0.0, 0.0, 1.0]);
    assert!((m.colors[0][3][3] - 128.0 / 255.0).abs() < 1e-7);
    assert_eq!(m.submeshes.len(), 1);
    assert_eq!((m.submeshes[0].start, m.submeshes[0].count, m.submeshes[0].material), (0, 9, None));
    assert_eq!(s.source_metadata.format.as_deref(), Some("ply"));
    for (code, cat) in [
        ("PLY_UNITS_ASSUMED", Category::Warning),
        ("PLY_AXES_ASSUMED", Category::Warning),
        ("PLY_POLYGONS_TRIANGULATED", Category::Approximated),
        ("PLY_UV_FLIPPED", Category::Converted),
        ("PLY_COLORS_READ", Category::Read),
        ("PLY_COMMENTS", Category::Read),
        ("PLY_OBJ_INFO", Category::Read),
        ("PLY_READ", Category::Read),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}");
    }
    assert!(entry(r, "PLY_COMMENTS").message.contains("Released under MIT OR Apache-2.0"));
    assert!(entry(r, "PLY_OBJ_INFO").message.contains("generator: hand written"));
    assert!(entry(r, "PLY_POLYGONS_TRIANGULATED").message.starts_with("1 polygon(s)"));
    assert!(!has(r, "PLY_PROPERTY_DROPPED") && !has(r, "PLY_ELEMENT_DROPPED"));
}

// ------------------------------------------------------------------ encodings and types

#[test]
fn every_encoding_gives_the_same_mesh() {
    let outs: Vec<_> = ENCODINGS.iter().map(|&e| ok(&tetra(e))).collect();
    for (o, e) in outs.iter().zip(ENCODINGS) {
        let m = &o.scene.meshes[0];
        assert_eq!(m.positions, TETRA.map(|p| p.map(|v| v as f32)).to_vec(), "{e:?}");
        assert_eq!(m.indices.len(), 12);
        assert!(!o.report.has_errors());
        assert!(entry(&o.report, "PLY_READ").message.starts_with(e.keyword()), "{e:?}");
    }
    assert_eq!(outs[0].scene.meshes, outs[1].scene.meshes);
    assert_eq!(outs[1].scene.meshes, outs[2].scene.meshes);
}

#[test]
fn crlf_headers_and_ascii_body_are_accepted() {
    let text = "ply\r\nformat ascii 1.0\r\nelement vertex 3\r\nproperty float x\r\nproperty float y\r\nproperty float z\r\nelement face 1\r\nproperty list uchar int vertex_indices\r\nend_header\r\n0 0 0\r\n1 0 0\r\n0 1 0\r\n3 0 1 2\r\n";
    let o = ok(text.as_bytes());
    assert_eq!(o.scene.meshes[0].indices, vec![0, 1, 2]);
}

#[test]
fn every_scalar_type_reads_for_positions_in_every_encoding() {
    let types = [
        ("char", 3.0),
        ("uchar", 4.0),
        ("short", -5.0),
        ("ushort", 6.0),
        ("int", -7.0),
        ("uint", 8.0),
        ("float", 1.5),
        ("double", -2.25),
        ("int8", 9.0),
        ("uint8", 10.0),
        ("int16", 11.0),
        ("uint16", 12.0),
        ("int32", 13.0),
        ("uint32", 14.0),
        ("float32", 0.5),
        ("float64", 0.25),
    ];
    for (ty, v) in types {
        for enc in ENCODINGS {
            let bytes = build(enc, &[], &[vertex_el(ty, &[[v, v + 1.0, v + 2.0]]), face_el("uchar", "int", &[])]);
            let o = ok(&bytes);
            assert_eq!(o.scene.meshes[0].positions, vec![[v as f32, (v + 1.0) as f32, (v + 2.0) as f32]], "{ty} {enc:?}");
        }
    }
}

#[test]
fn every_list_count_and_index_type_reads() {
    for cty in ["uchar", "char", "short", "ushort", "int", "uint", "uint8", "int32"] {
        for ity in ["uchar", "ushort", "uint", "int", "short", "char", "uint16", "int32"] {
            for enc in ENCODINGS {
                let bytes = build(enc, &[], &[vertex_el("float", &TETRA), face_el(cty, ity, &[&[0.0, 1.0, 2.0], &[1.0, 2.0, 3.0]])]);
                assert_eq!(ok(&bytes).scene.meshes[0].indices, vec![0, 1, 2, 1, 2, 3], "{cty}/{ity} {enc:?}");
            }
        }
    }
}

#[test]
fn vertex_index_alias_and_preference() {
    let alias = El::new("face", vec![("vertex_index", D::L("uchar", "int"))], vec![vec![vec![0.0, 1.0, 2.0]]]);
    let o = ok(&build(Encoding::Little, &[], &[vertex_el("float", &TETRA), alias]));
    assert_eq!(o.scene.meshes[0].indices, vec![0, 1, 2]);
    assert!(entry(&o.report, "PLY_READ").message.contains("'vertex_index'"));

    let both = El::new(
        "face",
        vec![("vertex_index", D::L("uchar", "int")), ("vertex_indices", D::L("uchar", "int"))],
        vec![vec![vec![0.0, 1.0, 2.0], vec![1.0, 2.0, 3.0]]],
    );
    let o = ok(&build(Encoding::Ascii, &[], &[vertex_el("float", &TETRA), both]));
    assert_eq!(o.scene.meshes[0].indices, vec![1, 2, 3], "vertex_indices wins");
    let d = entry(&o.report, "PLY_PROPERTY_DROPPED");
    assert!(d.message.contains("face property 'vertex_index'") && d.message.contains("count 1"), "{}", d.message);
}

#[test]
fn vertex_element_may_follow_the_faces() {
    let bytes = build(Encoding::Little, &[], &[face_el("uchar", "int", &tetra_faces()), vertex_el("float", &TETRA)]);
    assert_eq!(ok(&bytes).scene.meshes[0].indices.len(), 12);
    // ... and a bad index is still caught.
    let bad = build(Encoding::Little, &[], &[face_el("uchar", "int", &[&[0.0, 1.0, 9.0]]), vertex_el("float", &TETRA)]);
    assert_fails(&bad, "PLY_BAD_INDEX");
}

// ------------------------------------------------------------------ polygons

#[test]
fn polygons_are_fan_triangulated_and_short_faces_dropped() {
    let pts = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 1.0, 0.0]];
    let faces: [&[f64]; 4] = [&[0.0, 1.0, 2.0, 3.0, 4.0], &[0.0, 1.0], &[2.0], &[0.0, 1.0, 2.0]];
    for enc in ENCODINGS {
        let o = ok(&build(enc, &[], &[vertex_el("float", &pts), face_el("uchar", "uint", &faces)]));
        let m = &o.scene.meshes[0];
        assert_eq!(m.indices, vec![0, 1, 2, 0, 2, 3, 0, 3, 4, 0, 1, 2], "{enc:?}");
        let a = entry(&o.report, "PLY_POLYGONS_TRIANGULATED");
        assert_eq!(a.category, Category::Approximated);
        assert!(a.message.contains("1 polygon(s)") && a.message.contains("3 triangle(s)"), "{}", a.message);
        let d = entry(&o.report, "PLY_DEGENERATE_FACES");
        assert_eq!(d.category, Category::Dropped);
        assert!(d.message.starts_with("2 face(s)"));
    }
}

#[test]
fn repeated_indices_are_kept_and_warned() {
    let o = ok(&build(Encoding::Ascii, &[], &[vertex_el("float", &TETRA), face_el("uchar", "int", &[&[0.0, 0.0, 1.0]])]));
    assert_eq!(o.scene.meshes[0].indices, vec![0, 0, 1]);
    assert_eq!(entry(&o.report, "PLY_REPEATED_INDEX").category, Category::Warning);
}

#[test]
fn no_faces_imports_points_with_a_warning() {
    let o = ok(&build(Encoding::Little, &[], &[vertex_el("float", &TETRA)]));
    let m = &o.scene.meshes[0];
    assert_eq!(m.positions.len(), 4);
    assert!(m.indices.is_empty() && m.submeshes.is_empty());
    assert_eq!(entry(&o.report, "PLY_NO_FACES").category, Category::Warning);
}

// ------------------------------------------------------------------ attributes

fn attr_el(extra: Vec<(&'static str, D)>, vals: Vec<f64>) -> El {
    let mut props = vec![("x", D::S("float")), ("y", D::S("float")), ("z", D::S("float"))];
    props.extend(extra);
    let mut row: Vec<Vec<f64>> = vec![vec![0.0], vec![0.0], vec![0.0]];
    row.extend(vals.into_iter().map(|v| vec![v]));
    El::new("vertex", props, vec![row])
}

#[test]
fn colours_of_every_supported_type_are_normalised() {
    let cases: [(&str, [f64; 4], [f32; 4]); 5] = [
        ("uchar", [255.0, 0.0, 51.0, 255.0], [1.0, 0.0, 0.2, 1.0]),
        ("ushort", [65535.0, 0.0, 32768.0, 65535.0], [1.0, 0.0, 0.5, 1.0]),
        ("uint", [4_294_967_295.0, 0.0, 0.0, 4_294_967_295.0], [1.0, 0.0, 0.0, 1.0]),
        ("float", [1.0, 0.25, 0.5, 0.75], [1.0, 0.25, 0.5, 0.75]),
        ("double", [0.0, 0.5, 1.0, 0.125], [0.0, 0.5, 1.0, 0.125]),
    ];
    for (ty, v, want) in cases {
        for enc in ENCODINGS {
            let el = attr_el(vec![("red", D::S(ty)), ("green", D::S(ty)), ("blue", D::S(ty)), ("alpha", D::S(ty))], v.to_vec());
            let o = ok(&build(enc, &[], &[el]));
            let c = o.scene.meshes[0].colors[0][0];
            for k in 0..4 {
                assert!((c[k] - want[k]).abs() < 1e-4, "{ty} {enc:?} channel {k}: {c:?}");
            }
        }
    }
}

#[test]
fn rgb_without_alpha_and_clamped_floats() {
    let el = attr_el(vec![("red", D::S("float")), ("green", D::S("float")), ("blue", D::S("float"))], vec![2.0, -1.0, 0.5]);
    let o = ok(&build(Encoding::Little, &[], &[el]));
    assert_eq!(o.scene.meshes[0].colors[0][0], [1.0, 0.0, 0.5, 1.0]);
    assert_eq!(entry(&o.report, "PLY_COLOR_CLAMPED").category, Category::Approximated);
    assert!(entry(&o.report, "PLY_COLORS_READ").message.contains("RGB (alpha 1)"));
}

#[test]
fn incomplete_or_signed_colours_are_dropped_with_names() {
    let el = attr_el(vec![("red", D::S("uchar")), ("green", D::S("uchar")), ("nx", D::S("float"))], vec![1.0, 2.0, 3.0]);
    let o = ok(&build(Encoding::Ascii, &[], &[el]));
    let m = &o.scene.meshes[0];
    assert!(m.colors.is_empty() && m.normals.is_empty());
    let dropped: Vec<&str> = o.report.entries.iter().filter(|e| e.code == "PLY_PROPERTY_DROPPED").map(|e| e.message.as_str()).collect();
    for name in ["'red'", "'green'", "'nx'"] {
        assert!(dropped.iter().any(|m| m.contains(name)), "{name} in {dropped:?}");
    }
    let el = attr_el(vec![("red", D::S("char")), ("green", D::S("char")), ("blue", D::S("char"))], vec![1.0, 2.0, 3.0]);
    let o = ok(&build(Encoding::Ascii, &[], &[el]));
    assert!(o.scene.meshes[0].colors.is_empty());
    assert!(o.report.entries.iter().any(|e| e.message.contains("signed integer colour type")));
}

#[test]
fn normals_import_and_uv_name_variants() {
    for (a, b) in [("s", "t"), ("u", "v"), ("texture_u", "texture_v"), ("texture_s", "texture_t")] {
        let el = attr_el(
            vec![("nx", D::S("float")), ("ny", D::S("float")), ("nz", D::S("float")), (a, D::S("float")), (b, D::S("double"))],
            vec![0.0, 1.0, 0.0, 0.25, 0.75],
        );
        let o = ok(&build(Encoding::Big, &[], &[el]));
        let m = &o.scene.meshes[0];
        assert_eq!(m.normals, vec![[0.0, 1.0, 0.0]]);
        assert_eq!(m.uvs[0], vec![[0.25, 0.25]], "{a}/{b}: v = 1 - 0.75");
        assert!(entry(&o.report, "PLY_UV_FLIPPED").message.contains(&format!("{a}/{b}")));
    }
}

#[test]
fn only_the_first_complete_uv_pair_is_used() {
    let el = attr_el(
        vec![("u", D::S("float")), ("v", D::S("float")), ("s", D::S("float")), ("t", D::S("float")), ("texture_u", D::S("float"))],
        vec![0.1, 0.2, 0.3, 0.4, 0.5],
    );
    let o = ok(&build(Encoding::Ascii, &[], &[el]));
    assert_eq!(o.scene.meshes[0].uvs[0].len(), 1);
    assert!((o.scene.meshes[0].uvs[0][0][0] - 0.3).abs() < 1e-6, "s/t has priority over u/v");
    let msgs: Vec<&str> = o.report.entries.iter().filter(|e| e.code == "PLY_PROPERTY_DROPPED").map(|e| e.message.as_str()).collect();
    assert!(msgs.iter().any(|m| m.contains("'u'") && m.contains("extra texture coordinate set")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("'texture_u'") && m.contains("incomplete")), "{msgs:?}");
}

// ------------------------------------------------------------------ dropped data

#[test]
fn unknown_elements_and_properties_are_reported_by_name_and_count() {
    for enc in ENCODINGS {
        let mut vertex = attr_el(vec![("confidence", D::S("float")), ("tags", D::L("uchar", "short"))], vec![0.5, 1.0]);
        vertex.rows[0][4] = vec![7.0, 8.0];
        let face = El::new(
            "face",
            vec![("vertex_indices", D::L("uchar", "int")), ("flags", D::S("uchar")), ("texcoord", D::L("uchar", "float"))],
            vec![vec![vec![0.0, 0.0, 0.0], vec![1.0], vec![0.0, 0.1, 0.2, 0.3, 0.4, 0.5]]],
        );
        let edge = El::new("edge", vec![("vertex1", D::S("int")), ("vertex2", D::S("int"))], vec![vec![vec![0.0], vec![1.0]], vec![vec![1.0], vec![2.0]]]);
        let material = El::new("material", vec![("ambient", D::L("uchar", "float"))], vec![vec![vec![1.0, 2.0, 3.0]]]);
        let mut bytes = build(enc, &["comment made by hand", "comment second"], &[vertex, face, edge, material]);
        // An unknown header keyword is kept, not fatal.
        let pos = bytes.windows(10).position(|w| w == b"end_header").unwrap();
        let mut patched = bytes[..pos].to_vec();
        patched.extend_from_slice(b"mystery_keyword 1 2\n");
        patched.extend_from_slice(&bytes[pos..]);
        bytes = patched;
        let o = ok(&bytes);
        let r = &o.report;
        assert!(!r.has_errors(), "{enc:?}\n{}", r.to_text());
        let all: String = r.entries.iter().filter(|e| e.category == Category::Dropped).map(|e| format!("{}: {}\n", e.code, e.message)).collect();
        for needle in [
            "vertex property 'confidence' (float) not imported (count 1)",
            "vertex property 'tags' (list uchar short) not imported (count 1)",
            "face property 'flags' (uchar) not imported (count 1)",
            "face property 'texcoord' (list uchar float) not imported (count 1)",
            "element 'edge' (properties: vertex1:int, vertex2:int) not imported (count 2)",
            "element 'material' (properties: ambient:list uchar float) not imported (count 1)",
            "mystery_keyword 1 2",
        ] {
            assert!(all.contains(needle), "{enc:?}: missing {needle:?} in\n{all}");
        }
        assert_eq!(entry(r, "PLY_ELEMENT_DROPPED").severity, bw_core::Severity::Medium);
        assert!(entry(r, "PLY_COMMENTS").message.contains("made by hand") && entry(r, "PLY_COMMENTS").message.contains("second"));
        assert_eq!(o.scene.meshes[0].indices, vec![0, 0, 0]);
    }
}

#[test]
fn duplicate_vertex_element_is_dropped_not_merged() {
    let bytes = build(Encoding::Ascii, &[], &[vertex_el("float", &TETRA), vertex_el("float", &TETRA[..2]), face_el("uchar", "int", &tetra_faces())]);
    let o = ok(&bytes);
    assert_eq!(o.scene.meshes[0].positions.len(), 4);
    assert!(entry(&o.report, "PLY_ELEMENT_DROPPED").message.starts_with("duplicate element 'vertex'"));
}

#[test]
fn trailing_data_is_reported() {
    let mut b = tetra(Encoding::Little);
    b.extend_from_slice(&[1, 2, 3]);
    assert!(entry(&ok(&b).report, "PLY_TRAILING_DATA").message.starts_with("3 byte(s)"));
    let mut a = tetra(Encoding::Ascii);
    a.extend_from_slice(b"\n  \n");
    assert!(!has(&ok(&a).report, "PLY_TRAILING_DATA"), "trailing whitespace is not data");
}

// ------------------------------------------------------------------ hostile and malformed input

#[test]
fn bad_headers_are_errors() {
    assert_fails(b"solid cube\n", "PLY_BAD_MAGIC");
    assert_fails(b"", "PLY_BAD_MAGIC");
    assert_fails(b"ply\nformat ascii 1.0\nelement vertex 1\n", "PLY_HEADER_UNTERMINATED");
    assert_fails(b"ply\nelement vertex 0\nend_header\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 2.0\nend_header\n", "PLY_UNSUPPORTED_VERSION");
    assert_fails(b"ply\nformat utf16 1.0\nend_header\n", "PLY_UNSUPPORTED_FORMAT");
    assert_fails(b"ply\nformat ascii 1.0\nproperty float x\nend_header\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nelement vertex lots\nend_header\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty quad x\nend_header\n0\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float x\nend_header\n0\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nelement face 1\nproperty list float int vertex_indices\nend_header\n1 0\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nformat ascii 1.0\nend_header\n", "PLY_BAD_HEADER");
    assert_fails(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nend_header\n0 0\n", "PLY_MISSING_POSITION");
    assert_fails(b"ply\nformat ascii 1.0\nelement face 0\nproperty list uchar int vertex_indices\nend_header\n", "PLY_NO_VERTEX_ELEMENT");
    let mut many = String::from("ply\nformat ascii 1.0\n");
    for i in 0..=header::MAX_ELEMENTS {
        many.push_str(&format!("element e{i} 0\n"));
    }
    many.push_str("end_header\n");
    assert_fails(many.as_bytes(), "PLY_BAD_HEADER");
    let huge = format!("ply\nformat ascii 1.0\ncomment {}\nend_header\n", "a".repeat(header::MAX_HEADER_BYTES));
    assert_fails(huge.as_bytes(), "PLY_HEADER_UNTERMINATED");
}

#[test]
fn bad_indices_are_errors_in_every_encoding() {
    for enc in ENCODINGS {
        for bad in [4.0, 100.0] {
            let bytes = build(enc, &[], &[vertex_el("float", &TETRA), face_el("uchar", "uint", &[&[0.0, 1.0, bad]])]);
            assert_fails(&bytes, "PLY_BAD_INDEX");
        }
    }
    let neg = build(Encoding::Little, &[], &[vertex_el("float", &TETRA), face_el("uchar", "int", &[&[0.0, 1.0, -1.0]])]);
    assert_fails(&neg, "PLY_BAD_INDEX");
    let neg = build(Encoding::Ascii, &[], &[vertex_el("float", &TETRA), face_el("uchar", "int", &[&[0.0, -2.0, 1.0]])]);
    assert_fails(&neg, "PLY_BAD_INDEX");
    // The message names the element and row.
    let bytes = build(Encoding::Ascii, &[], &[vertex_el("float", &TETRA), face_el("uchar", "uint", &[&[0.0, 1.0, 2.0], &[0.0, 1.0, 7.0]])]);
    let (_, r) = err_report(&bytes);
    assert!(entry(&r, "PLY_BAD_INDEX").message.contains("element 'face', row 1"), "{}", r.to_text());
}

#[test]
fn truncated_binary_is_an_error_at_every_cut() {
    for enc in [Encoding::Little, Encoding::Big] {
        let full = tetra(enc);
        let hdr = parse_all(&full).map(|_| header::parse(&full).unwrap().body_start).unwrap();
        for cut in hdr..full.len() {
            let r = parse_all(&full[..cut]);
            assert!(r.is_err(), "{enc:?} cut at {cut} of {} parsed", full.len());
        }
        assert_fails(&full[..full.len() - 1], "PLY_TRUNCATED");
    }
}

#[test]
fn truncated_ascii_is_an_error() {
    let full = tetra(Encoding::Ascii);
    let text = String::from_utf8(full).unwrap();
    let cut = text.trim_end().rsplit_once(' ').unwrap().0.to_string();
    assert_fails(cut.as_bytes(), "PLY_TRUNCATED");
}

#[test]
fn absurd_declared_counts_never_allocate_or_loop() {
    for enc in ENCODINGS {
        let mut els = vec![vertex_el("float", &TETRA), face_el("uchar", "int", &tetra_faces())];
        els[0].count = Some(4_000_000_000);
        assert_fails(&build(enc, &[], &els), "PLY_TRUNCATED");
        let mut els = vec![vertex_el("float", &TETRA), face_el("uchar", "int", &tetra_faces())];
        els[1].count = Some(u64::MAX);
        assert_fails(&build(enc, &[], &els), "PLY_TRUNCATED");
        // More vertices than the 32-bit index range (and than the file holds).
        let mut els = vec![vertex_el("float", &TETRA)];
        els[0].count = Some(u64::from(u32::MAX) + 1);
        let (_, r) = err_report(&build(enc, &[], &els));
        assert!(has(&r, "PLY_TRUNCATED") || has(&r, "PLY_TOO_MANY_VERTICES"));
    }
    // An unknown element with a huge count and no data.
    let mut el = El::new("edge", vec![("a", D::S("int"))], vec![]);
    el.count = Some(u64::MAX);
    assert_fails(&build(Encoding::Little, &[], &[vertex_el("float", &TETRA), el]), "PLY_TRUNCATED");
    // An element without properties may declare any count: nothing to read.
    let mut empty = El::new("marker", vec![], vec![]);
    empty.count = Some(u64::MAX);
    let o = ok(&build(Encoding::Little, &[], &[vertex_el("float", &TETRA), empty]));
    assert!(entry(&o.report, "PLY_ELEMENT_DROPPED").message.contains("count 18446744073709551615"));
}

#[test]
fn absurd_list_lengths_are_errors() {
    // Binary: the list claims 200 items but the file ends.
    let mut b = build(Encoding::Little, &[], &[vertex_el("float", &TETRA), face_el("uchar", "int", &[&[0.0, 1.0, 2.0]])]);
    let at = b.len() - 13;
    b[at] = 200;
    assert_fails(&b, "PLY_TRUNCATED");
    // A 32-bit count of four billion.
    let mut b = build(Encoding::Little, &[], &[vertex_el("float", &TETRA), face_el("uint", "int", &[&[0.0, 1.0, 2.0]])]);
    let at = b.len() - 16;
    b[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_fails(&b, "PLY_TRUNCATED");
    // ASCII: negative and oversized lengths.
    let text = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list int int vertex_indices\nend_header\n0 0 0\n";
    assert_fails(format!("{text}-3 0 0 0\n").as_bytes(), "PLY_BAD_VALUE");
    assert_fails(format!("{text}999999999 0 0 0\n").as_bytes(), "PLY_TRUNCATED");
}

#[test]
fn bad_values_are_errors() {
    let head = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nend_header\n";
    for body in ["0 0 abc", "0 0 nan", "0 inf 0", "0 0 1e999"] {
        assert_fails(format!("{head}{body}\n").as_bytes(), "PLY_BAD_VALUE");
    }
    // A double beyond f32 range is refused, not turned into infinity.
    let bytes = build(Encoding::Little, &[], &[vertex_el("double", &[[1e300, 0.0, 0.0]])]);
    assert_fails(&bytes, "PLY_BAD_VALUE");
    // Binary NaN.
    let bytes = build(Encoding::Big, &[], &[vertex_el("float", &[[f64::NAN, 0.0, 0.0]])]);
    assert_fails(&bytes, "PLY_BAD_VALUE");
    // Out-of-range integers for the declared type.
    let head = "ply\nformat ascii 1.0\nelement vertex 1\nproperty uchar x\nproperty float y\nproperty float z\nend_header\n";
    assert_fails(format!("{head}300 0 0\n").as_bytes(), "PLY_BAD_VALUE");
    assert_fails(format!("{head}-1 0 0\n").as_bytes(), "PLY_BAD_VALUE");
    assert_fails(format!("{head}1.5 0 0\n").as_bytes(), "PLY_BAD_VALUE");
}

#[test]
fn error_imports_report_nothing_as_success() {
    let (rc, r) = err_report(b"ply\nformat ascii 1.0\nelement vertex 2\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n");
    assert_eq!(rc, RIG_ERR_FORMAT);
    assert!(r.has_errors());
}

#[test]
fn parsing_never_panics_on_damaged_files() {
    let rich = |enc| {
        let mut v = attr_el(
            vec![("nx", D::S("float")), ("ny", D::S("float")), ("nz", D::S("float")), ("red", D::S("uchar")), ("green", D::S("uchar")), ("blue", D::S("uchar")), ("s", D::S("float")), ("t", D::S("float")), ("extra", D::L("uchar", "short"))],
            vec![0.0, 0.0, 1.0, 10.0, 20.0, 30.0, 0.5, 0.5, 1.0],
        );
        v.rows[0][11] = vec![1.0, 2.0];
        let rows = v.rows[0].clone();
        v.rows = vec![rows.clone(), rows.clone(), rows];
        let f = face_el("uchar", "int", &[&[0.0, 1.0, 2.0], &[0.0, 1.0, 2.0, 1.0]]);
        let e = El::new("edge", vec![("a", D::S("int"))], vec![vec![vec![1.0]]]);
        build(enc, &["comment x"], &[v, f, e])
    };
    let mut seed = 0x9E37_79B9u32;
    for enc in ENCODINGS {
        let full = rich(enc);
        assert!(parse_all(&full).is_ok(), "{enc:?} baseline");
        for cut in 0..full.len() {
            let _ = parse_all(&full[..cut]);
        }
        for i in 0..full.len() {
            for flip in [0xFFu8, 0x80, 0x01] {
                let mut d = full.clone();
                d[i] ^= flip;
                let _ = parse_all(&d);
            }
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let mut d = full.clone();
            d[i] = (seed >> 24) as u8;
            let _ = parse_all(&d);
        }
    }
}

// ------------------------------------------------------------------ export

fn export_to(scene: &IrScene, opts: Option<&str>) -> (Vec<u8>, FidelityReport) {
    let t = Tmp::new("exp");
    let p = t.0.join("out.ply");
    let out = reg().export(scene, &p, OpOptions { options_json: opts.map(str::to_string), ..Default::default() }).unwrap_or_else(|e| panic!("export failed: {e:?}"));
    (std::fs::read(&p).unwrap(), out.report)
}

fn fixture_scene() -> IrScene {
    ok(&std::fs::read(fixtures().join("vertex_colors.ply")).unwrap()).scene
}

#[test]
fn round_trip_in_every_encoding_is_exact() {
    let a = fixture_scene();
    for fmt in ["binary_little_endian", "binary_big_endian", "ascii"] {
        let (bytes, report) = export_to(&a, Some(&format!("{{\"format\":\"{fmt}\"}}")));
        assert!(bytes.starts_with(format!("ply\nformat {fmt} 1.0\n").as_bytes()), "{fmt}");
        assert!(!report.has_errors(), "{}", report.to_text());
        let b = ok(&bytes).scene;
        assert_eq!(a.meshes.len(), b.meshes.len());
        let (ma, mb) = (&a.meshes[0], &b.meshes[0]);
        assert_eq!(ma.positions, mb.positions, "{fmt}");
        assert_eq!(ma.normals, mb.normals, "{fmt}");
        assert_eq!(ma.uvs, mb.uvs, "{fmt}");
        assert_eq!(ma.colors, mb.colors, "{fmt}");
        assert_eq!(ma.indices, mb.indices, "{fmt}");
        assert_eq!(a.nodes.len(), b.nodes.len());
    }
}

#[test]
fn default_export_is_binary_little_endian() {
    let (bytes, report) = export_to(&fixture_scene(), None);
    assert!(bytes.starts_with(b"ply\nformat binary_little_endian 1.0\n"));
    // 5 vertices * (3+3+2 floats + 4 bytes) + 3 faces... (2 quad-fan triangles + 1) * 13
    let body = &bytes[bytes.windows(11).position(|w| w == b"end_header\n").unwrap() + 11..];
    assert_eq!(body.len(), 5 * (8 * 4 + 4) + 3 * 13);
    for code in ["PLY_UV_FLIPPED", "PLY_COLOR_QUANTISED", "PLY_UNITS_AXES"] {
        assert!(has(&report, code), "{code}");
    }
    assert_eq!(entry(&report, "PLY_COLOR_QUANTISED").category, Category::Approximated);
}

#[test]
fn export_is_deterministic() {
    let s = fixture_scene();
    for fmt in ["binary_little_endian", "binary_big_endian", "ascii"] {
        let o = Some(format!("{{\"format\":\"{fmt}\"}}"));
        let (a, ra) = export_to(&s, o.as_deref());
        let (b, rb) = export_to(&s, o.as_deref());
        assert_eq!(a, b, "{fmt}");
        assert_eq!(ra.entries, rb.entries);
    }
    // Import is deterministic as well.
    let bytes = tetra(Encoding::Ascii);
    assert_eq!(ok(&bytes).scene.meshes, ok(&bytes).scene.meshes);
}

#[test]
fn bad_export_options_are_rejected() {
    let t = Tmp::new("opt");
    let p = t.0.join("o.ply");
    let s = fixture_scene();
    for o in ["{\"format\":\"xml\"}", "{\"nope\":1}", "{\"format\":3}"] {
        let r = reg().export(&s, &p, OpOptions { options_json: Some(o.into()), ..Default::default() });
        assert!(matches!(r, Err(HostError::Options(_))), "{o}");
    }
    assert!(!p.exists());
}

#[test]
fn world_transforms_are_baked_and_mirroring_flips_winding() {
    let mut s = ok(&tetra(Encoding::Little)).scene;
    s.nodes[0].local = Trs { t: [1.0, 2.0, 3.0], r: [0.0, 0.0, 0.0, 1.0], s: [2.0, 2.0, 2.0] };
    let (bytes, r) = export_to(&s, Some("{\"format\":\"ascii\"}"));
    assert!(has(&r, "PLY_TRANSFORMS_BAKED") && !has(&r, "PLY_WINDING_FLIPPED"));
    let b = ok(&bytes).scene;
    assert_eq!(b.meshes[0].positions[1], [3.0, 2.0, 3.0]);
    assert_eq!(b.meshes[0].positions[3], [1.0, 2.0, 5.0]);
    assert_eq!(b.meshes[0].indices, s.meshes[0].indices);

    // Mirror in X, with a parent: world = parent * local.
    let mut s = fixture_scene();
    let child = s.nodes[0].clone();
    let root = IrNode { id: 7, name: "root".into(), parent: None, local: Trs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: [-1.0, 1.0, 1.0] }, mesh: None, skeleton: None, tags: vec![], visible: true };
    s.nodes = vec![root, IrNode { parent: Some(7), ..child }];
    let (bytes, r) = export_to(&s, None);
    assert_eq!(entry(&r, "PLY_WINDING_FLIPPED").category, Category::Converted);
    let b = ok(&bytes).scene;
    let (ma, mb) = (&s.meshes[0], &b.meshes[0]);
    assert_eq!(mb.positions[1], [-1.0, 0.0, 0.0]);
    assert_eq!(&mb.indices[..3], &[ma.indices[0], ma.indices[2], ma.indices[1]]);
    assert_eq!(mb.normals[0], [0.0, 0.0, 1.0], "an X mirror leaves a +Z normal pointing outwards");
}

#[test]
fn normals_follow_non_uniform_scale() {
    let mut s = fixture_scene();
    s.meshes[0].normals = vec![[1.0, 1.0, 0.0]; 5];
    s.nodes[0].local = Trs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: [2.0, 1.0, 1.0] };
    let (bytes, _) = export_to(&s, None);
    let n = ok(&bytes).scene.meshes[0].normals[0];
    // Inverse transpose of diag(2,1,1) applied to (1,1,0) is (0.5,1,0), normalised.
    let len = (0.25f64 + 1.0).sqrt();
    assert!((f64::from(n[0]) - 0.5 / len).abs() < 1e-6 && (f64::from(n[1]) - 1.0 / len).abs() < 1e-6, "{n:?}");
}

#[test]
fn several_meshes_merge_with_offset_indices() {
    let mut s = fixture_scene();
    let mut m2 = s.meshes[0].clone();
    m2.id = 1;
    m2.name = "second".into();
    s.meshes.push(m2);
    s.nodes.push(IrNode { id: 1, name: "n2".into(), parent: None, local: Trs { t: [10.0, 0.0, 0.0], ..Trs::default() }, mesh: Some(1), skeleton: None, tags: vec![], visible: true });
    let (bytes, r) = export_to(&s, None);
    assert!(has(&r, "PLY_MESHES_MERGED"));
    let b = ok(&bytes).scene;
    let m = &b.meshes[0];
    assert_eq!(m.positions.len(), 10);
    assert_eq!(m.positions[5], [10.0, 0.0, 0.0]);
    assert_eq!(m.indices.len(), 18);
    assert_eq!(&m.indices[9..12], &[5, 6, 7]);
    assert_eq!(m.colors[0].len(), 10);
}

#[test]
fn a_mesh_shared_by_two_nodes_is_written_twice() {
    let mut s = fixture_scene();
    s.nodes.push(IrNode { id: 1, name: "again".into(), parent: None, local: Trs { t: [0.0, 5.0, 0.0], ..Trs::default() }, mesh: Some(0), skeleton: None, tags: vec![], visible: true });
    let (bytes, r) = export_to(&s, None);
    assert_eq!(entry(&r, "PLY_INSTANCES_BAKED").category, Category::Converted);
    assert_eq!(ok(&bytes).scene.meshes[0].positions.len(), 10);
}

#[test]
fn unplaced_mesh_is_written_and_warned() {
    let mut s = fixture_scene();
    s.nodes.clear();
    let (bytes, r) = export_to(&s, None);
    assert_eq!(entry(&r, "PLY_MESH_WITHOUT_NODE").category, Category::Warning);
    assert_eq!(ok(&bytes).scene.meshes[0].positions.len(), 5);
}

#[test]
fn attributes_missing_on_some_meshes_are_dropped_and_reported() {
    let mut s = fixture_scene();
    let mut m2 = s.meshes[0].clone();
    m2.id = 1;
    m2.normals.clear();
    m2.colors.clear();
    s.meshes.push(m2);
    s.nodes.push(IrNode { id: 1, name: "n2".into(), parent: None, local: Trs::default(), mesh: Some(1), skeleton: None, tags: vec![], visible: true });
    let (bytes, r) = export_to(&s, Some("{\"format\":\"ascii\"}"));
    for (code, what) in [("PLY_NORMALS_PARTIAL", "normals"), ("PLY_COLORS_PARTIAL", "vertex colours")] {
        let e = entry(&r, code);
        assert_eq!(e.category, Category::Dropped);
        assert!(e.message.starts_with(what), "{}", e.message);
    }
    assert!(!has(&r, "PLY_UVS_PARTIAL"));
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(!text.contains("property float nx") && !text.contains("property uchar red") && text.contains("property float s"));
    assert_eq!(ok(&bytes).scene.meshes[0].positions.len(), 10);
}

#[test]
fn everything_ply_cannot_carry_is_reported_dropped() {
    let mut s = fixture_scene();
    {
        let m = &mut s.meshes[0];
        m.uvs.push(m.uvs[0].clone());
        m.colors.push(m.colors[0].clone());
        m.tangents = vec![[1.0, 0.0, 0.0, 1.0]; 5];
        m.blend_shapes.push(IrBlendShape { name: "smile".into(), position_deltas: vec![[0.0; 3]; 5], normal_deltas: None, default_weight: 0.0 });
        m.submeshes[0].material = Some(0);
        m.skin = Some(bw_ir::IrSkinBinding { skeleton: 0, influences_per_vertex: vec![vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }]; 5], inverse_bind_matrices: vec![bw_math::IDENTITY] });
    }
    s.materials.push(IrMaterial { name: "skin".into(), base_color: [1.0; 4], metallic: 0.0, roughness: 1.0, ..IrMaterial::default() });
    s.skeletons.push(IrSkeleton { id: 0, name: "rig".into(), bones: vec![IrBone::new(0, -1, "root", Trs::default(), 1.0), IrBone::new(1, 0, "tip", Trs::default(), 1.0)], root_count: 1 });
    s.nodes[0].skeleton = Some(0);
    s.extensions.data.insert("x:thing".into(), serde_json::json!({"a": 1}));
    let (bytes, r) = export_to(&s, None);
    for (code, text) in [
        ("PLY_SKELETON_DROPPED", "1 skeleton"),
        ("PLY_BONES_DROPPED", "2 bone"),
        ("PLY_SKIN_DROPPED", "1 skinned"),
        ("PLY_MORPHS_DROPPED", "1 morph"),
        ("PLY_MATERIALS_DROPPED", "1 material"),
        ("PLY_UV_SETS_DROPPED", "1 additional UV"),
        ("PLY_COLOR_SETS_DROPPED", "1 additional colour"),
        ("PLY_TANGENTS_DROPPED", "1 mesh"),
        ("PLY_EXTENSIONS_DROPPED", "1 extension"),
        ("PLY_SKELETON_NODES_DROPPED", "1 node"),
    ] {
        let e = entry(&r, code);
        assert_eq!(e.category, Category::Dropped, "{code}");
        assert!(e.message.starts_with(text), "{code}: {}", e.message);
    }
    assert_eq!(entry(&r, "PLY_SKIN_DROPPED").severity, bw_core::Severity::High);
    // The geometry still round-trips.
    assert_eq!(ok(&bytes).scene.meshes[0].positions.len(), 5);
}

#[test]
fn export_without_a_mesh_or_with_bad_data_is_blocked() {
    let t = Tmp::new("blocked");
    let p = t.0.join("o.ply");
    let r = reg().export(&IrScene::default(), &p, OpOptions::default());
    match r {
        Err(HostError::ExportBlocked { report }) => assert_eq!(entry(&report, "PLY_NO_MESH").category, Category::Error),
        other => panic!("expected blocked, got {:?}", other.map(|o| o.report.to_text())),
    }
    assert!(!p.exists());

    // Forcing past the pre-flight still never writes a bad file.
    let mut s = fixture_scene();
    s.meshes[0].indices[0] = 99;
    let r = reg().export(&s, &p, OpOptions::default());
    assert!(matches!(r, Err(HostError::ExportBlocked { .. })), "{:?}", r.map(|o| o.report.to_text()));
    let r = reg().export(&s, &p, OpOptions { force: true, ..Default::default() });
    assert!(matches!(r, Err(HostError::Plugin { code: RIG_ERR_FORMAT, .. })));
    assert!(!p.exists());
}

#[test]
fn exported_files_are_valid_for_the_importer_in_every_encoding_with_plain_meshes() {
    let s = ok(&tetra(Encoding::Ascii)).scene;
    for fmt in ["binary_little_endian", "binary_big_endian", "ascii"] {
        let (bytes, r) = export_to(&s, Some(&format!("{{\"format\":\"{fmt}\"}}")));
        assert!(!has(&r, "PLY_UV_FLIPPED") && !has(&r, "PLY_COLOR_QUANTISED"), "no attributes, no conversions");
        let b = ok(&bytes).scene;
        assert_eq!(b.meshes[0].positions, s.meshes[0].positions);
        assert_eq!(b.meshes[0].indices, s.meshes[0].indices);
        assert!(b.meshes[0].normals.is_empty() && b.meshes[0].uvs.is_empty() && b.meshes[0].colors.is_empty());
    }
}

#[test]
fn ascii_floats_round_trip_exactly() {
    let mut s = ok(&tetra(Encoding::Little)).scene;
    s.meshes[0].positions[1] = [0.1, 1.0e-7, 12345.678];
    s.meshes[0].positions[2] = [-1.0e20, 3.4028235e38, f32::MIN_POSITIVE];
    let (bytes, _) = export_to(&s, Some("{\"format\":\"ascii\"}"));
    assert_eq!(ok(&bytes).scene.meshes[0].positions, s.meshes[0].positions);
}

#[test]
fn manifest_matches_the_entry() {
    let m = bw_plugin_host::manifest::PluginManifest::parse(MANIFEST).unwrap();
    assert_eq!(m.id, PLUGIN_ID);
    let r = reg();
    let p = r.get(PLUGIN_ID).unwrap();
    assert!(p.has_importer() && p.has_exporter());
}
