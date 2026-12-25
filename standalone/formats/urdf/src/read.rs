//! URDF / SDF file → IR (ADR-0059).
//!
//! One skeleton per robot (SDF: per model), one bone per link in
//! depth-first tree order; a bone's rest local transform is its joint
//! origin, converted from Z-up to Y-up by conjugation with `C`. Joints map
//! to rig constraints (revolute/continuous → hinge, prismatic → slider,
//! fixed → fixed, ball → ball; a `mimic` between principal axes → driver);
//! everything else of a joint stays in the bone extension `urdf:joint`.
//! Each visual becomes one mesh baked to its link's rest pose and bound
//! rigidly to the link's bone (100 % skin weights plus a `rig.rigid`
//! attachment); primitives are tessellated ([`crate::prim`]), mesh files
//! are imported with the built-in STL / OBJ / COLLADA importers through
//! [`crate::capture`]. Collisions and inertials are kept in bone
//! extensions for the exporter.

use crate::capture::{self, Captured};
use crate::model::*;
use crate::prim;
use crate::xml;
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul, mat4_transform_point};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Reporting with per-code counts, flushed once at the end.
#[derive(Default)]
pub(crate) struct Tally {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
}

impl Tally {
    pub fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    pub fn flush(&self, w: &mut SceneWriter) {
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            w.report(*cat, *sev, code, &m);
        }
    }
    #[cfg(test)]
    pub fn codes(&self) -> Vec<&'static str> {
        self.entries.keys().map(|(c, _)| *c).collect()
    }
}

/// Import options (`package_paths`: directories searched for
/// `package://NAME/...` and `model://NAME/...`, relative to the file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Opts {
    pub package_paths: Vec<String>,
}

pub fn parse_opts(json: &str) -> Result<Opts, String> {
    let v: J = serde_json::from_str(json).map_err(|e| format!("options are not JSON: {e}"))?;
    let mut o = Opts::default();
    if let Some(p) = v.get("package_paths") {
        let a = p.as_array().ok_or("package_paths must be an array of strings")?;
        for s in a {
            o.package_paths.push(s.as_str().ok_or("package_paths must be an array of strings")?.to_string());
        }
    }
    Ok(o)
}

// ------------------------------------------------------------------ paths

fn sep_of(base: &str) -> char {
    if base.contains('\\') { '\\' } else { '/' }
}

/// Lexical normalisation: `.` removed, `..` applied, one separator.
pub(crate) fn normalize(p: &str, sep: char) -> String {
    let p = p.replace(['/', '\\'], &sep.to_string());
    let lead = if p.starts_with(sep) { sep.to_string() } else { String::new() };
    let mut parts: Vec<&str> = vec![];
    for s in p.split(sep) {
        match s {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != ".." && !l.ends_with(':')) => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("{lead}{}", parts.join(&sep.to_string()))
}

fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.starts_with('\\') || (p.len() > 2 && p.as_bytes()[1] == b':')
}

pub(crate) fn join(dir: &str, rel: &str) -> String {
    let sep = sep_of(dir);
    if is_absolute(rel) {
        return normalize(rel, sep);
    }
    normalize(&format!("{dir}{sep}{rel}"), sep)
}

fn parent_dir(p: &str) -> Option<&str> {
    let i = p.rfind(['/', '\\'])?;
    Some(&p[..i])
}

