//! Corrupt-project suite (ADR-0039): damaged `.bonewrite` / `.bwskel` data
//! must never panic, hang or allocate unboundedly, and must either fail with
//! a typed `ProjectError` or load with an explicit report of what was lost.
//!
//! Every mutation runs under `catch_unwind`; the harness collects the names of
//! the mutations that panicked and fails once, listing all of them.

use std::io::{Cursor, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use bw_core::{Category, FidelityReport};
use bw_ir::*;
use bw_math::Trs;
use bw_project::{ProjectError, load_from_bytes, load_skeleton, save_skeleton, save_to_bytes, verify_archive};
use serde_json::{Value, json};

// ------------------------------------------------------------ fixtures

fn base_scene() -> IrScene {
    let mut s = IrScene::default();
    let mut sk = IrSkeleton { id: 3, name: "rig".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0));
    sk.bones.push(IrBone::new(1, 0, "tip", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 0.5));
    sk.recount_roots();
    let ibm: Vec<_> = sk.world_bind_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    s.skeletons.push(sk);
    s.meshes.push(IrMesh {
        id: 9,
        name: "body".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.25]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], vec![[0.5, 0.5]; 3]],
        colors: vec![vec![[1.0, 0.5, 0.25, 1.0]; 3]],
        indices: vec![0, 1, 2],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }],
        blend_shapes: vec![IrBlendShape {
            name: "smile".into(),
            position_deltas: vec![[0.0, 0.1, 0.0]; 3],
            normal_deltas: Some(vec![[0.0, 0.0, 0.5]; 3]),
            default_weight: 0.0,
        }],
        skin: Some(IrSkinBinding {
            skeleton: 3,
            influences_per_vertex: vec![
                vec![Influence { bone_index: 0, weight: 1.0 }],
                vec![Influence { bone_index: 0, weight: 0.25 }, Influence { bone_index: 1, weight: 0.75 }],
                vec![],
            ],
            inverse_bind_matrices: ibm,
        }),
    });
    s.nodes.push(IrNode { id: 0, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(9), skeleton: Some(3), tags: vec![], visible: true });
    s.materials.push(IrMaterial { name: "steel".into(), base_color: [0.8, 0.8, 0.8, 1.0], metallic: 1.0, roughness: 0.3, ..IrMaterial::default() });
    s.extensions.data.insert("vrm:springBone:0".into(), json!({"stiffness": 0.5}));
    s
}

fn base_bytes() -> Vec<u8> {
    save_to_bytes(&base_scene()).unwrap()
}

/// All archive entries in order.
fn unpack(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..z.len())
        .map(|i| {
            let mut f = z.by_index(i).unwrap();
            let name = f.name().expect("name").to_string();
            let mut b = Vec::new();
            f.read_to_end(&mut b).unwrap();
            (name, b)
        })
        .collect()
}

fn pack(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut out);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (n, b) in entries {
            zw.start_file(n.as_str(), opts).unwrap();
            zw.write_all(b).unwrap();
        }
        zw.finish().unwrap();
    }
    out.into_inner()
}

fn replace_entry(bytes: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut e = unpack(bytes);
    for (n, b) in e.iter_mut() {
        if n == name {
            *b = data.to_vec();
        }
    }
    pack(&e)
}

fn without_entry(bytes: &[u8], name: &str) -> Vec<u8> {
    pack(&unpack(bytes).into_iter().filter(|(n, _)| n != name).collect::<Vec<_>>())
}

fn with_entry(bytes: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut e = unpack(bytes);
    e.push((name.to_string(), data.to_vec()));
    pack(&e)
}

fn json_entry(bytes: &[u8], name: &str) -> Value {
    let e = unpack(bytes);
    serde_json::from_slice(&e.iter().find(|(n, _)| n == name).unwrap().1).unwrap()
}

fn with_json(bytes: &[u8], name: &str, v: &Value) -> Vec<u8> {
    replace_entry(bytes, name, &serde_json::to_vec(v).unwrap())
}

fn buffer_entry_name(bytes: &[u8], key: &str) -> String {
    let m = json_entry(bytes, "manifest.json");
    format!("buffers/{}.bin", m["buffers"][key]["hash"].as_str().unwrap())
}

// ------------------------------------------------------------ harness

type Loaded = Result<(IrScene, FidelityReport), ProjectError>;

