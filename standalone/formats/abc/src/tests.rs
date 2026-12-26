//! Unit tests (ADR-0063): Ogawa container and Alembic archive parsing on a
//! synthetic archive built here, time sampling, xform op composition, the
//! schema mapping through the real plugin host, HDF5 detection,
//! truncated / corrupted input (errors, never panics), determinism, and the
//! Blender 5.3 fixtures checked against what Blender's own Alembic importer
//! read from them (`*.blender.json`, written by `dump_blender.py`).

use super::archive::{Archive, MetaData, Pod, PropType, SamplingKind, TimeSampling, f16_to_f32, parse_indexed_metadata, parse_time_samplings};
use super::ogawa::{self, Child, Error, Ogawa};
use super::*;
use bw_ir::{AnimPath, AnimTarget, IrScene};
use bw_math::{Mat4, mat4_inverse, mat4_mul, zup_to_yup};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use serde_json::Value as J;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ helpers

fn samples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/conformance/tests/samples/abc")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

fn import_opts(p: &Path, options: &str) -> ImportOutcome {
    let op = OpOptions { options_json: Some(options.to_string()), ..OpOptions::default() };
    reg().import(p, op).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn import(p: &Path) -> ImportOutcome {
    import_opts(p, "{}")
}

fn codes(o: &ImportOutcome) -> Vec<&str> {
    o.report.entries.iter().map(|e| e.code.as_str()).collect()
}

fn has(o: &ImportOutcome, code: &str) -> bool {
    codes(o).contains(&code)
}

fn message(o: &ImportOutcome, code: &str) -> String {
    o.report.entries.iter().find(|e| e.code == code).map(|e| e.message.clone()).unwrap_or_default()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_abc_{tag}_{}_{n}", std::process::id()));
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

fn close(a: &[f64], b: &[f64], eps: f64) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() <= eps)
}

// ------------------------------------------------------------------ synthetic archive (production writer)

use super::archive::Pod as P;
use super::ogawa_write::{DATA, Kind, Leaf, Obj, Og, Prop, Writer};

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn f64s(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn i32s(v: &[i32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn leaf(w: &mut Writer, kind: Kind, pod: P, extent: u8, ts: u32, samples: &[Vec<u8>]) -> Leaf {
    let mut l = w.leaf(kind, pod, extent, ts).unwrap();
    for s in samples {
        w.sample(&mut l, s).unwrap();
    }
    l
}
fn lprop(name: &str, meta: &str, l: Leaf) -> Prop {
    Prop::leaf(name, meta.to_string(), l)
}
fn obj(name: &str, meta: &str, props: Vec<Prop>, kids: Vec<Obj>) -> Obj {
    Obj { name: name.into(), meta: meta.into(), props, kids }
}

/// Time sampling table bytes (`WriteTimeSampling` layout) for parser tests.
fn time_samplings_block(ts: &[(u32, f64, Vec<f64>)]) -> Vec<u8> {
    let mut b = Vec::new();
    for (max, tpc, times) in ts {
        b.extend_from_slice(&max.to_le_bytes());
        b.extend_from_slice(&tpc.to_le_bytes());
        b.extend_from_slice(&(times.len() as u32).to_le_bytes());
        b.extend_from_slice(&f64s(times));
    }
    b
}

const XFORM: &str = "schema=AbcGeom_Xform_v3;schemaObjTitle=AbcGeom_Xform_v3:.xform";
const POLY: &str = "schema=AbcGeom_PolyMesh_v1;schemaBaseType=AbcGeom_GeomBase_v1";
const FACESET: &str = "schema=AbcGeom_FaceSet_v1;schemaBaseType=AbcGeom_GeomBase_v1";

/// Camera metadata longer than 255 bytes: stored inline (index 0xff) and
/// with 16-bit sized integers in its property header.
fn long_meta() -> String {
    format!("note={};schema=AbcGeom_Camera_v1", "x".repeat(300))
}

/// `/Tri` (animated xform: translate, rotateY, scale) with a one-triangle
/// PolyMesh (clockwise, face-varying indexed UVs, vertex normals, one face
/// set), a camera, and an instance of `/Tri`.
fn synthetic() -> Vec<u8> {
    let mut w = Writer::new();
    let ts = w.time_sampling(0.5, &[0.0]).unwrap();
    let vals = leaf(&mut w, Kind::Scalar, P::F64, 7, ts, &[f64s(&[1.0, 2.0, 3.0, 90.0, 1.0, 1.0, 1.0]), f64s(&[1.0, 2.0, 3.0, 180.0, 2.0, 2.0, 2.0])]);
    let inherits = leaf(&mut w, Kind::Scalar, P::Bool, 1, 0, &[vec![1]]);
    let ops = leaf(&mut w, Kind::Scalar, P::U8, 3, 0, &[vec![0x10, 0x50, 0x00]]);
    let xform = Prop::compound(".xform", "schema=AbcGeom_Xform_v3".into(), vec![lprop(".inherits", "", inherits), lprop(".ops", "", ops), lprop(".vals", "", vals)]);
    let p = leaf(&mut w, Kind::Array, P::F32, 3, 0, &[f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0])]);
    let uv_vals = leaf(&mut w, Kind::Array, P::F32, 2, 0, &[f32s(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0])]);
    let uv_idx = leaf(&mut w, Kind::Array, P::U32, 1, 0, &[i32s(&[0, 2, 1])]);
    let uv = Prop::compound(
        "uv",
        "geoScope=fvr;isGeomParam=true;podExtent=2;podName=float32_t".into(),
        vec![lprop(".vals", "interpretation=vector", uv_vals), lprop(".indices", "", uv_idx)],
    );
    let n = leaf(&mut w, Kind::Array, P::F32, 3, 0, &[f32s(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0])]);
    let fi = leaf(&mut w, Kind::Array, P::I32, 1, 0, &[i32s(&[0, 2, 1])]);
    let fc = leaf(&mut w, Kind::Array, P::I32, 1, 0, &[i32s(&[3])]);
    let geom = Prop::compound(
        ".geom",
        POLY.into(),
        vec![
            lprop("P", "geoScope=vtx;interpretation=point", p),
            lprop(".faceIndices", "", fi),
            lprop(".faceCounts", "", fc),
            uv,
            lprop("N", "geoScope=vtx;interpretation=normal", n),
        ],
    );
    let faces = leaf(&mut w, Kind::Array, P::I32, 1, 0, &[i32s(&[0])]);
    let faceset = obj("Sides", FACESET, vec![Prop::compound(".faceset", FACESET.into(), vec![lprop(".faces", "", faces)])], vec![]);
    let shape = obj("TriShape", POLY, vec![geom], vec![faceset]);
    let tri = obj("Tri", XFORM, vec![xform], vec![shape]);
    let note = leaf(&mut w, Kind::Scalar, P::I32, 1, 0, &[i32s(&[7])]);
    let cam = obj("Cam", &long_meta(), vec![lprop("note", &long_meta(), note)], vec![]);
    let mut src = w.leaf(Kind::Scalar, P::String, 1, 0).unwrap();
    w.sample_strings(&mut src, &["/Tri"]).unwrap();
    let inst = obj("Inst", "isInstance=1", vec![lprop(".instanceSource", "", src)], vec![]);
    let top = obj("", "", vec![], vec![tri, cam, inst]);
    w.finish(&top, "FramesPerTimeUnit=24.0;_ai_Application=BonewriteTest").unwrap()
}

