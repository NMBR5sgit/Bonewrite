//! Parsed STL → welded IR meshes through the host scene API.

use crate::parse::{self, Solid};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::collections::HashMap;
use std::path::Path;

type R<T> = Result<T, i32>;

/// A welded solid.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Welded {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// Facets dropped because they repeat a welded vertex.
    pub degenerate: usize,
    /// Kept facets with distinct vertices but zero area.
    pub zero_area: usize,
    /// Facets with a non-zero stored normal (not imported).
    pub stored_normals: usize,
    /// Stored normals pointing against the vertex winding.
    pub winding_mismatch: usize,
}

/// Exact-match key; `-0.0` and `0.0` weld.
fn key(p: [f32; 3]) -> [u32; 3] {
    p.map(|x| (x + 0.0).to_bits())
}

fn cross(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f64; 3] {
    let (a, b, c) = (a.map(f64::from), b.map(f64::from), c.map(f64::from));
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ]
}

/// Weld identical positions in first-appearance order (linear, hashed).
pub(crate) fn weld(s: &Solid) -> Welded {
    let mut w = Welded::default();
    let mut map: HashMap<[u32; 3], u32> = HashMap::new();
    for f in &s.facets {
        let k = f.v.map(key);
        if k[0] == k[1] || k[1] == k[2] || k[0] == k[2] {
            w.degenerate += 1;
            continue;
        }
        let g = cross(f.v[0], f.v[1], f.v[2]);
        if g == [0.0; 3] {
            w.zero_area += 1;
        }
        if f.normal != [0.0; 3] {
            w.stored_normals += 1;
            let dot = g[0] * f64::from(f.normal[0])
                + g[1] * f64::from(f.normal[1])
                + g[2] * f64::from(f.normal[2]);
            if dot < 0.0 {
                w.winding_mismatch += 1;
            }
        }
        for (i, k) in k.into_iter().enumerate() {
            let next = w.positions.len() as u32;
            let ix = *map.entry(k).or_insert_with(|| {
                w.positions.push(f.v[i]);
                next
            });
            w.indices.push(ix);
        }
    }
    w
}

pub fn import(host: Host<'_>, path: &str, scene: *mut RigScene) -> R<()> {
    let mut w = SceneWriter::new(host, scene);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "parsing STL")?;
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut stl = parse::parse(&bytes, &stem, &mut |f| {
        host.checkpoint(0.05 + 0.6 * f, "parsing STL")
    })?;
    let size = bytes.len();
    drop(bytes);
    let mut tally = std::mem::take(&mut stl.tally);

    if stl.error_count > 0 {
        for e in &stl.errors {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
        }
        if stl.error_count > stl.errors.len() {
            w.report(
                RIG_CAT_ERROR,
                RIG_SEV_HIGH,
                "STL_ERRORS_TRUNCATED",
                &format!(
                    "{} further error(s) not listed",
                    stl.error_count - stl.errors.len()
                ),
            );
        }
        tally.flush(&mut w);
        return Err(RIG_ERR_FORMAT);
    }

    w.set_metadata("format", "\"stl\"")?;
    w.set_metadata("source_unit_scale_meters", "1.0")?;
    w.set_metadata("source_right_handed", "true")?;
    w.report(
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "STL_UNITS_ASSUMED",
        "units unspecified, assumed metres (STL carries no unit)",
    );
    w.report(
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "STL_AXES_ASSUMED",
        "STL has no axis convention; coordinates imported unchanged and read as Y-up",
    );

    host.checkpoint(0.7, "welding")?;
    let (mut meshes, mut facets, mut verts, mut tris) = (0usize, 0usize, 0usize, 0usize);
    let (mut stored, mut mismatch) = (0usize, 0usize);
    let mut empty = 0usize;
    for s in &stl.solids {
        facets += s.facets.len();
        let wd = weld(s);
        tally.add(
            "STL_DEGENERATE_FACETS",
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "facets repeating a vertex (zero area, no topology) dropped",
            wd.degenerate,
        );
        tally.add(
            "STL_ZERO_AREA_FACETS",
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "zero-area facets with distinct vertices kept",
            wd.zero_area,
        );
        stored += wd.stored_normals;
        mismatch += wd.winding_mismatch;
        if wd.indices.is_empty() {
            empty += 1;
            continue;
        }
        let h = w.add_mesh(&s.name, &wd.positions, &wd.indices)?;
        // One material-less submesh over the whole mesh, the shape every
        // importer gives a single unassigned primitive (round trips stable).
        w.add_submesh(h, 0, wd.indices.len() as u32, -1)?;
        w.add_node(&s.name, -1, RigTrs::IDENTITY, h, -1)?;
        meshes += 1;
        verts += wd.positions.len();
        tris += wd.indices.len() / 3;
    }
    tally.add(
        "STL_EMPTY_SOLIDS_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "solids without usable facets not emitted (their names are lost)",
        empty,
    );
    tally.add(
        "STL_NORMALS_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "stored facet normals not imported: positions are welded for rigging and the mesh has no normals (consumers compute them)",
        stored,
    );
    tally.add(
        "STL_NORMALS_WINDING_MISMATCH",
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "stored facet normals opposing the vertex winding; the winding was kept",
        mismatch,
    );
    if meshes == 0 {
        w.report(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "STL_NO_FACETS",
            "the file has no usable facets; no mesh was imported",
        );
    }
    let kind = if stl.binary { "binary" } else { "ASCII" };
    let header = if stl.binary {
        format!("; header '{}'", stl.header)
    } else {
        String::new()
    };
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "STL_READ",
        &format!("{kind} STL, {size} bytes: {} solid(s), {facets} facet(s) -> {meshes} mesh(es), {verts} welded vertices, {tris} triangles; no materials, UVs or skeleton{header}", stl.solids.len()),
    );
    tally.flush(&mut w);
    host.progress(1.0, "STL imported");
    Ok(())
}