fn lost(r: &FidelityReport) -> usize {
    r.entries.iter().filter(|e| matches!(e.category, Category::Dropped | Category::Warning | Category::Error)).count()
}

fn codes(r: &FidelityReport) -> Vec<String> {
    r.entries.iter().map(|e| e.code.clone()).collect()
}

/// Run a mutation's load under `catch_unwind`; panics are recorded.
struct Harness {
    panicked: Vec<String>,
    runs: usize,
}

impl Harness {
    fn new() -> Self {
        Self { panicked: Vec::new(), runs: 0 }
    }
    fn load(&mut self, label: &str, bytes: &[u8]) -> Option<Loaded> {
        self.runs += 1;
        match catch_unwind(AssertUnwindSafe(|| load_from_bytes(bytes))) {
            Ok(r) => Some(r),
            Err(_) => {
                self.panicked.push(label.to_string());
                None
            }
        }
    }
    fn finish(self) {
        assert!(self.panicked.is_empty(), "{} of {} mutations panicked: {:?}", self.panicked.len(), self.runs, self.panicked);
    }
}

/// Deterministic xorshift64* (no rand crate).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// ------------------------------------------------------------ byte-level damage

#[test]
fn truncation_at_every_offset_is_an_error() {
    let bytes = base_bytes();
    let mut h = Harness::new();
    for cut in 0..bytes.len() {
        if let Some(Ok(_)) = h.load(&format!("truncate@{cut}"), &bytes[..cut]) {
            panic!("truncation at {cut}/{} loaded without error", bytes.len());
        }
    }
    h.finish();
}

#[test]
fn bit_flips_never_panic_and_never_change_data_silently() {
    let bytes = base_bytes();
    let base = base_scene();
    let mut h = Harness::new();
    let mut rng = Rng(0x00B0_4E57_1735);
    let mut silent = Vec::new();
    let mut check = |h: &mut Harness, label: String, data: &[u8]| {
        if let Some(Ok((scene, report))) = h.load(&label, data)
            && scene != base
            && lost(&report) == 0
        {
            silent.push(label);
        }
    };
    // Every byte offset, one deterministic bit each, then 3 random bits.
    for off in 0..bytes.len() {
        for bit in [rng.below(8), rng.below(8), rng.below(8), rng.below(8)] {
            let mut m = bytes.clone();
            m[off] ^= 1 << bit;
            check(&mut h, format!("flip@{off}.{bit}"), &m);
        }
    }
    // Random multi-byte smashes and zeroed runs.
    for i in 0..1500 {
        let mut m = bytes.clone();
        let at = rng.below(m.len());
        let len = 1 + rng.below(32).min(m.len() - at - 1);
        for b in &mut m[at..at + len] {
            *b = if i % 2 == 0 { rng.next() as u8 } else { 0 };
        }
        check(&mut h, format!("smash#{i}@{at}+{len}"), &m);
    }
    h.finish();
    assert!(silent.is_empty(), "{} mutations changed the scene with no report: {:?}", silent.len(), &silent[..silent.len().min(10)]);
}

#[test]
fn garbage_inputs() {
    let mut h = Harness::new();
    let mut rng = Rng(7);
    let cases: Vec<(String, Vec<u8>)> = vec![
        ("empty".into(), vec![]),
        ("pk only".into(), b"PK".to_vec()),
        ("eocd only".into(), [b"PK\x05\x06".as_slice(), &[0u8; 18]].concat()),
        ("text".into(), b"not a zip at all".to_vec()),
        ("random 4k".into(), (0..4096).map(|_| rng.next() as u8).collect()),
        ("zeros 64k".into(), vec![0; 65536]),
        ("ff 4k".into(), vec![0xFF; 4096]),
    ];
    for (n, b) in cases {
        if let Some(Ok(_)) = h.load(&n, &b) {
            panic!("{n} loaded");
        }
    }
    h.finish();
}

// ------------------------------------------------------------ archive structure