// ------------------------------------------------------------------ Ogawa

#[test]
fn ogawa_header_and_tree() {
    let b = synthetic();
    let og = Ogawa::open(&b).unwrap();
    let root = og.children(og.root).unwrap();
    assert_eq!(root.len(), 6);
    assert!(root[0].is_data() && root[2].is_group());
    let Child::Data(d) = root[1] else { panic!() };
    assert_eq!(og.data(d).unwrap(), 10803i32.to_le_bytes());
    assert_eq!(og.children(0).unwrap(), vec![]);
    assert_eq!(og.data(0).unwrap(), b"");
}

#[test]
fn ogawa_rejects_bad_headers() {
    assert_eq!(Ogawa::open(b"").unwrap_err(), Error::NotOgawa);
    assert_eq!(Ogawa::open(b"Ogaw").unwrap_err(), Error::NotOgawa);
    assert!(matches!(Ogawa::open(b"Ogawa\xff\x00\x01").unwrap_err(), Error::Corrupt(_)));
    let mut b = synthetic();
    b[5] = 0;
    assert_eq!(Ogawa::open(&b).unwrap_err(), Error::NotFrozen);
    let mut b = synthetic();
    b[7] = 2;
    assert!(matches!(Ogawa::open(&b).unwrap_err(), Error::Version(_)));
}

