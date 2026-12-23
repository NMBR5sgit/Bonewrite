//! IR → STL (binary by default, ASCII by option) with an in-house writer. All
//! meshes are merged into one solid with node world transforms applied. The
//! same `build` runs for `validate` (option-independent issues only, the host
//! passes no options there) and `write`. Output is deterministic: no
//! timestamps, triangles in scene order, numbers in Rust's shortest
//! round-trip `f32` form (ASCII) or raw little-endian `f32` (binary), `-0`
//! normalised to `0`.

use bw_math::{
    IDENTITY, Mat4, Trs, cross, dot, mat4_max_abs_diff, mat4_mul, mat4_transform_point, normalize,
    sub,
};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value;
use std::fmt::Write as _;

pub(crate) struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
    /// Depends on the export options or the transformed coordinates, so only
    /// `write` reports it; `validate` reports the rest.
    pub by_option: bool,
}

/// Export options (schema: `export_schema` in lib.rs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Opts {
    /// ASCII instead of binary.
    pub ascii: bool,
    /// Multiplier applied to the canonical metres (1000 = millimetres).
    pub scale: f64,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            ascii: false,
            scale: 1.0,
        }
    }
}

impl Opts {
    pub(crate) fn parse(json: &str) -> Self {
        let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        Self {
            ascii: v.get("format").and_then(Value::as_str) == Some("ascii"),
            scale: v
                .get("scale")
                .and_then(Value::as_f64)
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0),
        }
    }
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn add(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue {
            category,
            severity,
            code,
            message,
            by_option: false,
        });
    }
    fn add_opt(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue {
            category,
            severity,
            code,
            message,
            by_option: true,
        });
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SOLID: &str = "Bonewrite";

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, Opts::default())
        .1
        .into_iter()
        .filter(|i| !i.by_option)
        .collect()
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, opts: Opts) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building STL");
    let (out, issues) = build(&r, opts);
    for i in issues
        .iter()
        .filter(|i| i.by_option || i.category == RIG_CAT_ERROR)
    {
        let (c, m) = (c_string(i.code), c_string(&i.message));
        (host.raw().scene_report)(
            scene as *mut RigScene,
            i.category,
            i.severity,
            c.as_ptr(),
            m.as_ptr(),
        );
    }
    let Some(bytes) = out else {
        return Err(RIG_ERR_FORMAT);
    };
    host.checkpoint(0.8, "writing")?;
    host.write_file(path, &bytes)?;
    host.progress(1.0, "STL written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for i in 0..n {
        let mut chain = vec![i];
        while let Some(&c) = chain.last() {
            match usize::try_from(nodes[c].parent)
                .ok()
                .filter(|&p| p < n && world[p].is_none() && chain.len() <= n)
            {
                Some(p) if !chain.contains(&p) => chain.push(p),
                _ => break,
            }
        }
        for &c in chain.iter().rev() {
            if world[c].is_none() {
                let l = Trs {
                    t: nodes[c].local.t,
                    r: nodes[c].local.r,
                    s: nodes[c].local.s,
                }
                .to_mat4();
                let pw = usize::try_from(nodes[c].parent)
                    .ok()
                    .filter(|&p| p < n && p != c)
                    .and_then(|p| world[p]);
                world[c] = Some(pw.map_or(l, |p| mat4_mul(&p, &l)));
            }
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

fn det3(m: &Mat4) -> f64 {
    dot(
        cross([m[0], m[1], m[2]], [m[4], m[5], m[6]]),
        [m[8], m[9], m[10]],
    )
}

fn unit_label(scale: f64) -> String {
    if scale == 1.0 {
        "metres".into()
    } else if scale == 1000.0 {
        "millimetres".into()
    } else if scale == 100.0 {
        "centimetres".into()
    } else {
        format!("metres x {scale}")
    }
}

/// Binary header: 80 bytes, NUL padded, never starting with `solid`.
fn header(scale: f64) -> [u8; 80] {
    let text = format!(
        "Bonewrite STL exporter {VERSION}; unit: {}",
        unit_label(scale)
    );
    let mut h = [0u8; 80];
    for (d, s) in h.iter_mut().zip(text.bytes().filter(u8::is_ascii)) {
        *d = s;
    }
    h
}

fn num(out: &mut String, v: f32) {
    let _ = write!(out, "{}", v + 0.0); // -0.0 -> 0.0
}

// ------------------------------------------------------------------ build

type Tri = [[f32; 3]; 3];

pub(crate) fn build(r: &SceneReader, opts: Opts) -> (Option<Vec<u8>>, Vec<Issue>) {
    let mut is = Issues::default();
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let mesh_count = r.mesh_count();

    let sk = r.skeleton_count();
    if sk > 0 {
        let bones: usize = (0..sk).filter_map(|s| r.skeleton(s)).map(|(_, n)| n).sum();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "STL_SKELETONS_DROPPED",
            format!("{sk} skeleton(s) with {bones} bone(s) not written: STL has no skeleton"),
        );
    }
    if r.extension_count() > 0 {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "STL_EXTENSIONS_DROPPED",
            format!("{} extension-bag entr(y/ies) have no STL representation; use .bonewrite or glTF to keep them", r.extension_count()),
        );
    }
    if r.material_count() > 0 {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "STL_MATERIALS_DROPPED",
            format!("{} material(s) and every submesh material assignment not written: STL has no materials", r.material_count()),
        );
    }

    // Per-mesh data STL cannot carry, and the triangles to write.
    let mut meshes: Vec<Option<Vec<[u32; 3]>>> = Vec::with_capacity(mesh_count);
    let (mut skins, mut morphs, mut uvs, mut colors, mut normals, mut tangents) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut empty, mut trailing, mut bad_tris) = (0usize, 0usize, 0usize);
    for mi in 0..mesh_count {
        let Some(m) = r.mesh(mi) else {
            meshes.push(None);
            continue;
        };
        let vc = m.positions.len();
        if vc == 0 {
            empty += 1;
            meshes.push(None);
            continue;
        }
        if m.skin_skeleton >= 0 || r.skin(mi).is_some() {
            skins += 1;
        }
        morphs += m.morph_count;
        uvs += (m.uv_set_count > 0) as usize;
        colors += (m.color_set_count > 0) as usize;
        normals += r
            .vertex_attr(mi, RIG_ATTR_NORMAL, 0)
            .is_some_and(|a| !a.is_empty()) as usize;
        tangents += r
            .vertex_attr(mi, RIG_ATTR_TANGENT, 0)
            .is_some_and(|a| !a.is_empty()) as usize;
        trailing += m.indices.len() % 3;
        let all = m.indices.as_chunks::<3>().0;
        let good: Vec<[u32; 3]> = all
            .iter()
            .copied()
            .filter(|t| t.iter().all(|&i| (i as usize) < vc))
            .collect();
        bad_tris += all.len() - good.len();
        meshes.push(Some(good));
    }
    let mut dropped = |n: usize, sev, code: &'static str, what: &str| {
        if n > 0 {
            is.add(
                RIG_CAT_DROPPED,
                sev,
                code,
                what.replace("{n}", &n.to_string()),
            );
        }
    };
    dropped(
        empty,
        RIG_SEV_MEDIUM,
        "STL_EMPTY_MESH",
        "{n} mesh(es) without vertices not written",
    );
    dropped(
        skins,
        RIG_SEV_HIGH,
        "STL_SKIN_WEIGHTS_DROPPED",
        "skin weights of {n} mesh(es) not written: STL has no skinning",
    );
    dropped(
        morphs,
        RIG_SEV_MEDIUM,
        "STL_MORPHS_DROPPED",
        "{n} morph target(s) not written: STL has no morph targets",
    );
    dropped(
        uvs,
        RIG_SEV_MEDIUM,
        "STL_UVS_DROPPED",
        "UV sets of {n} mesh(es) not written: STL has no texture coordinates",
    );
    dropped(
        colors,
        RIG_SEV_LOW,
        "STL_COLORS_DROPPED",
        "vertex colours of {n} mesh(es) not written (the binary attribute bytes stay 0)",
    );
    dropped(
        normals,
        RIG_SEV_LOW,
        "STL_VERTEX_NORMALS_DROPPED",
        "per-vertex normals of {n} mesh(es) not written: STL stores one normal per facet, recomputed from the winding",
    );
    dropped(
        tangents,
        RIG_SEV_LOW,
        "STL_TANGENTS_DROPPED",
        "tangents of {n} mesh(es) not written: STL has no tangents",
    );
    dropped(
        trailing,
        RIG_SEV_LOW,
        "STL_TRAILING_INDICES",
        "{n} trailing index(es) not forming a triangle not written",
    );
    dropped(
        bad_tris,
        RIG_SEV_MEDIUM,
        "STL_BAD_TRIANGLES",
        "{n} triangle(s) with an out-of-range vertex index not written",
    );

    // Instances: one per mesh-bearing node; meshes no node uses once, untransformed.
    let worlds = node_worlds(&nodes);
    let mut insts: Vec<(usize, Mat4)> = Vec::new();
    let mut referenced = vec![false; mesh_count];
    for (i, n) in nodes.iter().enumerate() {
        if let Some(m) = usize::try_from(n.mesh).ok().filter(|&m| m < mesh_count) {
            referenced[m] = true;
            if meshes[m].is_some() {
                insts.push((m, worlds[i]));
            }
        }
    }
    let flat = nodes.iter().filter(|n| n.parent >= 0 || n.mesh < 0).count();
    if flat > 0 {
        is.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "STL_HIERARCHY_FLATTENED", format!("{flat} node(s) are parents or carry no mesh; STL has no node hierarchy, so only geometry is written"));
    }
    let unplaced: Vec<usize> = (0..mesh_count)
        .filter(|&m| !referenced[m] && meshes[m].is_some())
        .collect();
    if !unplaced.is_empty() {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "STL_MESH_WITHOUT_NODE",
            format!(
                "{} mesh(es) are not used by any node; written in their own coordinates",
                unplaced.len()
            ),
        );
    }
    insts.extend(unplaced.into_iter().map(|m| (m, IDENTITY)));
    if insts.len() > 1 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "STL_MESHES_MERGED",
            format!("{} mesh instance(s) merged into one solid; names, node hierarchy and submesh boundaries are lost", insts.len()),
        );
    }
    is.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "STL_AXES_UNCHANGED", "STL has no axis convention; coordinates keep the canonical Y-up space (many slicers expect Z-up)".into());
    is.add_opt(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "STL_UNITS",
        format!(
            "coordinates written in {} (scene metres x {})",
            unit_label(opts.scale),
            opts.scale
        ),
    );

    // Triangles with world transforms and scale applied.
    let (mut tris, mut bad, mut flipped, mut zero, mut applied): (
        Vec<Tri>,
        usize,
        usize,
        usize,
        usize,
    ) = (Vec::new(), 0, 0, 0, 0);
    for (mi, world) in &insts {
        let (Some(m), Some(list)) = (r.mesh(*mi), meshes[*mi].as_ref()) else {
            continue;
        };
        let identity = mat4_max_abs_diff(world, &IDENTITY) == 0.0;
        let flip = det3(world) < 0.0;
        flipped += flip as usize;
        applied += !identity as usize;
        let pts: Vec<[f32; 3]> = m
            .positions
            .iter()
            .map(|q| {
                let w = if identity {
                    q.map(f64::from)
                } else {
                    mat4_transform_point(world, q.map(f64::from))
                };
                w.map(|x| {
                    let v = (x * opts.scale) as f32;
                    if v.is_finite() {
                        v
                    } else {
                        bad += 1;
                        0.0
                    }
                })
            })
            .collect();
        for t in list {
            let mut c = *t;
            if flip {
                c.swap(1, 2);
            }
            let tri: Tri = c.map(|i| pts[i as usize]);
            if facet_normal(&tri).is_none() {
                zero += 1;
            }
            tris.push(tri);
        }
    }
    if applied > 0 {
        is.add_opt(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "STL_WORLD_TRANSFORMS_APPLIED",
            format!("node world transforms applied to {applied} mesh instance(s)"),
        );
    }
    if flipped > 0 {
        is.add_opt(RIG_CAT_CONVERTED, RIG_SEV_LOW, "STL_MIRROR_WINDING_FLIPPED", format!("{flipped} mesh instance(s) have a mirroring transform; triangle winding flipped to keep facets outward"));
    }
    if bad > 0 {
        is.add_opt(RIG_CAT_APPROXIMATED, RIG_SEV_HIGH, "STL_NON_FINITE_VALUES", format!("{bad} non-finite coordinate(s) (NaN, infinity or scale overflow) cannot be written and were replaced by 0"));
    }
    if zero > 0 {
        is.add_opt(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "STL_ZERO_AREA_FACETS",
            format!("{zero} zero-area facet(s) written with a zero normal"),
        );
    }
    if tris.is_empty() {
        is.add(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "STL_NO_GEOMETRY",
            "the scene has no triangles; an STL without facets is not written".into(),
        );
        return (None, is.0);
    }
    let Ok(count) = u32::try_from(tris.len()) else {
        is.add(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "STL_TOO_MANY_FACETS",
            format!(
                "{} facets exceed the binary STL limit of {}",
                tris.len(),
                u32::MAX
            ),
        );
        return (None, is.0);
    };
    let bytes = if opts.ascii {
        ascii(&tris)
    } else {
        binary(&tris, count, opts.scale)
    };
    (Some(bytes), is.0)
}