#[test]
fn every_entry_removed() {
    let bytes = base_bytes();
    let mut h = Harness::new();
    for (name, _) in unpack(&bytes) {
        match h.load(&format!("remove {name}"), &without_entry(&bytes, &name)) {
            Some(Ok((_, r))) => assert!(lost(&r) > 0, "removing {name} loaded with no report"),
            Some(Err(e)) => assert!(matches!(e, ProjectError::Format(_) | ProjectError::Zip(_)), "{name}: {e}"),
            None => {}
        }
    }
    h.finish();
    // The two top-level entries and the required buffers are fatal; check one by name.
    let pos = buffer_entry_name(&bytes, "mesh/9/positions");
    let err = load_from_bytes(&without_entry(&bytes, &pos)).unwrap_err();
    assert!(matches!(err, ProjectError::Format(_)), "{err}");
    assert!(matches!(load_from_bytes(&without_entry(&bytes, "manifest.json")).unwrap_err(), ProjectError::Format(_)));
    assert!(matches!(load_from_bytes(&without_entry(&bytes, "scene.json")).unwrap_err(), ProjectError::Format(_)));
}

#[test]
fn missing_manifest_keys_are_fatal_or_reported() {
    let bytes = base_bytes();
    let man = json_entry(&bytes, "manifest.json");
    let keys: Vec<String> = man["buffers"].as_object().unwrap().keys().cloned().collect();
    let mut h = Harness::new();
    for k in &keys {
        let mut m = man.clone();
        m["buffers"].as_object_mut().unwrap().remove(k);
        match h.load(&format!("manifest minus {k}"), &with_json(&bytes, "manifest.json", &m)) {
            Some(Ok((s, r))) => {
                assert!(lost(&r) > 0, "{k}: dropped silently");
                assert_eq!(s.meshes.len(), 1);
            }
            Some(Err(e)) => assert!(matches!(e, ProjectError::Format(_)), "{k}: {e}"),
            None => {}
        }
    }
    h.finish();
}

#[test]
fn unknown_and_traversal_entries_are_reported_and_never_extracted() {
    let bytes = base_bytes();
    let base = base_scene();
    let mut h = Harness::new();
    let deep = "very/deep/".repeat(50);
    let names = [
        "extra.txt",
        "../evil.txt",
        "../../evil.bin",
        "/etc/passwd",
        "C:\\Windows\\evil.dll",
        "\\\\server\\share\\x",
        "buffers/../../x.bin",
        "buffers/not-a-hash.bin",
        "buffers/",
        ".",
        "a/./b",
        "nul\u{0}byte",
        deep.as_str(),
    ];
    for n in names {
        let b = with_entry(&bytes, n, b"payload");
        if let Some(r) = h.load(&format!("extra {n:?}"), &b) {
            let (scene, report) = r.unwrap_or_else(|e| panic!("extra entry {n:?} should load: {e}"));
            assert_eq!(scene, base);
            if !n.ends_with('/') {
                assert!(codes(&report).contains(&"PROJECT_UNKNOWN_ENTRY".to_string()), "{n:?}: {}", report.to_text());
            }
        }
    }
    h.finish();
}

#[test]
fn duplicate_entries_are_refused() {
    let bytes = base_bytes();
    // Same-length rename trick: the writer rejects duplicate names itself.
    let mut e = unpack(&bytes);
    let man = e.iter().find(|(n, _)| n == "manifest.json").unwrap().1.clone();
    e.push(("manifest.jsoz".into(), man));
    let dup = pack(&e);
    let patched: Vec<u8> = {
        let mut d = dup.clone();
        let (from, to) = (b"manifest.jsoz", b"manifest.json");
        let mut i = 0;
        while i + from.len() <= d.len() {
            if &d[i..i + from.len()] == from {
                d[i..i + from.len()].copy_from_slice(to);
            }
            i += 1;
        }
        d
    };
    let mut h = Harness::new();
    let r = h.load("duplicate manifest", &patched).unwrap();
    assert!(r.is_err(), "duplicate manifest must not load");
    h.finish();
}

// ------------------------------------------------------------ JSON damage