#[test]
fn ogawa_bounds_are_checked() {
    let mut og = Og::new();
    let d = og.data(b"abc");
    let g = og.group(&[d]);
    let mut b = og.finish(g);
    let o = Ogawa::open(&b).unwrap();
    assert_eq!(o.children(g).unwrap(), vec![Child::Data(d & !DATA)]);
    assert_eq!(o.data(d & !DATA).unwrap(), b"abc");
    // A child count larger than the file.
    b[g as usize..g as usize + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    let o = Ogawa::open(&b).unwrap();
    assert!(matches!(o.children(g), Err(Error::Corrupt(_))));
    // A data size past the end, and offsets past the end.
    let mut og = Og::new();
    let d = og.data(b"abc");
    let mut b = og.finish(0);
    let at = (d & !DATA) as usize;
    b[at..at + 8].copy_from_slice(&(1u64 << 40).to_le_bytes());
    let o = Ogawa::open(&b).unwrap();
    assert!(o.data(d & !DATA).is_err());
    assert!(o.data(u64::MAX >> 1).is_err());
    assert!(o.children(1 << 50).is_err());
    // A group that lists itself.
    let mut og = Og::new();
    let pos = og.len();
    let g = og.group(&[pos]);
    let b = og.finish(g);
    assert!(Ogawa::open(&b).unwrap().children(g).is_err());
}

#[test]
fn hdf5_signature() {
    assert!(ogawa::is_hdf5(b"\x89HDF\r\n\x1a\n rest"));
    let mut b = vec![0u8; 600];
    b[512..520].copy_from_slice(ogawa::HDF5_MAGIC);
    assert!(ogawa::is_hdf5(&b));
    assert!(!ogawa::is_hdf5(b"Ogawa\xff\x00\x01"));
    assert!(!ogawa::is_hdf5(b""));
}

// ------------------------------------------------------------------ archive layer

#[test]
fn archive_objects_properties_and_samples() {
    let b = synthetic();
    let ar = Archive::open(&b).unwrap();
    assert_eq!((ar.file_version, ar.library_version), (0, 10803));
    // Long metadata is stored inline, with 16-bit sizes in the header.
    let cam = ar.find("/Cam").unwrap();
    assert_eq!((cam.meta.get("schema"), cam.meta.get("note").len()), ("AbcGeom_Camera_v1", 300));
    assert_eq!(cam.prop("note").unwrap().meta.get("note").len(), 300);
    assert_eq!(ar.sample(cam.prop("note").unwrap(), 0).unwrap().i64s().unwrap(), [7]);
    assert_eq!(ar.meta.get("_ai_Application"), "BonewriteTest");
    let paths: Vec<&str> = ar.walk().iter().map(|o| o.path.as_str()).collect();
    assert_eq!(paths, ["/Tri", "/Tri/TriShape", "/Tri/TriShape/Sides", "/Cam", "/Inst"]);
    let tri = ar.find("/Tri").unwrap();
    assert_eq!(tri.schema(), "AbcGeom_Xform_v3");
    let x = tri.prop(".xform").unwrap();
    assert_eq!(x.ty, PropType::Compound);
    let inh = x.child(".inherits").unwrap();
    assert_eq!((inh.pod, inh.ty, inh.num_samples), (Pod::Bool, PropType::Scalar, 1));
    let vals = x.child(".vals").unwrap();
    assert_eq!((vals.pod, vals.extent, vals.num_samples, vals.time_sampling), (Pod::F64, 7, 2, 1));
    assert!(!vals.is_constant());
    assert_eq!(ar.sample(vals, 1).unwrap().f64s().unwrap(), [1.0, 2.0, 3.0, 180.0, 2.0, 2.0, 2.0]);
    assert!(ar.sample(vals, 2).is_err(), "sample index past the end");
    let geom = ar.find("/Tri/TriShape").unwrap().prop(".geom").unwrap();
    let p = ar.sample(geom.child("P").unwrap(), 0).unwrap();
    assert_eq!((p.extent, p.dims.clone()), (3, vec![3]));
    let uv = geom.child("uv").unwrap();
    assert_eq!(uv.meta.get("geoScope"), "fvr");
    // Indexed metadata.
    assert_eq!(uv.child(".vals").unwrap().meta.get("interpretation"), "vector");
    let src = ar.find("/Inst").unwrap().prop(".instanceSource").unwrap();
    assert_eq!(ar.sample(src, 0).unwrap().strings().unwrap(), ["/Tri"]);
    assert_eq!(ar.find("/Inst").unwrap().meta.get("isInstance"), "1");
    assert!(ar.find("/Nope").is_none());
}

#[test]
fn constant_properties_map_every_sample_to_the_first() {
    // Five equal samples: num 5, first = last = 0, one stored sample.
    let mut w = Writer::new();
    let c = leaf(&mut w, Kind::Scalar, P::I32, 1, 0, &vec![i32s(&[7]); 5]);
    let b = w.finish(&obj("", "", vec![lprop("c", "", c)], vec![]), "").unwrap();
    let ar = Archive::open(&b).unwrap();
    let c = &ar.top.props[0];
    assert!(c.is_constant());
    assert_eq!(c.num_samples, 5);
    for i in 0..5 {
        assert_eq!(ar.sample(c, i).unwrap().i64s().unwrap(), [7]);
    }
    // Changes at samples 1 and 2 of 4 (the trailing repeat is not stored),
    // and an array that changes after two repeats (re-referenced data).
    let mut w = Writer::new();
    let q = leaf(&mut w, Kind::Scalar, P::I32, 1, 0, &[i32s(&[0]), i32s(&[1]), i32s(&[2]), i32s(&[2])]);
    let r = leaf(&mut w, Kind::Array, P::I32, 1, 0, &[i32s(&[0, 0]), i32s(&[1]), i32s(&[1]), i32s(&[1]), i32s(&[5, 6, 7])]);
    let b = w.finish(&obj("", "", vec![lprop("q", "", q), lprop("r", "", r)], vec![]), "").unwrap();
    let ar = Archive::open(&b).unwrap();
    let got: Vec<i64> = (0..4).map(|i| ar.sample(&ar.top.props[0], i).unwrap().i64s().unwrap()[0]).collect();
    assert_eq!(got, [0, 1, 2, 2]);
    let r = &ar.top.props[1];
    let got: Vec<Vec<i64>> = (0..5).map(|i| ar.sample(r, i).unwrap().i64s().unwrap()).collect();
    assert_eq!(got, [vec![0, 0], vec![1], vec![1], vec![1], vec![5, 6, 7]]);
}

#[test]
fn time_sampling_kinds() {
    let b =
        time_samplings_block(&[(3, 1.0 / 24.0, vec![1.0 / 24.0]), (4, 1.0, vec![0.0, 0.25]), (3, crate::archive::ACYCLIC_TIME_PER_CYCLE, vec![0.0, 0.1, 0.7])]);
    let ts = parse_time_samplings(&b).unwrap();
    assert_eq!(ts.iter().map(TimeSampling::kind).collect::<Vec<_>>(), [SamplingKind::Uniform, SamplingKind::Cyclic, SamplingKind::Acyclic]);
    assert!((ts[0].sample_time(4).unwrap() - 5.0 / 24.0).abs() < 1e-12);
    assert_eq!(ts[1].sample_time(3), Some(1.25));
    assert_eq!(ts[2].sample_time(2), Some(0.7));
    assert_eq!(ts[2].sample_time(3), None);
    assert_eq!(floor_index(&ts[2], 3, 0.5), 1);
    assert_eq!(floor_index(&ts[2], 3, -1.0), 0);
    assert_eq!(floor_index(&ts[2], 3, 9.0), 2);
    assert_eq!(floor_index(&ts[0], 5, 3.0 / 24.0), 2);
    assert_eq!(parse_time_samplings(&[]).unwrap(), vec![TimeSampling::default()]);
    // Non-increasing times, zero count, truncation.
    assert!(parse_time_samplings(&time_samplings_block(&[(1, 1.0, vec![0.5, 0.5])])).is_err());
    assert!(parse_time_samplings(&time_samplings_block(&[(1, 1.0, vec![])])).is_err());
    assert!(parse_time_samplings(&b[..b.len() - 3]).is_err());
}

#[test]
fn metadata_and_pod_helpers() {
    let m = MetaData::parse("a=1;b=x=y;a=2;;junk");
    assert_eq!((m.get("a"), m.get("b"), m.get("c")), ("1", "x=y", ""));
    let im = parse_indexed_metadata(b"\x03k=v\x00").unwrap();
    assert_eq!(im.len(), 3);
    assert_eq!(im[1].get("k"), "v");
    assert!(parse_indexed_metadata(b"\x09k=v").is_err());
    assert_eq!(f16_to_f32(0x3c00), 1.0);
    assert_eq!(f16_to_f32(0xc000), -2.0);
    assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
    assert!(f16_to_f32(0x7c00).is_infinite());
}

#[test]
fn xform_ops_compose_first_op_outermost() {
    // translate(1,2,3) * rotateY(90) * scale(2): a point (1,0,0) ->
    // scale (2,0,0) -> rotateY (0,0,-2) -> translate (1,2,1).
    let m = xform_matrix(&[0x10, 0x50, 0x00], &[1.0, 2.0, 3.0, 90.0, 2.0, 2.0, 2.0]);
    let p = bw_math::mat4_transform_point(&m, [1.0, 0.0, 0.0]);
    assert!(close(&p, &[1.0, 2.0, 1.0], 1e-12), "{p:?}");
    // An axis-angle rotate op equals the dedicated axis op.
    let a = xform_matrix(&[0x20], &[0.0, 0.0, 1.0, 30.0]);
    let b = xform_matrix(&[0x60], &[30.0]);
    assert!(close(&a, &b, 1e-12));
    // Matrix op: row-major for row vectors = the IR's column-major layout.
    let mut v = bw_math::IDENTITY;
    v[12] = 5.0;
    assert_eq!(xform_matrix(&[0x30], &v), v);
    // Missing channels keep their defaults; unknown op types are skipped.
    assert_eq!(xform_matrix(&[0x00, 0xf0], &[]), bw_math::IDENTITY);
}

// ------------------------------------------------------------------ mapping

#[test]
fn synthetic_archive_maps_to_ir() {
    let tmp = Tmp::new("synth");
    let p = tmp.write("tri.abc", synthetic());
    let o = import(&p);
    let s = &o.scene;
    assert_eq!(o.plugin_id, PLUGIN_ID);
    assert_eq!(s.source_metadata.format.as_deref(), Some("abc"));
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Tri", "Inst"]);
    assert_eq!(s.meshes.len(), 1, "the instance shares the mesh");
    assert_eq!(s.nodes[0].mesh, s.nodes[1].mesh);
    let m = &s.meshes[0];
    assert_eq!(m.name, "TriShape");
    assert_eq!(m.positions.len(), 3);
    assert_eq!(m.indices.len(), 3);
    // Counter-clockwise after the reversal: the triangle faces +Z, like N.
    let [a, b, c] = [0, 1, 2].map(|k| m.positions[m.indices[k] as usize].map(f64::from));
    let n = bw_math::cross(bw_math::sub(b, a), bw_math::sub(c, a));
    assert!(n[2] > 0.0, "{n:?}");
    assert!(m.normals.iter().all(|n| *n == [0.0, 0.0, 1.0]));
    // UV (u, v) == (x, y) per corner, flipped to the IR's top-left origin.
    for (pos, uv) in m.positions.iter().zip(&m.uvs[0]) {
        assert_eq!(*uv, [pos[0], 1.0 - pos[1]]);
    }
    assert_eq!(m.submeshes.len(), 1);
    assert_eq!(s.materials[m.submeshes[0].material.unwrap() as usize].name, "Sides");
    // Rest = sample 0: T(1,2,3) R_y(90) S(1).
    let l = &s.nodes[0].local;
    assert!(close(&l.t, &[1.0, 2.0, 3.0], 1e-12));
    let q = bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    assert!(close(&l.r, &q, 1e-9) || close(&l.r, &q.map(|x| -x), 1e-9), "{:?}", l.r);
    // Animation: TRS channels for both nodes at t = 0 and 0.5.
    assert_eq!(s.animations.len(), 1);
    assert_eq!(s.animations[0].name, "tri");
    let ch = &s.animations[0].channels;
    assert_eq!(ch.len(), 6);
    assert!(ch.iter().all(|c| c.times == [0.0, 0.5]));
    let scale = ch.iter().find(|c| c.path == AnimPath::Scale && c.target == AnimTarget::Node { node: s.nodes[0].id }).unwrap();
    assert!(close(&scale.values.iter().map(|x| f64::from(*x)).collect::<Vec<_>>(), &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0], 1e-6));
    for c in ["ABC_CAMERA_DROPPED", "ABC_INSTANCES_EXPANDED", "ABC_FACESETS_TO_SUBMESHES", "ABC_WINDING_REVERSED", "ABC_SPACE_ASSUMED"] {
        assert!(has(&o, c), "{c} missing: {:?}", codes(&o));
    }
    // The face-varying values agree at every point: one vertex per point,
    // in the file's point order (no split).
    assert!(!has(&o, "ABC_VERTICES_SPLIT"), "{:?}", codes(&o));
    assert!(message(&o, "ABC_CAMERA_DROPPED").contains("/Cam"));
}

