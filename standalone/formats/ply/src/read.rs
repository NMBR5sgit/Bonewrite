//! Parsed PLY -> IR mesh through the host scene API, with the fidelity
//! report.

use crate::header::{self, PlyError, clip};
use crate::parse::{self, Parsed};
use crate::tex;
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::path::Path;

type R<T> = Result<T, i32>;

/// Entries listed individually; the rest are summarised in one entry.
const MAX_LISTED: usize = 64;
/// Comment / obj_info lines quoted in the report.
const MAX_QUOTED: usize = 16;

fn fail(w: &mut SceneWriter<'_>, e: &PlyError) -> i32 {
    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
    RIG_ERR_FORMAT
}

fn quote(w: &mut SceneWriter<'_>, code: &str, what: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let shown: Vec<String> = lines.iter().take(MAX_QUOTED).map(|l| format!("\"{}\"", clip(l, 240))).collect();
    let more = if lines.len() > MAX_QUOTED { format!("; {} more not listed", lines.len() - MAX_QUOTED) } else { String::new() };
    w.report(RIG_CAT_READ, RIG_SEV_INFO, code, &format!("{} {what} line(s) (source metadata, not stored in the scene): {}{more}", lines.len(), shown.join(" | ")));
}

/// The `comment TextureFile <name>` convention: the image next to the PLY
/// becomes a base-colour texture on UV set 0 of a new material. Returns the
/// material handle (-1 when the file names no usable texture). The path is
/// untrusted: absolute paths, URLs, drive paths and `..` are never read. An
/// unreadable file keeps a pixel-less image so the reference survives.
fn texture_material(host: Host<'_>, w: &mut SceneWriter<'_>, path: &str, comments: &[String], has_uvs: bool) -> R<i32> {
    let files: Vec<&str> = comments
        .iter()
        .filter_map(|c| {
            let (k, rest) = c.split_once(char::is_whitespace)?;
            k.eq_ignore_ascii_case("TextureFile").then_some(rest.trim()).filter(|r| !r.is_empty())
        })
        .collect();
    let Some(&file) = files.first() else { return Ok(-1) };
    if files.len() > 1 {
        w.report(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "PLY_TEXTUREFILE_EXTRA",
            &format!("{} further TextureFile comment(s) ignored: one base-colour texture per mesh ({})", files.len() - 1, files[1..].iter().take(MAX_QUOTED).map(|f| format!("\"{}\"", clip(f, 120))).collect::<Vec<_>>().join(" | ")),
        );
    }
    let rel = match tex::safe_rel(file) {
        Ok(r) => r,
        Err(why) => {
            w.report(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PLY_IMAGE_PATH_REJECTED",
                &format!("TextureFile \"{}\" not read ({why}): texture paths are resolved relative to the PLY file only; the texture is dropped", clip(file, 120)),
            );
            return Ok(-1);
        }
    };
    let dir = Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default();
    let full = dir.join(&rel).to_string_lossy().into_owned();
    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
    let image = match host.read_file(&full) {
        Ok(bytes) => {
            let mime = tex::mime_for(&name, &bytes).to_string();
            let h = w.add_image(&ImageInfo { name, mime_type: mime, data: &bytes, uri: Some(rel.clone()) })?;
            w.report(RIG_CAT_READ, RIG_SEV_INFO, "PLY_IMAGE_READ", &format!("texture image \"{rel}\" read ({} bytes, kept encoded, never decoded)", bytes.len()));
            h
        }
        Err(_) => {
            w.report(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PLY_IMAGE_MISSING",
                &format!("texture image \"{rel}\" could not be read; the image is kept without pixels"),
            );
            let mime = tex::mime_for(&name, &[]).to_string();
            w.add_image(&ImageInfo { name, mime_type: mime, data: &[], uri: Some(rel.clone()) })?
        }
    };
    let m = w.add_material("ply_texture", [1.0, 1.0, 1.0, 1.0], 0.0, 1.0)?;
    match w.set_material_texture(m, RIG_TEX_BASE_COLOR, &RigTextureDesc::new(image)) {
        Ok(()) => {}
        Err(RIG_ERR_INVALID) => return Ok(m),
        Err(e) => return Err(e),
    }
    w.report(RIG_CAT_READ, RIG_SEV_INFO, "PLY_TEXTURE_READ", "TextureFile comment mapped to the base-colour texture of a new material (UV set 0)");
    if !has_uvs {
        w.report(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "PLY_TEXTURE_WITHOUT_UVS", "a TextureFile is named but the vertices carry no texture coordinates (s t / u v / texture_u texture_v); the texture is kept but cannot map");
    }
    Ok(m)
}