#[test]
fn malformed_and_wrongly_typed_json() {
    let bytes = base_bytes();
    let deep_open = "[".repeat(5000);
    let deep_obj = "{\"a\":".repeat(5000);
    let garbage: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("null", b"null".to_vec()),
        ("array", b"[]".to_vec()),
        ("number", b"42".to_vec()),
        ("truncated", b"{\"format\": \"bonew".to_vec()),
        ("trailing", b"{} {}".to_vec()),
        ("deep array", deep_open.into_bytes()),
        ("deep object", deep_obj.into_bytes()),
        ("binary", (0..=255u8).collect()),
        ("bom", [b"\xEF\xBB\xBF".as_slice(), b"{}"].concat()),
        ("invalid utf8", vec![b'{', b'"', 0xFF, 0xFE, b'"', b':', b'1', b'}']),
    ];
    let mut h = Harness::new();
    for entry in ["manifest.json", "scene.json"] {
        for (n, g) in &garbage {
            let r = h.load(&format!("{entry} <- {n}"), &replace_entry(&bytes, entry, g));
            match r {
                Some(Ok(_)) => panic!("{entry} <- {n} loaded"),
                Some(Err(e)) => assert!(matches!(e, ProjectError::Json(_) | ProjectError::Format(_)), "{entry} <- {n}: {e}"),
                None => {}
            }
        }
    }
    // Wrong types inside otherwise valid JSON.
    let man = json_entry(&bytes, "manifest.json");
    let scene = json_entry(&bytes, "scene.json");
    let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
    for (path, v) in [
        ("format", json!(7)),
        ("schema_version", json!(1.3)),
        ("schema_version", json!(null)),
        ("app_version", json!([])),
        ("buffers", json!("x")),
        ("buffers", json!([1, 2])),
    ] {
        let mut m = man.clone();
        m[path] = v.clone();
        cases.push((format!("manifest.{path}={v}"), with_json(&bytes, "manifest.json", &m)));
    }
    for k in man["buffers"].as_object().unwrap().keys() {
        for (field, v) in [("count", json!("3")), ("count", json!(-1)), ("count", json!(1.5)), ("dtype", json!("f64")), ("dtype", json!(3)), ("hash", json!(5)), ("hash", json!(""))] {
            let mut m = man.clone();
            m["buffers"][k][field] = v.clone();
            cases.push((format!("manifest.buffers[{k}].{field}={v}"), with_json(&bytes, "manifest.json", &m)));
        }
    }
    for (path, v) in [
        ("meshes", json!(5)),
        ("meshes", json!([1])),
        ("meshes", json!([{"id": "x"}])),
        ("nodes", json!({"a": 1})),
        ("skeletons", json!("s")),
        ("skeletons", json!([{"id": -1, "name": 1}])),
        ("unit_scale_meters", json!("big")),
        ("up_axis", json!("Q")),
        ("rig", json!("x")),
        ("rig", json!({"constraints": 4})),
        ("materials", json!(null)),
    ] {
        let mut s = scene.clone();
        s[path] = v.clone();
        cases.push((format!("scene.{path}={v}"), with_json(&bytes, "scene.json", &s)));
    }
    for (n, b) in &cases {
        if let Some(Ok((_, r))) = h.load(n, b) {
            // Loading is only acceptable when the loss is reported.
            assert!(lost(&r) > 0, "{n}: loaded with no report");
        }
    }
    h.finish();
}

#[test]
fn damaged_optional_sections_load_the_rest_and_say_so() {
    let bytes = base_bytes();
    let base = base_scene();
    let scene = json_entry(&bytes, "scene.json");
    for (key, bad) in [("extensions", json!([1, 2])), ("diagnostics", json!({"x": 1})), ("source_metadata", json!("zzz")), ("animations", json!(12))] {
        let mut s = scene.clone();
        s[key] = bad;
        let (loaded, report) = load_from_bytes(&with_json(&bytes, "scene.json", &s)).unwrap_or_else(|e| panic!("{key}: {e}"));
        assert!(
            report.entries.iter().any(|e| e.code == "PROJECT_SECTION_DAMAGED" && e.category == Category::Dropped && e.message.contains(key)),
            "{key}: {}",
            report.to_text()
        );
        assert_eq!(loaded.meshes, base.meshes, "{key}: geometry intact");
        assert_eq!(loaded.skeletons, base.skeletons);
        assert_eq!(loaded.rig, base.rig);
    }
    // A damaged required section is still fatal.
    let mut s = scene.clone();
    s["skeletons"] = json!("x");
    s["extensions"] = json!([1]);
    assert!(matches!(load_from_bytes(&with_json(&bytes, "scene.json", &s)).unwrap_err(), ProjectError::Json(_)));
}

