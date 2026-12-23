//! fmt_stl tests through the real plugin host: ASCII fixture, generated
//! binary twins, report codes, malformed input, determinism.

use super::*;
use bw_core::{Category, FidelityReport};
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

fn import(p: &Path) -> ImportOutcome {
    reg()
        .import(p, OpOptions::default())
        .unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries
        .iter()
        .find(|e| e.code == code)
        .unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn plugin_err(r: Result<ImportOutcome, HostError>) -> (i32, FidelityReport) {
    match r {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!(
            "expected plugin error, got {:?}",
            other.map(|o| o.report.to_text())
        ),
    }
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_stl_{tag}_{}_{n}", std::process::id()));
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

type F = ([f32; 3], [[f32; 3]; 3], u16);

/// Binary STL bytes: 80-byte header, count, 50-byte records.
fn binary(header: &[u8], facets: &[F]) -> Vec<u8> {
    let mut b = vec![0u8; 80];
    b[..header.len()].copy_from_slice(header);
    b.extend((facets.len() as u32).to_le_bytes());
    for (n, v, a) in facets {
        for x in n.iter().chain(v.iter().flatten()) {
            b.extend(x.to_le_bytes());
        }
        b.extend(a.to_le_bytes());
    }
    b
}

/// The ASCII fixture's facets, through the crate's own parser.
fn fixture_facets() -> Vec<F> {
    let bytes = std::fs::read(fixtures().join("cube_ascii.stl")).unwrap();
    let s = parse::parse(&bytes, "x", &mut |_| Ok(())).unwrap();
    assert!(s.errors.is_empty() && !s.binary);
    s.solids[0]
        .facets
        .iter()
        .map(|f| (f.normal, f.v, 0))
        .collect()
}

fn signed_volume(m: &bw_ir::IrMesh) -> f64 {
    m.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| m.positions[i as usize].map(f64::from));
            (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0]))
                / 6.0
        })
        .sum()
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_ranks_ascii_above_binary_headers() {
    assert_eq!(sniff(b"solid cube\n  facet normal 0 0 1\n"), 90);
    assert_eq!(sniff(b"\xEF\xBB\xBF  SOLID x\n"), 60);
    assert_eq!(sniff(b"solid"), 60);
    assert_eq!(sniff(b"solid exported\0\0\0\x01"), 30);
    assert_eq!(sniff(b"solidworks"), 0);
    assert_eq!(sniff(b"binary header\0\0"), 0);
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 0);
    assert_eq!(sniff(b"v 1 2 3\n"), 0);
    assert_eq!(sniff(b""), 0);
}

// ------------------------------------------------------------------ fixture

#[test]
fn ascii_cube_fixture_is_welded_closed_and_outward() {
    let out = import(&fixtures().join("cube_ascii.stl"));
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(!r.has_errors(), "{}", r.to_text());
    assert!(
        s.skeletons.is_empty() && s.materials.is_empty(),
        "STL never claims a skeleton or materials"
    );
    assert_eq!(s.meshes.len(), 1);
    assert_eq!(s.nodes.len(), 1);
    assert_eq!(s.nodes[0].name, "cube");
    let m = &s.meshes[0];
    assert_eq!(m.name, "cube");
    assert_eq!(m.positions.len(), 8, "welded on exact positions");
    assert_eq!(m.indices.len(), 36);
    assert_eq!(m.positions[0], [0.0, 0.0, 0.0]);
    assert_eq!(m.positions[1], [0.0, 1.0, 0.0], "first-appearance order");
    assert!(m.normals.is_empty() && m.uvs.is_empty() && m.colors.is_empty());
    assert_eq!(
        m.submeshes.len(),
        1,
        "one material-less submesh over the whole mesh"
    );
    assert_eq!(
        (
            m.submeshes[0].start,
            m.submeshes[0].count,
            m.submeshes[0].material
        ),
        (0, 36, None)
    );
    assert!(
        (signed_volume(m) - 1.0).abs() < 1e-12,
        "winding kept (outward, volume +1)"
    );
    for (code, cat) in [
        ("STL_UNITS_ASSUMED", Category::Warning),
        ("STL_AXES_ASSUMED", Category::Warning),
        ("STL_NORMALS_DROPPED", Category::Dropped),
        ("STL_READ", Category::Read),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}");
    }
    assert!(entry(r, "STL_NORMALS_DROPPED").message.contains("count 12"));
    assert!(entry(r, "STL_READ").message.starts_with("ASCII STL"));
    assert!(!has(r, "STL_NORMALS_WINDING_MISMATCH"));
    assert_eq!(s.source_metadata.format.as_deref(), Some("stl"));
}