fn last_component(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

fn inside(path: &str, dir: &str) -> bool {
    let (p, d) = (path.to_ascii_lowercase(), dir.to_ascii_lowercase());
    p.starts_with(&d) && p[d.len()..].starts_with(['/', '\\'])
}

/// Candidate files for a URDF/SDF resource URI, and whether each lies
/// within `dir` (the folder of the imported file, the only folder the
/// host lets the plugin read).
pub(crate) fn candidates(uri: &str, dir: &str, package_paths: &[String]) -> Result<Vec<String>, String> {
    let mut out = vec![];
    let pkg_rest = uri.strip_prefix("package://").or_else(|| uri.strip_prefix("model://"));
    if let Some(rest) = pkg_rest {
        let (pkg, sub) = rest.split_once('/').unwrap_or((rest, ""));
        if pkg.is_empty() || sub.is_empty() {
            return Err(format!("'{uri}' does not name a package and a file"));
        }
        for p in package_paths {
            let base = join(dir, p);
            out.push(join(&base, &format!("{pkg}/{sub}")));
            if last_component(&base) == pkg {
                out.push(join(&base, sub));
            }
        }
        let mut a = Some(dir.to_string());
        while let Some(at) = a {
            if last_component(&at) == pkg {
                out.push(join(&at, sub));
            }
            out.push(join(&at, &format!("{pkg}/{sub}")));
            a = parent_dir(&at).filter(|p| !p.is_empty() && !p.ends_with(':')).map(str::to_string);
        }
    } else if let Some(p) = uri.strip_prefix("file://") {
        out.push(join(dir, p));
    } else if let Some((scheme, _)) = uri.split_once("://") {
        return Err(format!("the '{scheme}://' scheme is not supported (only package://, model://, file:// and plain paths)"));
    } else {
        out.push(join(dir, uri));
    }
    let mut seen = BTreeSet::new();
    out.retain(|c| seen.insert(c.clone()));
    Ok(out)
}

fn mime_of(name: &str, data: &[u8]) -> String {
    if data.starts_with(b"\x89PNG") {
        return "image/png".into();
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "tga" => "image/x-tga",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        _ => "",
    }
    .into()
}

/// FNV-1a 64 over vertex positions and indices: identifies an imported
/// primitive the exporter may write back as that primitive.
pub(crate) fn geometry_hash(positions: &[[f32; 3]], indices: &[u32]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for x in b {
            h ^= u64::from(*x);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for p in positions {
        for c in p {
            eat(&c.to_bits().to_le_bytes());
        }
    }
    eat(b"|");
    for i in indices {
        eat(&i.to_le_bytes());
    }
    format!("{h:016x}")
}

fn rig_trs(m: &Mat4) -> RigTrs {
    let (t, _) = Trs::from_mat4(m);
    RigTrs { t: t.t, r: t.r, s: [1.0; 3] }
}

/// Principal canonical axis of a unit vector: (index, sign).
pub(crate) fn principal(a: [f64; 3]) -> Option<(usize, f64)> {
    let i = (0..3).find(|&i| (a[i].abs() - 1.0).abs() < 1e-9)?;
    (0..3).filter(|&k| k != i).all(|k| a[k].abs() < 1e-9).then(|| (i, a[i].signum()))
}

pub(crate) const ROT: [&str; 3] = ["rotate_x", "rotate_y", "rotate_z"];
pub(crate) const MOVE: [&str; 3] = ["translate_x", "translate_y", "translate_z"];

const ROLE_ROOT: u32 = 1;
const ROLE_PISTON: u32 = 10;
const ROLE_HINGE: u32 = 11;

// ------------------------------------------------------------------ builder

/// One placed visual, ready for the scene.
#[derive(Default)]
struct Placed {
    positions: Vec<[f32; 3]>,
    normals: Option<Vec<[f32; 3]>>,
    uvs: Option<Vec<[f32; 2]>>,
    indices: Vec<u32>,
    /// (start, count, captured material index or -1)
    submeshes: Vec<(u32, u32, i32)>,
}

fn normal_matrix(m: &Mat4) -> Mat4 {
    let inv = mat4_inverse(m).unwrap_or(IDENTITY);
    let mut n = IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            n[c * 4 + r] = inv[r * 4 + c];
        }
    }
    n
}

fn det3(m: &Mat4) -> f64 {
    m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2]) + m[8] * (m[1] * m[6] - m[5] * m[2])
}

/// Append geometry transformed by `f` (normals by its inverse transpose).
fn place(out: &mut Placed, f: &Mat4, pos: &[[f64; 3]], nrm: Option<&[[f64; 3]]>, uv: Option<&[[f64; 2]]>, idx: &[u32], subs: &[(u32, u32, i32)]) {
    let base = out.positions.len() as u32;
    let nm = normal_matrix(f);
    let flip = det3(f) < 0.0;
    out.positions.extend(pos.iter().map(|p| mat4_transform_point(f, *p).map(|x| x as f32)));
    match (out.normals.as_mut(), nrm) {
        (Some(n), Some(src)) => n.extend(src.iter().map(|v| norm(rot_vec(&nm, *v)).unwrap_or(*v).map(|x| x as f32))),
        _ => out.normals = None,
    }
    match (out.uvs.as_mut(), uv) {
        (Some(u), Some(src)) => u.extend(src.iter().map(|v| [v[0] as f32, v[1] as f32])),
        _ => out.uvs = None,
    }
    let start = out.indices.len() as u32;
    for t in idx.chunks(3) {
        if flip {
            out.indices.extend([base + t[0], base + t[2], base + t[1]]);
        } else {
            out.indices.extend([base + t[0], base + t[1], base + t[2]]);
        }
    }
    if subs.is_empty() {
        out.submeshes.push((start, idx.len() as u32, -1));
    } else {
        out.submeshes.extend(subs.iter().map(|(s, c, m)| (start + s, *c, *m)));
    }
}

struct MeshFile {
    cap: Captured,
    dae: bool,
}

struct Builder<'a> {
    host: Host<'a>,
    w: SceneWriter<'a>,
    t: Tally,
    dir: String,
    opts: Opts,
    /// URDF material name → handle.
    materials: HashMap<String, i32>,
    /// Anonymous (SDF) materials by content.
    anon: Vec<(MaterialRef, i32)>,
    /// Resolved image path → handle.
    images: HashMap<String, i32>,
    /// Resolved mesh path → captured import (None when it failed).
    meshes: HashMap<String, Option<MeshFile>>,
    /// (mesh path, captured material) → handle.
    cap_materials: HashMap<(String, usize), i32>,
    mesh_names: BTreeSet<String>,
    mesh_count: i32,
    bones_json: Vec<J>,
    constraints: Vec<J>,
    rigid: Vec<J>,
    extra_xml: Vec<J>,
}