#[test]
fn damaged_optional_buffers_are_dropped_with_a_report() {
    let bytes = base_bytes();
    let base = base_scene();
    for (key, check) in [
        ("mesh/9/normals", "normals"),
        ("mesh/9/tangents", "tangents"),
        ("mesh/9/uv0", "uv set 0"),
        ("mesh/9/uv1", "uv set 1"),
        ("mesh/9/color0", "color set 0"),
        ("mesh/9/morph0/normals", "normal deltas"),
    ] {
        let name = buffer_entry_name(&bytes, key);
        let mut data = unpack(&bytes).into_iter().find(|(n, _)| *n == name).unwrap().1;
        data[0] ^= 0xFF;
        let (s, r) = load_from_bytes(&replace_entry(&bytes, &name, &data)).unwrap_or_else(|e| panic!("{key}: {e}"));
        assert!(r.entries.iter().any(|e| e.code == "PROJECT_BUFFER_DAMAGED" && e.category == Category::Dropped && e.message.contains(check)), "{key}: {}", r.to_text());
        assert_eq!(s.meshes[0].positions, base.meshes[0].positions, "{key}: required geometry intact");
        assert_eq!(s.meshes[0].skin, base.meshes[0].skin);
        assert_ne!(s.meshes[0], base.meshes[0], "{key}: the damaged part is really gone");
    }
    // Required buffers are fatal, not emptied.
    for key in ["mesh/9/positions", "mesh/9/indices", "mesh/9/morph0/positions", "mesh/9/skin/counts", "mesh/9/skin/bones", "mesh/9/skin/weights"] {
        let name = buffer_entry_name(&bytes, key);
        let mut data = unpack(&bytes).into_iter().find(|(n, _)| *n == name).unwrap().1;
        data[0] ^= 0x55;
        assert!(load_from_bytes(&replace_entry(&bytes, &name, &data)).is_err(), "{key}");
    }
}

#[test]
fn scene_level_inconsistencies_are_typed_errors_or_reported() {
    let mut h = Harness::new();
    // Written with the real writer, so hashes and sizes are all valid.
    let mut bad_index = base_scene();
    bad_index.meshes[0].indices = vec![0, 1, 99];
    let mut short_skin = base_scene();
    short_skin.meshes[0].skin.as_mut().unwrap().influences_per_vertex.pop();
    let mut short_morph = base_scene();
    short_morph.meshes[0].blend_shapes[0].position_deltas.pop();
    let mut short_normals = base_scene();
    short_normals.meshes[0].normals.pop();
    let mut short_uv = base_scene();
    short_uv.meshes[0].uvs[0].pop();
    let mut short_morph_normals = base_scene();
    short_morph_normals.meshes[0].blend_shapes[0].normal_deltas.as_mut().unwrap().pop();

    for (n, s, fatal) in [
        ("index out of range", &bad_index, true),
        ("skin shorter than mesh", &short_skin, true),
        ("morph shorter than mesh", &short_morph, true),
        ("normals shorter than mesh", &short_normals, false),
        ("uv shorter than mesh", &short_uv, false),
        ("morph normals shorter than mesh", &short_morph_normals, false),
    ] {
        let r = h.load(n, &save_to_bytes(s).unwrap()).unwrap();
        match (r, fatal) {
            (Err(ProjectError::Format(_)), true) => {}
            (Ok((loaded, rep)), false) => {
                assert!(lost(&rep) > 0, "{n}: silent");
                assert_eq!(loaded.meshes[0].positions, s.meshes[0].positions);
            }
            (r, _) => panic!("{n}: unexpected {:?}", r.map(|(_, r)| r.to_text())),
        }
    }
    // Empty / huge-id scenes still round-trip without arithmetic panics.
    let mut ids = base_scene();
    ids.nodes[0].id = u32::MAX;
    ids.meshes[0].id = u32::MAX;
    ids.nodes[0].mesh = Some(u32::MAX);
    assert_eq!(load_from_bytes(&save_to_bytes(&ids).unwrap()).unwrap().0, ids);
    h.finish();
}

// ------------------------------------------------------------ sizes and counts

#[test]
fn absurd_buffer_counts_are_rejected() {
    let bytes = base_bytes();
    let man = json_entry(&bytes, "manifest.json");
    let keys: Vec<String> = man["buffers"].as_object().unwrap().keys().cloned().collect();
    let mut h = Harness::new();
    for k in &keys {
        for count in [u64::MAX, u64::MAX / 4, 1 << 61, 1 << 40, 0, 1_000_000] {
            let mut m = man.clone();
            m["buffers"][k]["count"] = json!(count);
            let label = format!("{k} count={count}");
            match h.load(&label, &with_json(&bytes, "manifest.json", &m)) {
                Some(Ok((_, r))) => assert!(lost(&r) > 0, "{label}: loaded silently"),
                Some(Err(e)) => assert!(matches!(e, ProjectError::Format(_)), "{label}: {e}"),
                None => {}
            }
        }
    }
    h.finish();
}