#[test]
fn ascii_and_binary_give_the_same_welded_mesh() {
    let t = Tmp::new("twin");
    let bin = t.write(
        "cube.stl",
        binary(b"Bonewrite test cube", &fixture_facets()),
    );
    let a = import(&fixtures().join("cube_ascii.stl"));
    let b = import(&bin);
    assert_eq!(a.scene.meshes, b.scene.meshes);
    assert_eq!(a.scene.nodes, b.scene.nodes);
    assert!(
        entry(&b.report, "STL_READ")
            .message
            .contains("header 'Bonewrite test cube'")
    );
}

#[test]
fn import_is_deterministic() {
    let t = Tmp::new("det");
    for p in [
        fixtures().join("cube_ascii.stl"),
        t.write("c.stl", binary(b"", &fixture_facets())),
    ] {
        let (a, b) = (import(&p), import(&p));
        assert_eq!(a.scene, b.scene);
        assert_eq!(a.report, b.report);
    }
}

// ------------------------------------------------------------------ mapping

#[test]
fn binary_with_solid_header_attributes_and_magics_colour() {
    let mut f = fixture_facets();
    f[0].2 = 0x7C1F;
    f[5].2 = 1;
    let t = Tmp::new("attr");
    let out = import(&t.write(
        "a.stl",
        binary(b"solid fake ascii COLOR=\xff\x00\x00\xff", &f),
    ));
    let r = &out.report;
    assert_eq!(out.scene.meshes[0].positions.len(), 8);
    assert!(
        entry(r, "STL_READ").message.starts_with("binary STL"),
        "size check wins over a 'solid' header"
    );
    assert_eq!(
        entry(r, "STL_ATTRIBUTES_DROPPED").category,
        Category::Dropped
    );
    assert!(
        entry(r, "STL_ATTRIBUTES_DROPPED")
            .message
            .contains("count 2")
    );
    assert_eq!(
        entry(r, "STL_HEADER_COLOR_DROPPED").category,
        Category::Dropped
    );
}

#[test]
fn multiple_ascii_solids_become_meshes_with_nodes() {
    let t = Tmp::new("multi");
    let tri = |z: i32| {
        format!(
            "facet normal 0 0 1\nouter loop\nvertex 0 0 {z}\nvertex 1 0 {z}\nvertex 0 1 {z}\nendloop\nendfacet\n"
        )
    };
    let p = t.write(
        "parts.stl",
        format!(
            "solid top\n{}endsolid top\nsolid\n{}{}endsolid\nsolid empty\nendsolid empty\n",
            tri(1),
            tri(0),
            tri(2)
        ),
    );
    let out = import(&p);
    let names: Vec<&str> = out.scene.meshes.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["top", "parts_1"]);
    assert_eq!(out.scene.nodes.len(), 2);
    assert!(
        out.scene
            .nodes
            .iter()
            .zip(&out.scene.meshes)
            .all(|(n, m)| n.mesh == Some(m.id) && n.name == m.name && n.parent.is_none())
    );
    assert_eq!(out.scene.meshes[1].positions.len(), 6);
    assert!(
        entry(&out.report, "STL_EMPTY_SOLIDS_DROPPED")
            .message
            .contains("count 1")
    );
}

#[test]
fn degenerate_zero_area_signed_zero_and_winding_mismatch() {
    let n = [0.0, 0.0, 1.0];
    let f: Vec<F> = vec![
        (n, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], 0),
        (n, [[-0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]], 0), // -0.0 welds with 0.0
        (n, [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [1.0, 1.0, 0.0]], 0),  // repeats a vertex: dropped
        (n, [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [2.0, 2.0, 0.0]], 0),  // collinear: kept
        (n, [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 0.0]], 0),  // clockwise vs +Z normal
    ];
    let t = Tmp::new("deg");
    let out = import(&t.write("d.stl", binary(b"", &f)));
    let m = &out.scene.meshes[0];
    assert_eq!(m.positions.len(), 5);
    assert_eq!(m.indices.len(), 12);
    assert_eq!(&m.indices[3..6], &[0, 1, 3]);
    let r = &out.report;
    assert!(
        entry(r, "STL_DEGENERATE_FACETS")
            .message
            .contains("count 1")
    );
    assert_eq!(
        entry(r, "STL_DEGENERATE_FACETS").category,
        Category::Dropped
    );
    assert!(entry(r, "STL_ZERO_AREA_FACETS").message.contains("count 1"));
    assert!(
        entry(r, "STL_NORMALS_WINDING_MISMATCH")
            .message
            .contains("count 1")
    );
}