impl<'a> Builder<'a> {
    /// First readable candidate for `uri`, or a reason it is unresolved.
    fn locate(&mut self, uri: &str) -> Result<(String, Vec<u8>), String> {
        let all = candidates(uri, &self.dir, &self.opts.package_paths)?;
        let mut outside = vec![];
        for c in &all {
            if !inside(c, &self.dir) {
                outside.push(c.clone());
                continue;
            }
            if let Ok(b) = self.host.read_file(c) {
                return Ok((c.clone(), b));
            }
        }
        let mut why = "no such file below the folder of the imported file".to_string();
        if !outside.is_empty() {
            why.push_str(&format!(
                "; {} candidate(s) outside that folder were not tried, because the host only grants reads below it (e.g. {}); put the package below that folder and list it in the 'package_paths' import option",
                outside.len(),
                outside[0]
            ));
        }
        Err(why)
    }

    fn image(&mut self, uri: &str) -> Option<i32> {
        let (path, bytes) = match self.locate(uri) {
            Ok(x) => x,
            Err(why) => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_TEXTURE_UNRESOLVED", format!("texture '{uri}': {why}"));
                return None;
            }
        };
        if let Some(h) = self.images.get(&path) {
            return Some(*h);
        }
        let name = last_component(&path).to_string();
        let info = ImageInfo { mime_type: mime_of(&name, &bytes), name, data: &bytes, uri: Some(uri.to_string()) };
        let h = self.w.add_image(&info).ok()?;
        self.images.insert(path, h);
        Some(h)
    }

    fn add_material(&mut self, name: &str, color: [f64; 4], texture: Option<&str>) -> Option<i32> {
        let h = self.w.add_material(name, color.map(|c| c as f32), 0.0, 1.0).ok()?;
        if let Some(uri) = texture
            && let Some(img) = self.image(uri)
        {
            let _ = self.w.set_material_texture(h, RIG_TEX_BASE_COLOR, &RigTextureDesc::new(img));
        }
        Some(h)
    }

    /// Handle of a visual's material (URDF: by name, defined inline or at
    /// robot level; SDF: anonymous, shared by identical content).
    fn material(&mut self, robot: &Robot, m: &MaterialRef, fallback: &str) -> Option<i32> {
        match &m.name {
            Some(n) => {
                if let Some(h) = self.materials.get(n) {
                    if m.color.is_some() || m.texture.is_some() {
                        let global = robot.materials.iter().find(|(g, _)| g == n).map(|(_, g)| g);
                        if global.is_none_or(|g| g.color != m.color || g.texture != m.texture) {
                            self.t.add(
                                RIG_CAT_WARNING,
                                RIG_SEV_LOW,
                                "URDF_MATERIAL_REDEFINED",
                                format!("material '{n}' is defined more than once; the first definition is used"),
                            );
                        }
                    }
                    return Some(*h);
                }
                if m.color.is_none() && m.texture.is_none() {
                    self.t.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "URDF_MATERIAL_UNKNOWN", format!("material '{n}' is used but never defined; read as white"));
                }
                let h = self.add_material(n, m.color.unwrap_or([1.0; 4]), m.texture.as_deref())?;
                self.materials.insert(n.clone(), h);
                Some(h)
            }
            None => {
                if let Some((_, h)) = self.anon.iter().find(|(a, _)| a == m) {
                    return Some(*h);
                }
                let h = self.add_material(fallback, m.color.unwrap_or([1.0; 4]), m.texture.as_deref())?;
                self.anon.push((m.clone(), h));
                Some(h)
            }
        }
    }

    /// Import a mesh file once; reports are added the first time.
    fn mesh_file(&mut self, uri: &str) -> Option<String> {
        let (path, _) = match self.locate(uri) {
            Ok(x) => x,
            Err(why) => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, "URDF_MESH_UNRESOLVED", format!("mesh '{uri}': {why}; the visual is not imported"));
                return None;
            }
        };
        if self.meshes.contains_key(&path) {
            return self.meshes[&path].is_some().then_some(path);
        }
        let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let entry = match ext.as_str() {
            "stl" => fmt_stl::ENTRY,
            "obj" => fmt_obj::ENTRY,
            "dae" => fmt_dae::ENTRY,
            _ => {
                self.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "URDF_MESH_FORMAT_UNSUPPORTED",
                    format!("mesh '{uri}': .{ext} files are not read (STL, OBJ and COLLADA are); the visual is not imported"),
                );
                self.meshes.insert(path, None);
                return None;
            }
        };
        let file = last_component(&path).to_string();
        let result = capture::run(&entry, self.host.raw(), &path);
        let (cap, ok) = match result {
            Ok(c) => (c, true),
            Err(e) => {
                let (code, c) = *e;
                if code == RIG_ERR_CANCELLED {
                    self.meshes.insert(path, None);
                    return None;
                }
                self.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "URDF_MESH_UNREADABLE",
                    format!("mesh '{uri}' could not be imported (error {code}; the entries prefixed '{file}:' say why); the visual is not imported"),
                );
                (c, false)
            }
        };
        for (cat, sev, code, msg) in &cap.reports {
            if ["STL_UNITS_ASSUMED", "STL_AXES_ASSUMED", "OBJ_UNITS_ASSUMED"].contains(&code.as_str()) {
                continue;
            }
            let m = format!("{file}: {msg}");
            // Codes come from the built-in importers; keep them verbatim.
            self.w.report(*cat, *sev, code, &m);
        }
        let morphs: usize = cap.meshes.iter().map(|m| m.morphs).sum();
        if cap.skeletons + cap.skins + morphs + cap.animations > 0 {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "URDF_MESH_RIG_DROPPED",
                format!(
                    "{file}: {} skeleton(s), {} skin(s), {morphs} morph target(s) and {} animation(s) in a mesh file are not used (a link is rigid)",
                    cap.skeletons, cap.skins, cap.animations
                ),
            );
        }
        let extra: usize = cap.meshes.iter().map(|m| m.extra_uv_sets + m.color_sets + usize::from(m.tangents)).sum();
        if extra > 0 || cap.extensions + cap.rig_json > 0 {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "URDF_MESH_ATTRIBUTES_DROPPED",
                format!("{file}: UV sets after the first, vertex colours, tangents and extension data of a mesh file are not kept"),
            );
        }
        let dae = ext == "dae";
        self.meshes.insert(path.clone(), ok.then_some(MeshFile { cap, dae }));
        ok.then_some(path)
    }

    fn cap_material(&mut self, path: &str, i: usize) -> i32 {
        if let Some(h) = self.cap_materials.get(&(path.to_string(), i)) {
            return *h;
        }
        let Some(mf) = self.meshes.get(path).and_then(Option::as_ref) else { return -1 };
        let Some(m) = mf.cap.materials.get(i).cloned() else { return -1 };
        let images = mf.cap.images.clone();
        let Ok(h) = self.w.add_material(&m.name, m.base_color, m.metallic, m.roughness) else { return -1 };
        if let Some(e) = &m.ext {
            let _ = self.w.set_material_ext(h, e);
        }
        for (slot, tex) in &m.textures {
            let Some(img) = images.get(tex.image as usize) else { continue };
            let key = format!("{path}#{}", tex.image);
            let ih = match self.images.get(&key) {
                Some(h) => *h,
                None => {
                    let info = ImageInfo { name: img.name.clone(), mime_type: img.mime.clone(), data: &img.data, uri: img.uri.clone() };
                    let Ok(h) = self.w.add_image(&info) else { continue };
                    self.images.insert(key, h);
                    h
                }
            };
            let _ = self.w.set_material_texture(h, *slot, &RigTextureDesc { image: ih, ..*tex });
        }
        self.cap_materials.insert((path.to_string(), i), h);
        h
    }

    fn unique_mesh_name(&mut self, want: &str) -> String {
        let mut n = want.to_string();
        let mut k = 2;
        while self.mesh_names.contains(&n) {
            n = format!("{want}_{k}");
            k += 1;
        }
        if n != want {
            self.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "URDF_NAME_UNIQUIFIED", "visual names repeated across links made unique for the mesh names");
        }
        self.mesh_names.insert(n.clone());
        n
    }

    fn robot(&mut self, r: &Robot) -> Result<(), i32> {
        let skel = self.w.add_skeleton(&r.name)?;
        let sk = J::from(skel);
        // Validate joints against links.
        let link_idx: HashMap<&str, usize> = r.links.iter().enumerate().map(|(i, l)| (l.name.as_str(), i)).collect();
        let mut child_of: HashMap<&str, usize> = HashMap::new();
        let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut joint_by_name: HashMap<&str, usize> = HashMap::new();
        for (ji, j) in r.joints.iter().enumerate() {
            let parent_ok = j.parent.as_deref().is_none_or(|p| link_idx.contains_key(p));
            if !parent_ok || !link_idx.contains_key(j.child.as_str()) {
                self.t.add(
                    RIG_CAT_ERROR,
                    RIG_SEV_HIGH,
                    "URDF_JOINT_INVALID",
                    format!("joint '{}' names a link that does not exist ('{}' → '{}'); skipped", j.name, j.parent.as_deref().unwrap_or("world"), j.child),
                );
                continue;
            }
            if child_of.contains_key(j.child.as_str()) {
                self.t.add(
                    RIG_CAT_ERROR,
                    RIG_SEV_HIGH,
                    "URDF_LINK_MULTIPLE_PARENTS",
                    format!("link '{}' is the child of more than one joint; joint '{}' skipped", j.child, j.name),
                );
                continue;
            }
            child_of.insert(&j.child, ji);
            joint_by_name.insert(&j.name, ji);
            if let Some(p) = &j.parent {
                children.entry(p.as_str()).or_default().push(ji);
            }
        }
        let is_root = |l: &Link| child_of.get(l.name.as_str()).is_none_or(|&ji| r.joints[ji].parent.is_none());
        let roots: Vec<usize> = r.links.iter().enumerate().filter(|(_, l)| is_root(l)).map(|(i, _)| i).collect();
        if roots.len() > 1 {
            self.t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "URDF_MULTIPLE_ROOTS",
                format!("robot '{}' has {} root links; all are root bones of one skeleton", r.name, roots.len()),
            );
        }
        // Depth-first bone order.
        let mut order: Vec<(usize, i32)> = vec![];
        let mut visited = vec![false; r.links.len()];
        let mut extra_roots = vec![];
        let walk = |start: usize, order: &mut Vec<(usize, i32)>, visited: &mut Vec<bool>| {
            let mut stack = vec![(start, -1i32)];
            while let Some((li, parent)) = stack.pop() {
                if visited[li] {
                    continue;
                }
                visited[li] = true;
                let me = order.len() as i32;
                order.push((li, parent));
                if let Some(js) = children.get(r.links[li].name.as_str()) {
                    for &ji in js.iter().rev() {
                        stack.push((link_idx[r.joints[ji].child.as_str()], me));
                    }
                }
            }
        };
        for &ro in &roots {
            walk(ro, &mut order, &mut visited);
        }
        for li in 0..r.links.len() {
            if !visited[li] {
                extra_roots.push(r.links[li].name.clone());
                walk(li, &mut order, &mut visited);
            }
        }
        if !extra_roots.is_empty() {
            self.t.add(
                RIG_CAT_WARNING,
                RIG_SEV_HIGH,
                "URDF_KINEMATIC_LOOP",
                format!("links in a kinematic loop ({}) are read as extra root bones; the closing joints become rest offsets only", extra_roots.join(", ")),
            );
        }
        let bone_of: HashMap<&str, usize> = order.iter().enumerate().map(|(b, (li, _))| (r.links[*li].name.as_str(), b)).collect();
        // Rest transforms (Z-up) and world matrices.
        let mut local_z = vec![IDENTITY; order.len()];
        let mut world_z = vec![IDENTITY; order.len()];
        for (b, (li, parent)) in order.iter().enumerate() {
            let link = &r.links[*li];
            local_z[b] = match (child_of.get(link.name.as_str()), *parent) {
                (Some(&ji), p) if p >= 0 || r.joints[ji].parent.is_none() => r.joints[ji].origin,
                _ => link.root_origin,
            };
            world_z[b] = if *parent >= 0 { mat4_mul(&world_z[*parent as usize], &local_z[b]) } else { local_z[b] };
        }
        let ibms: Vec<[f64; 16]> = world_z.iter().map(|w| mat4_inverse(&to_canon(w)).unwrap_or(IDENTITY)).collect();
        for (b, (li, parent)) in order.iter().enumerate() {
            let link = &r.links[*li];
            let first_child = order.iter().position(|(_, p)| *p == b as i32);
            let length = first_child.map_or(0.05, |c| (local_z[c][12].powi(2) + local_z[c][13].powi(2) + local_z[c][14].powi(2)).sqrt().max(1e-3));
            let kind = child_of.get(link.name.as_str()).map(|&ji| r.joints[ji].kind.as_str());
            let role = match (*parent, kind) {
                (-1, _) => ROLE_ROOT,
                (_, Some("revolute" | "continuous")) => ROLE_HINGE,
                (_, Some("prismatic")) => ROLE_PISTON,
                _ => 0,
            };
            let rest = rig_trs(&to_canon(&local_z[b]));
            self.w.add_bone(
                skel,
                &BoneArgs { id: b as u32, parent_index: *parent, name: &link.name, rest_local: rest, bind_local: rest, length, roll: 0.0, deform: true, role },
            )?;
        }
        let node = self.w.add_node(&r.name, -1, RigTrs::IDENTITY, -1, skel)?;

        // Joints → constraints / extensions.
        let mut ext: Vec<Map<String, J>> = vec![Map::new(); order.len()];
        let mut mapped: HashMap<usize, (&'static str, [f64; 3])> = HashMap::new();
        for (b, (li, _)) in order.iter().enumerate() {
            let link = &r.links[*li];
            let Some(&ji) = child_of.get(link.name.as_str()) else { continue };
            let j = &r.joints[ji];
            let owner = json!({ "skeleton": sk, "bone": b });
            let lim = j.limit.filter(|l| l.lower.is_finite() && l.upper.is_finite());
            if let Some(l) = lim.filter(|l| l.lower > l.upper) {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "URDF_LIMIT_INVALID",
                    format!("joint '{}' has lower {} > upper {}; read without limits", j.name, l.lower, l.upper),
                );
            }
            let range = lim.filter(|l| l.lower <= l.upper).map(|l| json!({ "min": l.lower, "max": l.upper }));
            let kind = match j.kind.as_str() {
                "revolute" => {
                    let a = canon_vec(j.axis);
                    mapped.insert(b, ("hinge", a));
                    Some(json!({ "type": "hinge", "axis": a, "limits": range, "spring": null, "damping": null }))
                }
                "continuous" => {
                    let a = canon_vec(j.axis);
                    mapped.insert(b, ("hinge", a));
                    Some(json!({ "type": "hinge", "axis": a, "limits": null, "spring": null, "damping": null }))
                }
                "prismatic" => {
                    let a = norm(canon_vec(rot_vec(&j.origin, j.axis))).unwrap_or([1.0, 0.0, 0.0]);
                    mapped.insert(b, ("slider", a));
                    Some(json!({ "type": "slider", "axis": a, "limits": range, "spring": null, "damping": null }))
                }
                "fixed" => Some(json!({ "type": "fixed" })),
                "ball" => Some(json!({ "type": "ball", "swing_limit": null, "twist": null, "spring": null, "damping": null })),
                _ => None,
            };
            let mut rec = Map::new();
            rec.insert("name".into(), J::from(j.name.clone()));
            rec.insert("type".into(), J::from(j.kind.clone()));
            if j.parent.is_none() {
                rec.insert("parent_world".into(), J::Bool(true));
            }
            let fin = |v: f64| if v.is_finite() { J::from(v) } else { J::Null };
            match kind {
                Some(k) => {
                    let mut props = Map::new();
                    if let Some(l) = j.limit.filter(|_| mapped.contains_key(&b)) {
                        props.insert("urdf:effort".into(), J::from(l.effort));
                        props.insert("urdf:velocity".into(), J::from(l.velocity));
                    }
                    if let Some((d, f)) = j.dynamics {
                        props.insert("urdf:damping".into(), J::from(d));
                        props.insert("urdf:friction".into(), J::from(f));
                    }
                    let mut c = json!({ "id": self.constraints.len(), "name": j.name, "owner": owner, "enabled": true, "influence": 1.0, "kind": k });
                    if !props.is_empty() {
                        c["properties"] = J::Object(props);
                    }
                    self.constraints.push(c);
                }
                None => {
                    if !JOINTS_SILENT.contains(&j.kind.as_str()) {
                        self.t.add(
                            RIG_CAT_CONVERTED,
                            RIG_SEV_MEDIUM,
                            "URDF_JOINT_UNMAPPED",
                            format!("'{}' joints have no Bonewrite constraint; kept in the bone extension urdf:joint and written back on export", j.kind),
                        );
                    }
                    rec.insert("axis".into(), json!(j.axis));
                    if let Some(l) = j.limit {
                        rec.insert("limit".into(), json!({ "lower": fin(l.lower), "upper": fin(l.upper), "effort": l.effort, "velocity": l.velocity }));
                    }
                    if let Some((d, f)) = j.dynamics {
                        rec.insert("dynamics".into(), json!({ "damping": d, "friction": f }));
                    }
                }
            }
            if let Some(c) = &j.calibration {
                rec.insert("calibration".into(), J::Object(c.clone()));
            }
            if let Some(s) = &j.safety {
                rec.insert("safety_controller".into(), J::Object(s.clone()));
            }
            if !j.extra.is_empty() {
                rec.insert("sdf".into(), J::Object(j.extra.clone()));
            }
            ext[b].insert("urdf:joint".into(), J::Object(rec));
        }
        // Mimic → driver between principal axes; otherwise kept.
        for (b, (li, _)) in order.iter().enumerate() {
            let Some(&ji) = child_of.get(r.links[*li].name.as_str()) else { continue };
            let Some(m) = &r.joints[ji].mimic else { continue };
            let src = joint_by_name.get(m.joint.as_str()).map(|&k| bone_of[r.joints[k].child.as_str()]);
            let pair = src.and_then(|s| Some((s, mapped.get(&b)?, mapped.get(&s)?)));
            let chan = pair.and_then(|(s, (ko, ao), (ks, as_))| {
                let (io, so) = principal(*ao)?;
                let (is, ss) = principal(*as_)?;
                let name = |k: &str, i: usize| if k == "hinge" { ROT[i] } else { MOVE[i] };
                Some((s, name(ko, io), so, name(ks, is), ss))
            });
            match chan {
                Some((s, co, so, cs, ss)) => {
                    self.constraints.push(json!({
                        "id": self.constraints.len(), "name": format!("{}_mimic", r.joints[ji].name),
                        "owner": { "skeleton": sk, "bone": b }, "enabled": true, "influence": 1.0,
                        "kind": { "type": "driver", "source": { "kind": "bone", "skeleton": sk, "bone": s, "channel": cs },
                                  "channel": co, "ratio": so * ss * m.multiplier, "offset": so * m.offset, "clamp": null }
                    }));
                }
                None => {
                    self.t.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_LOW,
                        "URDF_MIMIC_KEPT",
                        "mimic joints whose axes are not both principal axes (or that name an unknown or unmapped joint) are kept in urdf:joint, not evaluated",
                    );
                    if let Some(J::Object(rec)) = ext[b].get_mut("urdf:joint") {
                        rec.insert("mimic".into(), json!({ "joint": m.joint, "multiplier": m.multiplier, "offset": m.offset }));
                    }
                }
            }
        }

        // Visuals, collisions, inertials.
        for (b, (li, _)) in order.iter().enumerate() {
            self.host.checkpoint(0.2 + 0.7 * (b as f32 / order.len().max(1) as f32), "placing visuals")?;
            let link = &r.links[*li];
            let mut records = vec![];
            for (vi, v) in link.visuals.iter().enumerate() {
                let base = mat4_mul(&world_z[b], &v.origin);
                let mut placed = Placed { normals: Some(vec![]), uvs: Some(vec![]), ..Placed::default() };
                let mut mesh_path = None;
                match prim::tessellate(&v.geometry) {
                    Some(t) => place(&mut placed, &mat4_mul(&C, &base), &t.positions, Some(&t.normals), Some(&t.uvs), &t.indices, &[]),
                    None => {
                        let Geometry::Mesh { filename, scale } = &v.geometry else { continue };
                        let Some(path) = self.mesh_file(filename) else { continue };
                        let mf = self.meshes[&path].as_ref().expect("loaded");
                        let s = Trs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: *scale }.to_mat4();
                        let to_link = mat4_mul(&C, &mat4_mul(&base, &s));
                        let worlds = node_worlds(&mf.cap);
                        let mut instances: Vec<(usize, Mat4)> =
                            mf.cap.nodes.iter().enumerate().filter(|(_, n)| n.mesh >= 0).map(|(i, n)| (n.mesh as usize, worlds[i])).collect();
                        for (mi, _) in mf.cap.meshes.iter().enumerate() {
                            if !mf.cap.nodes.iter().any(|n| n.mesh == mi as i32) {
                                instances.push((mi, IDENTITY));
                            }
                        }
                        for (mi, nw) in instances {
                            let Some(cm) = mf.cap.meshes.get(mi) else { continue };
                            let pre = if mf.dae { mat4_mul(&C_INV, &nw) } else { nw };
                            let f = mat4_mul(&to_link, &pre);
                            let pos: Vec<[f64; 3]> = cm.positions.iter().map(|p| p.map(f64::from)).collect();
                            let nrm: Option<Vec<[f64; 3]>> = cm.normals.as_ref().map(|n| n.iter().map(|p| p.map(f64::from)).collect());
                            let uv: Option<Vec<[f64; 2]>> = cm.uvs.as_ref().map(|n| n.iter().map(|p| p.map(f64::from)).collect());
                            place(&mut placed, &f, &pos, nrm.as_deref(), uv.as_deref(), &cm.indices, &cm.submeshes);
                        }
                        mesh_path = Some(path);
                    }
                }
                if placed.positions.is_empty() || placed.indices.is_empty() {
                    self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_VISUAL_EMPTY", format!("a visual of link '{}' has no triangles; skipped", link.name));
                    continue;
                }
                let want = v.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{}_visual{vi}", link.name));
                let name = self.unique_mesh_name(&want);
                let mat = v.material.as_ref().and_then(|m| self.material(r, m, &format!("{name}_material")));
                let h = self.w.add_mesh(&name, &placed.positions, &placed.indices)?;
                self.mesh_count += 1;
                if let Some(n) = &placed.normals {
                    self.w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, &n.concat())?;
                }
                if let Some(u) = &placed.uvs {
                    self.w.set_vertex_attr(h, RIG_ATTR_UV, 0, &u.concat())?;
                }
                let had_own = placed.submeshes.iter().any(|s| s.2 >= 0);
                if mat.is_some() && had_own {
                    self.t.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_LOW,
                        "URDF_MESH_MATERIALS_OVERRIDDEN",
                        "a visual's <material> replaces the materials of its mesh file (they are not imported)",
                    );
                }
                for (s, c, m) in placed.submeshes.clone() {
                    let handle = match (mat, &mesh_path) {
                        (Some(h), _) => h,
                        (None, Some(p)) if m >= 0 => self.cap_material(p, m as usize),
                        _ => -1,
                    };
                    self.w.add_submesh(h, s, c, handle)?;
                }
                self.w.add_node(&name, node, RigTrs::IDENTITY, h, -1)?;
                let n = placed.positions.len();
                self.w.set_skin(h, skel, &vec![1; n], &vec![b as u32; n], &vec![1.0; n], &ibms)?;
                self.rigid.push(json!({ "mesh": h, "island": null, "skeleton": sk, "bone": b }));
                let mut rec = json!({ "mesh": name, "name": v.name, "origin": origin_json(&v.origin), "geometry": v.geometry.to_json() });
                if v.geometry.is_primitive() {
                    rec["hash"] = J::from(geometry_hash(&placed.positions, &placed.indices));
                }
                records.push(rec);
            }
            if !records.is_empty() {
                ext[b].insert("urdf:visuals".into(), J::Array(records));
            }
            if !link.collisions.is_empty() {
                let c: Vec<J> =
                    link.collisions.iter().map(|c| json!({ "name": c.name, "origin": origin_json(&c.origin), "geometry": c.geometry.to_json() })).collect();
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "URDF_COLLISIONS_KEPT",
                    "collision geometry kept in the bone extension urdf:collisions (not shown or simulated; written back on export)",
                );
                ext[b].insert("urdf:collisions".into(), J::Array(c));
            }
            if let Some(i) = &link.inertial {
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "URDF_INERTIALS_KEPT",
                    "mass and inertia kept in the bone extension urdf:inertial (not simulated; written back on export)",
                );
                ext[b].insert("urdf:inertial".into(), json!({ "origin": origin_json(&i.origin), "mass": i.mass, "inertia": i.inertia }));
            }
        }
        for (b, e) in ext.into_iter().enumerate() {
            if !e.is_empty() {
                self.bones_json.push(json!({ "skeleton": sk, "bone": b, "extensions": e }));
            }
        }
        for x in &r.extra_xml {
            self.extra_xml.push(json!({ "robot": r.name, "xml": x }));
        }
        self.t.add(
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "URDF_READ",
            format!(
                "robot '{}': {} link(s), {} joint(s), {} visual(s)",
                r.name,
                r.links.len(),
                r.joints.len(),
                r.links.iter().map(|l| l.visuals.len()).sum::<usize>()
            ),
        );
        Ok(())
    }
}