#[test]
fn zip_bomb_guard() {
    // Over the limit: patch the declared uncompressed size of every central
    // directory record so the total exceeds MAX_TOTAL_UNCOMPRESSED. Nothing
    // is allocated or read before the check.
    let bytes = base_bytes();
    let mut over = bytes.clone();
    let mut patched = 0;
    for i in 0..over.len().saturating_sub(46) {
        if over[i..i + 4] == *b"PK\x01\x02" {
            over[i + 24..i + 28].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
            patched += 1;
        }
    }
    assert!(patched >= 3);
    let mut h = Harness::new();
    let r = h.load("declared 2 GiB x n", &over).unwrap();
    let e = r.expect_err("oversize archive must not load");
    assert!(matches!(e, ProjectError::Format(_) | ProjectError::Zip(_)), "{e}");
    h.finish();
    assert!(load_from_bytes(&over).unwrap_err().to_string().contains("expands") || patched < 5);

    // Within the limit: a real 24 MiB deflate entry (compresses to ~24 KiB)
    // that nothing references loads, and is reported as unknown.
    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut out);
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (n, b) in unpack(&bytes) {
            zw.start_file(n.as_str(), stored).unwrap();
            zw.write_all(&b).unwrap();
        }
        zw.start_file("buffers/bomb.bin", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
        let chunk = vec![0u8; 1 << 20];
        for _ in 0..24 {
            zw.write_all(&chunk).unwrap();
        }
        zw.finish().unwrap();
    }
    let bomb = out.into_inner();
    assert!(bomb.len() < 200_000, "bomb is small on disk: {}", bomb.len());
    let (s, r) = load_from_bytes(&bomb).unwrap();
    assert_eq!(s, base_scene());
    assert!(codes(&r).contains(&"PROJECT_UNKNOWN_ENTRY".to_string()));

    // Within the limit but referenced as a buffer: read (bounded by its real
    // size), rejected by the hash, never trusted.
    let mut m2 = json_entry(&bytes, "manifest.json");
    m2["buffers"]["mesh/9/positions"]["hash"] = json!("../../etc/passwd");
    assert!(matches!(load_from_bytes(&with_json(&bytes, "manifest.json", &m2)).unwrap_err(), ProjectError::Format(_)));
}

const _: () = assert!(bw_project::MAX_TOTAL_UNCOMPRESSED >= (1 << 30) && bw_project::MAX_TOTAL_UNCOMPRESSED <= (64 << 30));

// ------------------------------------------------------------ versions

#[test]
fn future_and_odd_versions() {
    let bytes = base_bytes();
    let man = json_entry(&bytes, "manifest.json");
    let mut h = Harness::new();
    for (v, ok) in [
        ("1.3", true),
        ("1.4", true),
        ("1.5", true),
        ("1.99", true),
        ("1.0", true),
        ("2.0", false),
        ("0.9", false),
        ("99.0", false),
        ("1", false),
        ("", false),
        ("1.", false),
        (".3", false),
        ("1.x", false),
        ("-1.0", false),
        ("1.-3", false),
        ("99999999999999999999.1", false),
        ("1.4294967296", false),
        ("1.3.0", false),
        ("v1.3", false),
    ] {
        let mut m = man.clone();
        m["schema_version"] = json!(v);
        match h.load(&format!("version {v:?}"), &with_json(&bytes, "manifest.json", &m)) {
            Some(Ok(_)) => assert!(ok, "{v:?} loaded"),
            Some(Err(e)) => {
                assert!(!ok || v == "1.0", "{v:?}: {e}");
                assert!(matches!(e, ProjectError::UnsupportedVersion(_)), "{v:?}: {e}");
            }
            None => {}
        }
    }
    h.finish();
    let mut m = man.clone();
    m["schema_version"] = json!("1.99");
    let (_, r) = load_from_bytes(&with_json(&bytes, "manifest.json", &m)).unwrap();
    assert!(codes(&r).contains(&"PROJECT_NEWER_MINOR".to_string()));
}