#[test]
fn up_axis_z_converts() {
    let tmp = Tmp::new("zup");
    let p = tmp.write("tri.abc", synthetic());
    let y = import(&p).scene;
    let z = import_opts(&p, r#"{"up_axis":"z"}"#).scene;
    assert_eq!(z.source_metadata.source_up_axis, Some(bw_math::UpAxis::Z));
    let c = zup_to_yup();
    for (a, b) in y.meshes[0].positions.iter().zip(&z.meshes[0].positions) {
        let want = bw_math::mat4_transform_point(&c, a.map(f64::from));
        assert!(close(&b.map(f64::from), &want, 1e-6));
    }
    assert!(close(&z.nodes[0].local.t, &[1.0, 3.0, -2.0], 1e-12));
}

#[test]
fn hdf5_archive_is_rejected_with_a_clear_error() {
    let tmp = Tmp::new("hdf5");
    let mut b = ogawa::HDF5_MAGIC.to_vec();
    b.extend_from_slice(&[0u8; 120]);
    let p = tmp.write("legacy.abc", &b);
    match reg().import(&p, OpOptions::default()) {
        Err(HostError::Plugin { report, .. }) => assert!(report.entries.iter().any(|e| e.code == "ABC_HDF5_UNSUPPORTED"), "{}", report.to_text()),
        other => panic!("expected a plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
    // Not claimed under another extension (HDF5 is a generic container).
    let q = tmp.write("data.h5", &b);
    assert!(reg().import(&q, OpOptions::default()).is_err());
    assert_eq!(sniff(&b, "h5"), 0);
    assert_eq!(sniff(&b, "abc"), 80);
    assert_eq!(sniff(b"Ogawa\xff\x00\x01", ""), 100);
}

#[test]
fn import_schema_is_valid_json_with_defaults() {
    let v: J = serde_json::from_str(IMPORT_SCHEMA.trim_end_matches('\0')).unwrap();
    for k in ["frame", "up_axis", "point_cache"] {
        assert!(v["properties"][k].get("default").is_some(), "{k}");
    }
    let o = Options::parse("{}");
    assert_eq!(o, Options { frame: 0, z_up: false, point_cache: PointCache::FirstSample });
    let o = Options::parse(r#"{"frame":3,"up_axis":"z","point_cache":"morphs"}"#);
    assert_eq!(o, Options { frame: 3, z_up: true, point_cache: PointCache::Morphs });
}

// ------------------------------------------------------------------ robustness

/// Read everything reachable: the walk plus every sample of every property.
fn read_all(b: &[u8]) -> Result<usize, Error> {
    let ar = Archive::open(b)?;
    let mut n = 0usize;
    fn props(ar: &Archive, ps: &[crate::archive::Prop], n: &mut usize) -> Result<(), Error> {
        for p in ps {
            if p.ty == PropType::Compound {
                props(ar, &p.children, n)?;
            } else {
                for i in 0..p.num_samples.min(64) {
                    let s = ar.sample(p, i)?;
                    if !p.pod.is_string() {
                        *n += s.f64s()?.len();
                    }
                }
            }
        }
        Ok(())
    }
    for o in ar.walk() {
        props(&ar, &o.props, &mut n)?;
    }
    Ok(n)
}

fn fixture_bytes() -> Vec<(String, Vec<u8>)> {
    ["static_cube", "hierarchy_anim", "deform_cache", "uv_normals_facesets", "misc_schemas"]
        .iter()
        .map(|n| (n.to_string(), std::fs::read(samples().join(format!("{n}.abc"))).unwrap()))
        .chain([("synthetic".to_string(), synthetic())])
        .collect()
}

#[test]
fn every_truncation_is_an_error_not_a_panic() {
    for (name, b) in fixture_bytes() {
        assert!(read_all(&b).is_ok(), "{name}");
        for cut in 0..b.len() {
            // Writers put the root group last, so every proper prefix loses
            // part of the tree.
            assert!(read_all(&b[..cut]).is_err(), "{name}: prefix {cut} parsed");
        }
    }
}

#[test]
fn truncated_and_corrupted_files_fail_cleanly_through_the_host() {
    let tmp = Tmp::new("corrupt");
    for (name, b) in fixture_bytes() {
        for cut in (0..b.len()).step_by(61) {
            let p = tmp.write(&format!("{name}_{cut}.abc"), &b[..cut]);
            assert!(reg().import(&p, OpOptions::default()).is_err(), "{name}: prefix {cut} imported");
        }
        // Deterministic byte corruption: any outcome but a panic / hang.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..150 {
            let mut c = b.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let at = (seed % c.len() as u64) as usize;
                c[at] = (seed >> 32) as u8;
            }
            let _ = read_all(&c);
            let p = tmp.write(&format!("{name}_x{round}.abc"), &c);
            let _ = reg().import(&p, OpOptions::default());
        }
    }
}

#[test]
fn deterministic() {
    for n in ["hierarchy_anim", "uv_normals_facesets"] {
        let p = samples().join(format!("{n}.abc"));
        let (a, b) = (import(&p), import(&p));
        assert_eq!(a.scene, b.scene);
        assert_eq!(a.report, b.report);
    }
}

// ------------------------------------------------------------------ writer digests vs Alembic

fn serialize(m: &MetaData) -> String {
    m.0.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";")
}

/// The properties of a parsed archive, re-sampled through the writer.
fn rebuild_props(ar: &Archive, w: &mut Writer, ts: &[u32], ps: &[crate::archive::Prop]) -> Vec<Prop> {
    let mut out = Vec::new();
    for p in ps {
        let meta = serialize(&p.meta);
        out.push(match p.ty {
            PropType::Compound => Prop::compound(&p.name, meta, rebuild_props(ar, w, ts, &p.children)),
            ty => {
                let kind = if ty == PropType::Scalar { Kind::Scalar } else { Kind::Array };
                let mut l = w.leaf(kind, p.pod, p.extent as u8, ts[p.time_sampling]).unwrap();
                for i in 0..p.num_samples {
                    let s = ar.sample(p, i).unwrap();
                    w.sample_dims(&mut l, s.bytes, &s.dims).unwrap();
                }
                Prop::leaf(&p.name, meta, l)
            }
        });
    }
    out
}

fn rebuild_obj(ar: &Archive, w: &mut Writer, ts: &[u32], o: &crate::archive::Object) -> Obj {
    let props = rebuild_props(ar, w, ts, &o.props);
    let kids = o.children.iter().map(|c| rebuild_obj(ar, w, ts, c)).collect();
    Obj { name: o.name.clone(), meta: serialize(&o.meta), props, kids }
}

/// The 32-byte digest pair ending every object's headers, depth-first.
fn object_digests(b: &[u8]) -> Vec<Vec<u8>> {
    fn go(og: &Ogawa, g: u64, out: &mut Vec<Vec<u8>>) {
        let kids = og.children(g).unwrap();
        let Some(Child::Data(d)) = kids.last().copied() else { panic!("object without headers") };
        let h = og.data(d).unwrap();
        out.push(h[h.len() - 32..].to_vec());
        for k in &kids[1..kids.len() - 1] {
            if let Child::Group(c) = k {
                go(og, *c, out);
            }
        }
    }
    let og = Ogawa::open(b).unwrap();
    let Child::Group(top) = og.children(og.root).unwrap()[2] else { panic!("no top object") };
    let mut out = Vec::new();
    go(&og, top, &mut out);
    out
}

/// The writer reproduces the property and object digests Alembic 1.8.3
/// (inside Blender 5.3) stored, so its MurmurHash3 sample keys, SpookyHash
/// V2 digests, header hashing and sample de-duplication match the
/// reference library; the time sampling table (with maximum sample
/// counts) matches too.
#[test]
fn writer_digests_match_blender_archives() {
    for (name, b) in fixture_bytes().into_iter().filter(|(n, _)| n != "synthetic") {
        let ar = Archive::open(&b).unwrap();
        let mut w = Writer::new();
        let ts: Vec<u32> = ar.time_samplings.iter().map(|t| w.time_sampling(t.time_per_cycle, &t.times).unwrap()).collect();
        let top = Obj { props: rebuild_props(&ar, &mut w, &ts, &ar.top.props), kids: ar.top.children.iter().map(|c| rebuild_obj(&ar, &mut w, &ts, c)).collect(), ..Obj::default() };
        let out = w.finish(&top, &serialize(&ar.meta)).unwrap();
        let (got, want) = (object_digests(&out), object_digests(&b));
        assert_eq!(got.len(), want.len(), "{name}");
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g, w, "{name}: object {i} digests");
        }
        let again = Archive::open(&out).unwrap();
        assert_eq!(again.time_samplings, ar.time_samplings, "{name}");
        assert_eq!(read_all(&out).unwrap(), read_all(&b).unwrap(), "{name}");
    }
}