#[test]
fn files_without_facets_import_empty_with_a_warning() {
    let t = Tmp::new("empty");
    for (name, data) in [
        ("a.stl", b"solid nothing\nendsolid nothing\n".to_vec()),
        ("b.stl", binary(b"", &[])),
    ] {
        let out = import(&t.write(name, data));
        assert!(out.scene.meshes.is_empty() && out.scene.nodes.is_empty());
        assert!(!out.report.has_errors());
        assert_eq!(
            entry(&out.report, "STL_NO_FACETS").category,
            Category::Warning
        );
    }
}

// ------------------------------------------------------------------ errors

#[test]
fn truncated_absurd_and_malformed_files_fail_cleanly() {
    let t = Tmp::new("bad");
    let good = binary(b"", &fixture_facets());
    let mut absurd = good.clone();
    absurd[80..84].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut nan = good.clone();
    nan[84 + 12..84 + 16].copy_from_slice(&f32::INFINITY.to_le_bytes());
    for (i, (data, code, needle)) in [
        (
            good[..good.len() - 7].to_vec(),
            "STL_TRUNCATED",
            "declares 12 facets",
        ),
        (absurd, "STL_TRUNCATED", "declares 4294967295 facets"),
        (good[..50].to_vec(), "STL_TRUNCATED", "84-byte"),
        (nan, "STL_NON_FINITE", "facet 0"),
        (
            b"solid x\nfacet normal 0 0 1\nouter loop\nvertex 1 2 three\n".to_vec(),
            "STL_BAD_NUMBER",
            "line 4:",
        ),
        (
            b"solid x\nfacet normal 0 0 1\nouter loop\n".to_vec(),
            "STL_TRUNCATED",
            "inside a facet",
        ),
        (
            b"solid x\nendsolid\nnot stl\n".to_vec(),
            "STL_ASCII_SYNTAX",
            "line 3:",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (rc, r) =
            plugin_err(reg().import(&t.write(&format!("bad{i}.stl"), data), OpOptions::default()));
        assert_eq!(rc, RIG_ERR_FORMAT);
        let e = entry(&r, code);
        assert_eq!(e.category, Category::Error);
        assert!(e.message.contains(needle), "{code}: {}", e.message);
    }
}

#[test]
fn garbage_never_panics() {
    let t = Tmp::new("junk");
    for len in [0usize, 1, 83, 84, 133, 134, 135, 4096] {
        let bytes: Vec<u8> = (0..len as u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 7) as u8)
            .collect();
        let r = reg().import(
            &t.write(&format!("j{len}.stl"), &bytes),
            OpOptions::default(),
        );
        assert!(
            matches!(r, Err(HostError::Plugin { .. }) | Ok(_)),
            "{len}: {:?}",
            r.as_ref().err()
        );
    }
}

#[test]
fn large_binary_welds_linearly() {
    // A 300 x 300 grid of quads: 180 000 facets, 90 601 welded vertices.
    let n = 300usize;
    let mut f: Vec<F> = Vec::with_capacity(n * n * 2);
    for y in 0..n {
        for x in 0..n {
            let p = |dx: usize, dy: usize| [(x + dx) as f32, (y + dy) as f32, 0.0];
            f.push(([0.0, 0.0, 1.0], [p(0, 0), p(1, 0), p(1, 1)], 0));
            f.push(([0.0, 0.0, 1.0], [p(0, 0), p(1, 1), p(0, 1)], 0));
        }
    }
    let t = Tmp::new("big");
    let out = import(&t.write("grid.stl", binary(b"", &f)));
    let m = &out.scene.meshes[0];
    assert_eq!(m.positions.len(), (n + 1) * (n + 1));
    assert_eq!(m.indices.len(), n * n * 6);
}

// ------------------------------------------------------------------ registry

#[test]
fn stl_has_importer_and_exporter_selected_by_extension() {
    let r = reg();
    assert!(
        r.get(PLUGIN_ID)
            .is_some_and(|p| p.has_importer() && p.has_exporter())
    );
    let scene = import(&fixtures().join("cube_ascii.stl")).scene;
    let t = Tmp::new("exp");
    let out = r
        .export(&scene, &t.0.join("out.stl"), OpOptions::default())
        .unwrap();
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(t.0.join("out.stl").is_file());
    // Another extension still has no exporter.
    assert!(matches!(
        r.export(&scene, &t.0.join("out.xyz"), OpOptions::default()),
        Err(HostError::NoExporter(_))
    ));
}