// ------------------------------------------------------------ files

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("bw_corrupt_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn file_level_failures_are_typed() {
    let d = temp_dir("files");
    assert!(matches!(bw_project::load(&d.join("missing.bonewrite")).unwrap_err(), ProjectError::Io(_)));
    assert!(bw_project::load(&d).is_err(), "a directory is not a project");
    let empty = d.join("empty.bonewrite");
    std::fs::write(&empty, b"").unwrap();
    assert!(bw_project::load(&empty).is_err());
    assert!(verify_archive(&empty).is_err());
    let good = d.join("good.bonewrite");
    bw_project::save(&base_scene(), &good).unwrap();
    verify_archive(&good).unwrap();
    assert_eq!(bw_project::load(&good).unwrap().0, base_scene());
    // Half-written file (crash mid-write): every prefix fails verification.
    let bytes = std::fs::read(&good).unwrap();
    let half = d.join("half.bonewrite");
    for cut in (0..bytes.len()).step_by(7) {
        std::fs::write(&half, &bytes[..cut]).unwrap();
        assert!(verify_archive(&half).is_err(), "prefix {cut} verified");
        assert!(bw_project::load(&half).is_err());
    }
    // A failed save leaves the target untouched and no temp file behind.
    let blocked = d.join("blocked.bonewrite");
    std::fs::create_dir_all(blocked.join("sub")).unwrap(); // a non-empty directory in the way
    assert!(bw_project::save(&base_scene(), &blocked).is_err());
    assert!(!blocked.with_extension("bonewrite.tmp").exists(), "temp file cleaned up after failure");
    // verify_archive rejects wrong format and future versions.
    let mut man = json_entry(&bytes, "manifest.json");
    man["format"] = json!("other");
    std::fs::write(&half, with_json(&bytes, "manifest.json", &man)).unwrap();
    assert!(matches!(verify_archive(&half).unwrap_err(), ProjectError::Format(_)));
    let mut man = json_entry(&bytes, "manifest.json");
    man["schema_version"] = json!("2.0");
    std::fs::write(&half, with_json(&bytes, "manifest.json", &man)).unwrap();
    assert!(matches!(verify_archive(&half).unwrap_err(), ProjectError::UnsupportedVersion(_)));
    let _ = std::fs::remove_dir_all(&d);
}

// ------------------------------------------------------------ skeleton files

#[test]
fn skeleton_file_damage_never_panics() {
    let scene = base_scene();
    let (bytes, _) = save_skeleton(&scene, 3).unwrap();
    let target = IrScene::default();
    let mut rng = Rng(99);
    let mut panicked = Vec::new();
    let mut run = |label: String, data: &[u8]| {
        let r = catch_unwind(AssertUnwindSafe(|| {
            if let Ok((cmd, _)) = load_skeleton(&target, data) {
                let mut t = target.clone();
                let _ = cmd.apply(&mut t);
            }
        }));
        if r.is_err() {
            panicked.push(label);
        }
    };
    for cut in 0..bytes.len() {
        run(format!("skel truncate@{cut}"), &bytes[..cut]);
    }
    for off in 0..bytes.len() {
        let mut m = bytes.clone();
        m[off] ^= 1 << rng.below(8);
        run(format!("skel flip@{off}"), &m);
    }
    // Structured damage on the parsed document.
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    for (path, bad) in [
        ("skeleton", json!(null)),
        ("skeleton", json!({"id": 4294967295u64, "name": "x", "bones": [], "root_count": 0})),
        ("constraints", json!("x")),
        ("constraints", json!([{}])),
        ("expressions", json!([{"id": 4294967295u64, "name": "e"}])),
        ("selection_sets", json!([{"name": 1}])),
        ("format", json!(3)),
        ("version", json!(null)),
        ("version", json!("")),
        ("version", json!("1.99")),
    ] {
        let mut m = v.clone();
        m[path] = bad;
        run(format!("skel {path}"), &serde_json::to_vec(&m).unwrap());
    }
    assert!(panicked.is_empty(), "{} skeleton mutations panicked: {panicked:?}", panicked.len());
    // Ids at the u32 limit are a typed error, not an overflow.
    let mut full = IrScene::default();
    full.skeletons.push(IrSkeleton { id: u32::MAX, name: "x".into(), bones: vec![], root_count: 0 });
    assert!(matches!(load_skeleton(&full, &bytes), Err(ProjectError::Format(_))));
}