#[test]
fn writer_output_is_deterministic_and_rejects_bad_input() {
    assert_eq!(synthetic(), synthetic());
    let mut w = Writer::new();
    let mut l = w.leaf(Kind::Scalar, P::F32, 3, 0).unwrap();
    assert!(w.sample(&mut l, &[0; 8]).is_err(), "wrong size");
    assert!(w.leaf(Kind::Scalar, P::F32, 3, 9).is_err(), "unknown time sampling");
    assert!(w.time_sampling(0.0, &[0.0]).is_err());
    assert!(w.time_sampling(1.0, &[0.5, 0.5]).is_err());
    let dup = obj("", "", vec![], vec![obj("a", "", vec![], vec![]), obj("a", "", vec![], vec![])]);
    assert!(Writer::new().finish(&dup, "").is_err(), "duplicate names");
    let slash = obj("", "", vec![], vec![obj("a/b", "", vec![], vec![])]);
    assert!(Writer::new().finish(&slash, "").is_err());
    assert!(Writer::new().finish(&Obj::default(), "a=1;b").is_err(), "malformed metadata");
    let mut deep = obj("d", "", vec![], vec![]);
    for _ in 0..300 {
        deep = obj("d", "", vec![], vec![deep]);
    }
    assert!(Writer::new().finish(&obj("", "", vec![], vec![deep]), "").is_err(), "too deep");
}