pub fn import(host: Host<'_>, path: &str, scene: *mut RigScene) -> R<()> {
    let mut w = SceneWriter::new(host, scene);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "parsing PLY header")?;
    let hdr = match header::parse(&bytes) {
        Ok(h) => h,
        Err(e) => return Err(fail(&mut w, &e)),
    };
    host.checkpoint(0.15, "parsing PLY body")?;
    let p: Parsed = match parse::parse(&bytes, &hdr) {
        Ok(p) => p,
        Err(e) => return Err(fail(&mut w, &e)),
    };
    let size = bytes.len();
    drop(bytes);
    host.checkpoint(0.7, "building mesh")?;

    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = if stem.is_empty() { "ply".to_string() } else { stem };
    w.set_metadata("format", "\"ply\"")?;
    w.set_metadata("source_unit_scale_meters", "1.0")?;
    w.set_metadata("source_right_handed", "true")?;
    w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_UNITS_ASSUMED", "units unspecified, assumed metres (PLY carries no unit)");
    w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_AXES_ASSUMED", "PLY has no axis convention; coordinates imported unchanged and read as Y-up");

    let material = texture_material(host, &mut w, path, &hdr.comments, p.uvs.is_some())?;
    let mesh = w.add_mesh(&name, &p.positions, &p.indices)?;
    if !p.indices.is_empty() {
        w.add_submesh(mesh, 0, p.indices.len() as u32, material)?;
    }
    if let Some(n) = &p.normals {
        w.set_vertex_attr(mesh, RIG_ATTR_NORMAL, 0, n.as_flattened())?;
    }
    if let Some((uv, names)) = &p.uvs {
        // PLY texture coordinates use a bottom-left origin; the IR is top-left.
        let flipped: Vec<[f32; 2]> = uv.iter().map(|t| [t[0], 1.0 - t[1]]).collect();
        w.set_vertex_attr(mesh, RIG_ATTR_UV, 0, flipped.as_flattened())?;
        w.report(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "PLY_UV_FLIPPED",
            &format!("texture coordinates '{names}': origin moved from bottom-left (PLY) to top-left (IR): v = 1 - v"),
        );
    }
    if let Some(c) = &p.colors {
        w.set_vertex_attr(mesh, RIG_ATTR_COLOR, 0, c.as_flattened())?;
        let alpha = if p.has_alpha { "RGBA" } else { "RGB (alpha 1)" };
        w.report(RIG_CAT_READ, RIG_SEV_INFO, "PLY_COLORS_READ", &format!("vertex colours {alpha} normalised to 0..1 as colour set 0"));
    }
    w.add_node(&name, -1, RigTrs::IDENTITY, mesh, -1)?;

    let st = &p.stats;
    if st.polygons > 0 {
        w.report(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "PLY_POLYGONS_TRIANGULATED",
            &format!("{} polygon(s) with more than three corners fan-triangulated into {} triangle(s); concave polygons may fold", st.polygons, st.fan_triangles),
        );
    }
    if st.short_faces > 0 {
        w.report(RIG_CAT_DROPPED, RIG_SEV_LOW, "PLY_DEGENERATE_FACES", &format!("{} face(s) with fewer than three corners dropped", st.short_faces));
    }
    if st.repeated_index > 0 {
        w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_REPEATED_INDEX", &format!("{} triangle(s) repeat a vertex index (zero area, kept)", st.repeated_index));
    }
    if st.clamped_colors > 0 {
        w.report(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "PLY_COLOR_CLAMPED", &format!("{} floating-point colour value(s) outside 0..1 clamped", st.clamped_colors));
    }
    if p.indices.is_empty() {
        w.report(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "PLY_NO_FACES", "the file has no faces (a point cloud); the vertices were imported as a mesh without triangles");
    }
    if st.trailing > 0 {
        w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_TRAILING_DATA", &format!("{} byte(s) after the last declared element were ignored", st.trailing));
    }
    for (i, d) in p.dropped.iter().enumerate() {
        if i == MAX_LISTED {
            w.report(RIG_CAT_DROPPED, RIG_SEV_LOW, "PLY_DROPPED_TRUNCATED", &format!("{} further dropped item(s) not listed", p.dropped.len() - MAX_LISTED));
            break;
        }
        w.report(RIG_CAT_DROPPED, d.severity, d.code, &format!("{} not imported (count {})", d.what, d.count));
    }
    if !hdr.unknown_lines.is_empty() {
        w.report(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "PLY_HEADER_LINES_DROPPED",
            &format!("{} header line(s) with an unknown keyword ignored: {}", hdr.unknown_lines.len(), hdr.unknown_lines.iter().take(MAX_QUOTED).map(|l| format!("\"{l}\"")).collect::<Vec<_>>().join(" | ")),
        );
    }
    quote(&mut w, "PLY_COMMENTS", "comment", &hdr.comments);
    quote(&mut w, "PLY_OBJ_INFO", "obj_info", &hdr.obj_info);
    let face_src = p.face_property.as_deref().unwrap_or("none");
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "PLY_READ",
        &format!(
            "{} PLY, {size} bytes: {} vertices, {} face(s) -> {} triangles (indices from '{face_src}'){}{}{}; no skeleton, skin or morph{}",
            hdr.encoding.keyword(),
            p.positions.len(),
            st.faces,
            p.indices.len() / 3,
            if p.normals.is_some() { ", normals" } else { "" },
            if p.uvs.is_some() { ", UVs" } else { "" },
            if p.colors.is_some() { ", vertex colours" } else { "" },
            if material >= 0 { ", a base-colour texture" } else { "; no material" },
        ),
    );
    host.progress(1.0, "PLY imported");
    Ok(())
}
