//! Materials and images (ADR-0068).
//!
//! A material with a node tree (`Material.nodetree`) is read from its
//! Principled BSDF node (`bNode.idname` `ShaderNodeBsdfPrincipled`): the
//! input sockets' default values (`bNodeSocket.default_value` ->
//! `bNodeSocketValueRGBA.value[4]` / `bNodeSocketValueFloat.value`) and
//! links (`bNodeTree.links`: `fromnode` / `tonode` / `fromsock` /
//! `tosock`) from Image Texture nodes (`ShaderNodeTexImage`, image in
//! `bNode.id`), directly or through a Normal Map node. Without nodes the
//! viewport colour `r g b a`, `metallic` and `roughness` are used. Images
//! are `Image.name` (the file path; `//` = relative to the .blend file) and
//! `Image.packedfile` (`PackedFile.size`, `PackedFile.data`).

use crate::view::{Blend, S};

/// Node types that a simple material may contain without loss.
const SIMPLE_NODES: &[&str] =
    &["ShaderNodeBsdfPrincipled", "ShaderNodeOutputMaterial", "ShaderNodeTexImage", "ShaderNodeNormalMap", "ShaderNodeUVMap", "NodeReroute", "NodeFrame"];

#[derive(Debug, Clone, Default)]
pub struct Mat {
    pub name: String,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    /// Image `at` keys (struct offsets) for base colour and normal maps.
    pub base_image: Option<u64>,
    pub normal_image: Option<(u64, f32)>,
    pub alpha_linked: bool,
    /// Node types beyond a plain Principled BSDF (reported).
    pub extra_nodes: Vec<String>,
    /// Principled inputs driven by links that are not mapped (reported).
    pub unmapped_links: Vec<String>,
    pub no_principled: bool,
}

fn socket_value(b: &Blend, sock: &S) -> Option<Vec<f64>> {
    let p = sock.ptr("default_value");
    match b.struct_name_at(p)? {
        "bNodeSocketValueRGBA" => b.deref(p, "bNodeSocketValueRGBA")?.fs::<4>("value").map(|v| v.to_vec()),
        "bNodeSocketValueFloat" => b.deref(p, "bNodeSocketValueFloat")?.num("value").map(|v| vec![v]),
        "bNodeSocketValueVector" => b.deref(p, "bNodeSocketValueVector")?.fs::<3>("value").map(|v| v.to_vec()),
        _ => None,
    }
}

fn input<'b, 'd>(node: &S<'b, 'd>, names: &[&str]) -> Option<S<'b, 'd>> {
    let socks = node.list("inputs", "bNodeSocket");
    names.iter().find_map(|n| socks.iter().find(|s| s.str("identifier") == *n || s.str("name") == *n).copied())
}

pub fn read(b: &Blend, m: &S) -> Mat {
    let mut out = Mat {
        name: m.id_name(),
        base_color: [m.f("r") as f32, m.f("g") as f32, m.f("b") as f32, m.num("a").unwrap_or(1.0) as f32],
        metallic: m.f("metallic") as f32,
        roughness: m.num("roughness").unwrap_or(0.5) as f32,
        ..Mat::default()
    };
    let Some(tree) = m.to("nodetree", "bNodeTree") else { return out };
    if m.has("use_nodes") && m.i("use_nodes") == 0 {
        return out;
    }
    let nodes = tree.list("nodes", "bNode");
    let links = tree.list("links", "bNodeLink");
    let mut extra: Vec<String> = nodes.iter().map(|n| n.str("idname")).filter(|n| !SIMPLE_NODES.contains(&n.as_str())).collect();
    extra.sort();
    extra.dedup();
    out.extra_nodes = extra;
    let Some(bsdf) = nodes.iter().find(|n| n.str("idname") == "ShaderNodeBsdfPrincipled") else {
        out.no_principled = true;
        return out;
    };
    let val = |names: &[&str]| input(bsdf, names).and_then(|s| socket_value(b, &s));
    if let Some(v) = val(&["Base Color"]).filter(|v| v.len() >= 3) {
        out.base_color = [v[0] as f32, v[1] as f32, v[2] as f32, 1.0];
    }
    if let Some(v) = val(&["Metallic"]) {
        out.metallic = v[0] as f32;
    }
    if let Some(v) = val(&["Roughness"]) {
        out.roughness = v[0] as f32;
    }
    if let Some(v) = val(&["Alpha"]) {
        out.base_color[3] = v[0] as f32;
    }
    let strength = val(&["Emission Strength"]).map_or(1.0, |v| v[0]);
    if let Some(v) = val(&["Emission Color", "Emission"]).filter(|v| v.len() >= 3) {
        out.emissive = [(v[0] * strength) as f32, (v[1] * strength) as f32, (v[2] * strength) as f32];
    }

    // Links into the Principled node.
    let at = |p: u64| b.block_of(p).map(|(bl, off)| bl.at + off);
    let bsdf_at = Some(bsdf.at);
    let image_of = |node_ptr: u64| -> Option<u64> {
        let n = b.deref(node_ptr, "bNode")?;
        (n.str("idname") == "ShaderNodeTexImage").then(|| n.ptr("id")).filter(|&p| p != 0)
    };
    for l in &links {
        if at(l.ptr("tonode")) != bsdf_at {
            continue;
        }
        let Some(to) = b.deref(l.ptr("tosock"), "bNodeSocket") else { continue };
        let sock = to.str("name");
        let from = l.ptr("fromnode");
        match sock.as_str() {
            "Base Color" => match image_of(from) {
                Some(img) => out.base_image = Some(img),
                None => out.unmapped_links.push(sock),
            },
            "Alpha" => {
                out.alpha_linked = true;
                if image_of(from).is_none() {
                    out.unmapped_links.push(sock);
                }
            }
            "Normal" => {
                let nm = b.deref(from, "bNode").filter(|n| n.str("idname") == "ShaderNodeNormalMap");
                let mapped = nm.and_then(|nm| {
                    let strength = input(&nm, &["Strength"]).and_then(|s| socket_value(b, &s)).map_or(1.0, |v| v[0] as f32);
                    let col = input(&nm, &["Color"])?;
                    let link = links.iter().find(|k| at(k.ptr("tosock")) == Some(col.at))?;
                    image_of(link.ptr("fromnode")).map(|img| (img, strength))
                });
                match mapped {
                    Some(m) => out.normal_image = Some(m),
                    None => out.unmapped_links.push(sock),
                }
            }
            _ => out.unmapped_links.push(sock),
        }
    }
    out
}

pub struct Img {
    pub name: String,
    pub path: String,
    pub packed: Option<Vec<u8>>,
}

pub fn image(b: &Blend, im: &S) -> Img {
    let packed = im.to("packedfile", "PackedFile").and_then(|pf| {
        let n = pf.i("size").max(0) as usize;
        b.bytes_at(pf.ptr("data")).filter(|d| d.len() >= n && n > 0).map(|d| d[..n].to_vec())
    });
    // Blender 4.x+ packs into `packedfiles` (ImagePackedFile list) as well.
    let packed = packed.or_else(|| {
        im.list("packedfiles", "ImagePackedFile").iter().find_map(|ip| {
            let pf = ip.to("packedfile", "PackedFile")?;
            let n = pf.i("size").max(0) as usize;
            b.bytes_at(pf.ptr("data")).filter(|d| d.len() >= n && n > 0).map(|d| d[..n].to_vec())
        })
    });
    let path = if im.has("filepath") { im.str("filepath") } else { im.str("name") };
    Img { name: im.id_name(), path, packed }
}