// ------------------------------------------------------------------ Blender fixtures

fn blender(name: &str) -> J {
    serde_json::from_str(&std::fs::read_to_string(samples().join(format!("{name}.blender.json"))).unwrap()).unwrap()
}

fn bobj<'a>(doc: &'a J, name: &str) -> &'a J {
    doc["objects"].as_array().unwrap().iter().find(|o| o["name"] == name).unwrap_or_else(|| panic!("{name} not in the Blender dump"))
}

fn v3(v: &J) -> [f64; 3] {
    [v[0].as_f64().unwrap(), v[1].as_f64().unwrap(), v[2].as_f64().unwrap()]
}

/// Blender (Z-up) vector -> IR (Y-up).
fn yup(v: [f64; 3]) -> [f64; 3] {
    [v[0], v[2], -v[1]]
}

/// Blender `matrix_world` rows (Z-up) -> IR column-major matrix (Y-up).
fn yup_matrix(rows: &J) -> Mat4 {
    let mut m = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            m[c * 4 + r] = rows[r][c].as_f64().unwrap();
        }
    }
    let c = zup_to_yup();
    mat4_mul(&mat4_mul(&c, &m), &mat4_inverse(&c).unwrap())
}

/// The node's local transform at time `t` (animation channel keys, else rest).
fn local_at(s: &IrScene, node: u32, t: Option<f32>) -> Mat4 {
    let n = s.nodes.iter().find(|n| n.id == node).unwrap();
    let mut trs = n.local;
    if let Some(t) = t {
        for c in s.animations.iter().flat_map(|a| &a.channels) {
            if c.target != (AnimTarget::Node { node }) {
                continue;
            }
            let k = c.times.iter().position(|x| (x - t).abs() < 1e-5).unwrap_or_else(|| panic!("no key at {t}"));
            let v = |i: usize| f64::from(c.values[i]);
            match c.path {
                AnimPath::Translation => trs.t = [v(k * 3), v(k * 3 + 1), v(k * 3 + 2)],
                AnimPath::Rotation => trs.r = [v(k * 4), v(k * 4 + 1), v(k * 4 + 2), v(k * 4 + 3)],
                AnimPath::Scale => trs.s = [v(k * 3), v(k * 3 + 1), v(k * 3 + 2)],
                AnimPath::Weights => {}
            }
        }
    }
    trs.to_mat4()
}