/// Unit facet normal from the winding (counter-clockwise = outward), `None`
/// for a zero-area facet.
fn facet_normal(t: &Tri) -> Option<[f32; 3]> {
    let [a, b, c] = t.map(|p| p.map(f64::from));
    normalize(cross(sub(b, a), sub(c, a))).map(|n| n.map(|x| x as f32))
}

fn binary(tris: &[Tri], count: u32, scale: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + 50 * tris.len());
    out.extend_from_slice(&header(scale));
    out.extend_from_slice(&count.to_le_bytes());
    for t in tris {
        let n = facet_normal(t).unwrap_or([0.0; 3]);
        for v in n.iter().chain(t.iter().flatten()) {
            out.extend_from_slice(&(v + 0.0).to_le_bytes());
        }
        out.extend_from_slice(&[0, 0]); // attribute byte count
    }
    out
}

fn ascii(tris: &[Tri]) -> Vec<u8> {
    let mut s = String::new();
    let _ = writeln!(s, "solid {SOLID}");
    for t in tris {
        let n = facet_normal(t).unwrap_or([0.0; 3]);
        s.push_str("  facet normal");
        for x in n {
            s.push(' ');
            num(&mut s, x);
        }
        s.push_str("\n    outer loop\n");
        for v in t {
            s.push_str("      vertex");
            for x in v {
                s.push(' ');
                num(&mut s, *x);
            }
            s.push('\n');
        }
        s.push_str("    endloop\n  endfacet\n");
    }
    let _ = writeln!(s, "endsolid {SOLID}");
    s.into_bytes()
}