/// Joint types whose lack of a constraint is expected (reported once per
/// type through `URDF_JOINT_UNMAPPED` otherwise).
const JOINTS_SILENT: [&str; 0] = [];

fn node_worlds(cap: &Captured) -> Vec<Mat4> {
    let mut out: Vec<Option<Mat4>> = vec![None; cap.nodes.len()];
    fn get(cap: &Captured, i: usize, out: &mut Vec<Option<Mat4>>, depth: usize) -> Mat4 {
        if let Some(m) = out[i] {
            return m;
        }
        let n = &cap.nodes[i];
        let local = Trs { t: n.local.t, r: n.local.r, s: n.local.s }.to_mat4();
        let m = match usize::try_from(n.parent).ok().filter(|&p| p < cap.nodes.len() && p != i && depth < 256) {
            Some(p) => mat4_mul(&get(cap, p, out, depth + 1), &local),
            None => local,
        };
        out[i] = Some(m);
        m
    }
    (0..cap.nodes.len()).map(|i| get(cap, i, &mut out, 0)).collect()
}

/// Read the robot description at `path` into `scene`.
pub fn import(host: Host<'_>, path: &str, options: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    host.checkpoint(0.0, "reading robot description")?;
    let opts = match parse_opts(options) {
        Ok(o) => o,
        Err(e) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_OPTIONS_INVALID", &e);
            return Err(RIG_ERR_INVALID);
        }
    };
    let bytes = host.read_file(path)?;
    let text = match std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)) {
        Ok(t) => t,
        Err(_) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_NOT_UTF8", "the file is not UTF-8 text");
            return Err(RIG_ERR_FORMAT);
        }
    };
    let dom = match xml::parse(text, &xml::LIMITS) {
        Ok(d) => d,
        Err(e) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_XML_INVALID", &e);
            return Err(RIG_ERR_FORMAT);
        }
    };
    let mut t = Tally::default();
    let is_sdf = dom.name(xml::ROOT) == "sdf";
    let parsed = if is_sdf { crate::sdf::read(&dom, &mut t) } else { crate::urdf::read(&dom, &mut t).map(|r| vec![r]) };
    let robots = match parsed {
        Ok(r) => r,
        Err((code, msg)) => {
            t.flush(&mut w);
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &msg);
            return Err(if code == "URDF_XACRO_UNSUPPORTED" { RIG_ERR_UNSUPPORTED } else { RIG_ERR_FORMAT });
        }
    };
    host.checkpoint(0.1, "building skeleton")?;
    w.set_metadata("format", if is_sdf { "\"sdf\"" } else { "\"urdf\"" })?;
    w.set_metadata("source_up_axis", "\"z\"")?;
    w.set_metadata("source_unit_scale_meters", "1.0")?;
    w.set_metadata("source_right_handed", "true")?;
    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "URDF_AXES_CONVERTED", "Z-up robot frames converted to Y-up: (x, y, z) → (x, z, -y)");
    let dir = parent_dir(path).unwrap_or(".").to_string();
    let mut b = Builder {
        host,
        w,
        t,
        dir,
        opts,
        materials: HashMap::new(),
        anon: vec![],
        images: HashMap::new(),
        meshes: HashMap::new(),
        cap_materials: HashMap::new(),
        mesh_names: BTreeSet::new(),
        mesh_count: 0,
        bones_json: vec![],
        constraints: vec![],
        rigid: vec![],
        extra_xml: vec![],
    };
    for r in &robots {
        for (n, m) in &r.materials {
            if !b.materials.contains_key(n)
                && let Some(h) = b.add_material(n, m.color.unwrap_or([1.0; 4]), m.texture.as_deref())
            {
                b.materials.insert(n.clone(), h);
            }
        }
    }
    let result = robots.iter().try_for_each(|r| b.robot(r));
    if let Err(e) = result {
        b.t.flush(&mut b.w);
        return Err(e);
    }
    if b.meshes.values().any(Option::is_some) {
        b.t.add(
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "URDF_MESH_FRAME",
            "mesh files read as link-frame coordinates in metres (ROS convention); COLLADA files keep their <unit> and <up_axis>",
        );
    }
    if b.mesh_count > 0 {
        b.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "URDF_VISUALS_RIGID",
            "each visual is a mesh at its link's rest pose, bound rigidly to the link's bone (100 % skin weights and a rig.rigid attachment)",
        );
    }
    if !b.extra_xml.is_empty() {
        b.w.set_extension("urdf:extra_xml", &J::Array(b.extra_xml.clone()).to_string())?;
    }
    let rig = json!({ "schema": RIG_DATA_SCHEMA, "bones": b.bones_json, "rig": { "constraints": b.constraints, "rigid": b.rigid } });
    match b.w.set_rig_json(&rig.to_string()) {
        Ok(()) | Err(RIG_ERR_INVALID) => {}
        Err(e) => {
            b.t.flush(&mut b.w);
            return Err(e);
        }
    }
    b.t.flush(&mut b.w);
    host.progress(1.0, "robot read");
    Ok(())
}