fn world_at(s: &IrScene, name: &str, t: Option<f32>) -> Mat4 {
    let mut n = s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("node {name}"));
    let mut m = local_at(s, n.id, t);
    while let Some(p) = n.parent {
        n = s.nodes.iter().find(|x| x.id == p).unwrap();
        m = mat4_mul(&local_at(s, n.id, t), &m);
    }
    m
}

fn mesh_of<'a>(s: &'a IrScene, node: &str) -> &'a bw_ir::IrMesh {
    let id = s.nodes.iter().find(|n| n.name == node).and_then(|n| n.mesh).unwrap_or_else(|| panic!("{node} has no mesh"));
    s.mesh(id).unwrap()
}

/// Every Blender vertex (converted) is an IR vertex and vice versa.
fn same_points(ir: &[[f32; 3]], bl: &[J], eps: f64) {
    let want: Vec<[f64; 3]> = bl.iter().map(|v| yup(v3(v))).collect();
    for p in ir {
        let p = p.map(f64::from);
        assert!(want.iter().any(|w| close(w, &p, eps)), "IR point {p:?} not in Blender's");
    }
    for w in &want {
        assert!(ir.iter().any(|p| close(&p.map(f64::from), w, eps)), "Blender point {w:?} missing");
    }
}

/// Six times the signed volume of a closed triangle mesh (> 0 when the
/// faces wind counter-clockwise seen from outside).
fn signed_volume(m: &bw_ir::IrMesh) -> f64 {
    m.indices
        .chunks(3)
        .map(|t| {
            let [a, b, c] = [0, 1, 2].map(|k| m.positions[t[k] as usize].map(f64::from));
            bw_math::dot(a, bw_math::cross(b, c))
        })
        .sum()
}

fn triangles_of(polys: &J) -> usize {
    polys.as_array().unwrap().iter().map(|p| p.as_array().unwrap().len() - 2).sum()
}

#[test]
fn static_cube_matches_blender() {
    let o = import(&samples().join("static_cube.abc"));
    let s = &o.scene;
    let bl = blender("static_cube");
    let cube = bobj(&bl, "Cube");
    assert_eq!(s.nodes.len(), 1, "the Xform and its PolyMesh are one node");
    assert_eq!(s.nodes[0].name, "Cube");
    let m = mesh_of(s, "Cube");
    assert_eq!(m.name, "CubeMesh");
    assert_eq!(m.positions.len(), 8);
    assert_eq!(m.indices.len() / 3, triangles_of(&cube["polys"]));
    same_points(&m.positions, cube["frames"][0]["verts"].as_array().unwrap(), 1e-6);
    assert!(signed_volume(m) > 0.0, "faces must wind counter-clockwise");
    assert!(close(&world_at(s, "Cube", None), &yup_matrix(&cube["frames"][0]["matrix_world"]), 1e-6));
    assert!(s.animations.is_empty());
    assert!(has(&o, "ABC_USER_PROPERTIES_DROPPED") && has(&o, "ABC_ARCHIVE_INFO"));
}

#[test]
fn hierarchy_and_animated_transforms_match_blender() {
    let o = import(&samples().join("hierarchy_anim.abc"));
    let s = &o.scene;
    let bl = blender("hierarchy_anim");
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Root", "Arm", "Hand"]);
    let parent = |n: &str| {
        let p = s.nodes.iter().find(|x| x.name == n).unwrap().parent?;
        s.nodes.iter().find(|x| x.id == p).map(|x| x.name.clone())
    };
    for n in ["Root", "Arm", "Hand"] {
        assert_eq!(parent(n), bobj(&bl, n)["parent"].as_str().map(str::to_string), "{n}");
    }
    assert!(s.nodes[0].mesh.is_none());
    assert_eq!(mesh_of(s, "Arm").name, "ArmMesh");
    // Blender frame f is Alembic time f / 24 s.
    let ch = &s.animations[0].channels;
    assert_eq!(ch.len(), 6, "Root and Arm are animated, Hand is not");
    for n in ["Root", "Arm", "Hand"] {
        for fr in bobj(&bl, n)["frames"].as_array().unwrap() {
            let f = fr["frame"].as_f64().unwrap();
            let t = (f / 24.0) as f32;
            let got = world_at(s, n, Some(t));
            assert!(close(&got, &yup_matrix(&fr["matrix_world"]), 1e-5), "{n} frame {f}: {got:?}");
        }
        // Rest = the first sample.
        assert!(close(&world_at(s, n, None), &yup_matrix(&bobj(&bl, n)["frames"][0]["matrix_world"]), 1e-6));
    }
    let times = &ch[0].times;
    assert_eq!(times.len(), 5);
    assert!((times[0] - 1.0 / 24.0).abs() < 1e-7 && (times[4] - 5.0 / 24.0).abs() < 1e-7);
}

#[test]
fn point_cache_first_sample_frame_option_and_morphs_match_blender() {
    let p = samples().join("deform_cache.abc");
    let bl = blender("deform_cache");
    let wave = bobj(&bl, "Wave");
    let frames = wave["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 4);
    let o = import(&p);
    let m = mesh_of(&o.scene, "Wave");
    same_points(&m.positions, frames[0]["verts"].as_array().unwrap(), 1e-6);
    assert!(message(&o, "ABC_POINT_CACHE_FIRST_SAMPLE").contains("4 samples"), "{:?}", codes(&o));
    assert!(m.blend_shapes.is_empty());
    // frame = 2 -> Blender frame 3; past the end clamps to the last sample.
    let o2 = import_opts(&p, r#"{"frame":2}"#);
    same_points(&mesh_of(&o2.scene, "Wave").positions, frames[2]["verts"].as_array().unwrap(), 1e-6);
    let o9 = import_opts(&p, r#"{"frame":99}"#);
    same_points(&mesh_of(&o9.scene, "Wave").positions, frames[3]["verts"].as_array().unwrap(), 1e-6);
    // Morphs: base + delta of morph k reproduces sample k + 1 exactly.
    let om = import_opts(&p, r#"{"point_cache":"morphs"}"#);
    assert!(has(&om, "ABC_POINT_CACHE_MORPHS") && !has(&om, "ABC_POINT_CACHE_FIRST_SAMPLE"));
    let mm = mesh_of(&om.scene, "Wave");
    assert_eq!(mm.blend_shapes.len(), 3);
    for (k, bs) in mm.blend_shapes.iter().enumerate() {
        let moved: Vec<[f32; 3]> = mm.positions.iter().zip(&bs.position_deltas).map(|(a, d)| [a[0] + d[0], a[1] + d[1], a[2] + d[2]]).collect();
        same_points(&moved, frames[k + 1]["verts"].as_array().unwrap(), 1e-5);
    }
    let w = om.scene.animations[0].channels.iter().find(|c| c.path == AnimPath::Weights).unwrap();
    assert_eq!(w.times.len(), 4);
    assert_eq!(w.values, [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn uvs_normals_and_face_sets_match_blender() {
    let o = import(&samples().join("uv_normals_facesets.abc"));
    let s = &o.scene;
    let bl = blender("uv_normals_facesets");
    let can = bobj(&bl, "Can");
    let m = mesh_of(s, "Can");
    assert_eq!(m.indices.len() / 3, triangles_of(&can["polys"]));
    same_points(&m.positions, can["frames"][0]["verts"].as_array().unwrap(), 1e-6);
    assert!(signed_volume(m) > 0.0);
    // Corner normals and UVs: same sets of values per corner.
    let bl_n: Vec<[f64; 3]> = can["corner_normals"].as_array().unwrap().iter().map(|n| yup(v3(n))).collect();
    for n in &m.normals {
        assert!(bl_n.iter().any(|b| close(b, &n.map(f64::from), 1e-5)), "normal {n:?}");
    }
    let bl_uv: Vec<[f64; 2]> = can["uv_layers"]["UVMap"].as_array().unwrap().iter().map(|t| [t[0].as_f64().unwrap(), 1.0 - t[1].as_f64().unwrap()]).collect();
    assert_eq!(m.uvs.len(), 1);
    for uv in &m.uvs[0] {
        assert!(bl_uv.iter().any(|b| close(b, &uv.map(f64::from), 1e-5)), "uv {uv:?}");
    }
    // Every IR corner (vertex of a triangle) carries the Blender normal and
    // UV of the same corner: check the hexagon caps (flat, +-Z in Blender).
    for (v, n) in m.normals.iter().enumerate() {
        if n[1].abs() > 0.99 {
            assert!((f64::from(m.positions[v][1]) - f64::from(n[1])).abs() < 1e-6, "cap normal points away from its cap");
        }
    }
    // Face sets -> submeshes named after Blender's materials.
    let mats: Vec<String> = can["materials"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    let fm = can["face_material"].as_array().unwrap();
    let polys = can["polys"].as_array().unwrap();
    assert_eq!(m.submeshes.len(), 2);
    for sm in &m.submeshes {
        let name = &s.materials[sm.material.unwrap() as usize].name;
        let k = mats.iter().position(|x| x == name).unwrap_or_else(|| panic!("material {name}"));
        let want: usize = polys.iter().zip(fm).filter(|(_, f)| f.as_u64() == Some(k as u64)).map(|(p, _)| p.as_array().unwrap().len() - 2).sum();
        assert_eq!(sm.count as usize / 3, want, "{name}");
    }
    assert!(has(&o, "ABC_FACESETS_TO_SUBMESHES") && has(&o, "ABC_VERTICES_SPLIT"));
}

#[test]
fn other_schemas_are_reported_by_name() {
    let o = import(&samples().join("misc_schemas.abc"));
    let s = &o.scene;
    let names: Vec<&str> = s.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Smooth", "Locator", "Path", "Cam"]);
    assert_eq!(mesh_of(s, "Smooth").positions.len(), 8, "SubD control cage");
    assert!(message(&o, "ABC_SUBD_CAGE").contains("catmull-clark"));
    assert!(message(&o, "ABC_CAMERA_DROPPED").contains("/Cam/Camera"));
    assert!(message(&o, "ABC_CURVES_DROPPED").starts_with("1 curves object(s)"));
    let bl = blender("misc_schemas");
    assert!(close(&world_at(s, "Locator", None), &yup_matrix(&bobj(&bl, "Locator")["frames"][0]["matrix_world"]), 1e-6));
    // Blender adds a -90 degree X turn to camera transforms on export (its
    // cameras and Alembic's look down different local axes) and removes it
    // on import, so only the camera position is comparable.
    let (got, want) = (world_at(s, "Cam", None), yup_matrix(&bobj(&bl, "Cam")["frames"][0]["matrix_world"]));
    assert!(close(&got[12..15], &want[12..15], 1e-6));
}
