//! IR materials and images → viewport materials (ADR-0050). No GPU or UI
//! code: the renderer ([`bw_render`]) knows nothing of the IR, so this is
//! where texture slots, samplers, UV transforms and submeshes are turned
//! into what it draws.

use bw_ir::{AlphaMode, IrMaterial, IrMesh, IrScene, IrTextureRef, MagFilter, MinFilter, WrapMode};
use bw_render::texture::{MagFilter as RMag, MinFilter as RMin, Wrap};
use bw_render::{ImageInput, MaterialDesc, MeshPart, MeshVertex, SamplerDesc, TextureBinding, UvTransform};

/// Colour of a mesh part without a material (as before textures existed).
pub const NO_MATERIAL_COLOR: [f32; 4] = [0.7, 0.7, 0.72, 1.0];

fn wrap(w: WrapMode) -> Wrap {
    match w {
        WrapMode::Repeat => Wrap::Repeat,
        WrapMode::ClampToEdge => Wrap::ClampToEdge,
        WrapMode::MirroredRepeat => Wrap::MirroredRepeat,
    }
}

fn binding(t: &IrTextureRef) -> TextureBinding {
    TextureBinding {
        image: t.image as usize,
        uv_set: t.uv_set,
        sampler: SamplerDesc {
            wrap_u: wrap(t.sampler.wrap_u),
            wrap_v: wrap(t.sampler.wrap_v),
            mag_filter: t.sampler.mag_filter.map(|m| match m {
                MagFilter::Nearest => RMag::Nearest,
                MagFilter::Linear => RMag::Linear,
            }),
            min_filter: t.sampler.min_filter.map(|m| match m {
                MinFilter::Nearest => RMin::Nearest,
                MinFilter::Linear => RMin::Linear,
                MinFilter::NearestMipmapNearest => RMin::NearestMipmapNearest,
                MinFilter::LinearMipmapNearest => RMin::LinearMipmapNearest,
                MinFilter::NearestMipmapLinear => RMin::NearestMipmapLinear,
                MinFilter::LinearMipmapLinear => RMin::LinearMipmapLinear,
            }),
        },
        transform: t.transform.map(|x| UvTransform { offset: x.offset, rotation: x.rotation, scale: x.scale }),
    }
}

/// The viewport material of an IR material. Normal, occlusion and
/// metallic-roughness textures are not shown (the viewport has no PBR
/// shading), and nothing is invented for them.
pub fn material_desc(m: &IrMaterial) -> MaterialDesc {
    MaterialDesc {
        name: m.name.clone(),
        base_color: m.base_color,
        base_texture: m.base_color_texture.as_ref().map(binding),
        emissive_factor: m.emissive_factor,
        emissive_texture: m.emissive_texture.as_ref().map(binding),
        alpha_mode: match m.alpha_mode {
            AlphaMode::Opaque => bw_render::AlphaMode::Opaque,
            AlphaMode::Mask => bw_render::AlphaMode::Mask,
            AlphaMode::Blend => bw_render::AlphaMode::Blend,
        },
        alpha_cutoff: m.alpha_cutoff,
        double_sided: m.double_sided,
    }
}

pub fn material_descs(scene: &IrScene) -> Vec<MaterialDesc> {
    scene.materials.iter().map(material_desc).collect()
}

/// The scene's encoded images, in order.
pub fn image_inputs(scene: &IrScene) -> Vec<ImageInput<'_>> {
    scene.images.iter().map(|i| ImageInput { name: &i.name, data: &i.data }).collect()
}

/// Draw runs of a mesh, one per submesh with its material. When the
/// submeshes do not tile the index buffer exactly (gaps, overlaps, ranges
/// past the end), the whole mesh is one run with the first submesh's
/// material, which is what the viewport drew before parts existed.
pub fn mesh_parts(mesh: &IrMesh, material_count: usize) -> Vec<MeshPart> {
    let total = mesh.indices.len() as u64;
    let material = |m: Option<u32>| m.map(|k| k as usize).filter(|k| *k < material_count);
    let mut runs: Vec<_> = mesh.submeshes.iter().filter(|s| s.count > 0).collect();
    runs.sort_by_key(|s| s.start);
    let mut next = 0u64;
    let tiles = !runs.is_empty()
        && runs.iter().all(|s| {
            let ok = u64::from(s.start) == next && s.count % 3 == 0;
            next += u64::from(s.count);
            ok
        })
        && next == total;
    if tiles {
        return runs.iter().map(|s| MeshPart { first_index: s.start, index_count: s.count, material: material(s.material) }).collect();
    }
    let first = mesh.submeshes.first().and_then(|s| material(s.material));
    let n = (total - total % 3) as u32;
    if n == 0 { Vec::new() } else { vec![MeshPart { first_index: 0, index_count: n, material: first }] }
}

/// Copy UV sets 0 and 1 of `mesh` into `vertices` (a set that is missing or
/// shorter than the vertex list leaves zeros).
pub fn fill_uvs(vertices: &mut [MeshVertex], mesh: &IrMesh) {
    if let Some(uvs) = mesh.uvs.first() {
        vertices.iter_mut().zip(uvs).for_each(|(v, uv)| v.uv0 = *uv);
    }
    if let Some(uvs) = mesh.uvs.get(1) {
        vertices.iter_mut().zip(uvs).for_each(|(v, uv)| v.uv1 = *uv);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{IrImage, IrSampler, IrUvTransform, Submesh};

    fn mesh(indices: usize, subs: &[(u32, u32, Option<u32>)]) -> IrMesh {
        IrMesh {
            indices: vec![0; indices],
            submeshes: subs.iter().map(|&(start, count, material)| Submesh { start, count, material }).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn material_conversion_keeps_slots_samplers_and_transform() {
        let mut m = IrMaterial::basic("skin", [0.5, 0.6, 0.7, 0.8], 0.0, 1.0);
        m.base_color_texture = Some(IrTextureRef {
            image: 2,
            uv_set: 1,
            sampler: IrSampler { wrap_u: WrapMode::ClampToEdge, wrap_v: WrapMode::MirroredRepeat, mag_filter: Some(MagFilter::Nearest), min_filter: Some(MinFilter::LinearMipmapNearest) },
            transform: Some(IrUvTransform { offset: [0.1, 0.2], rotation: 0.5, scale: [2.0, 3.0] }),
        });
        m.emissive_texture = Some(IrTextureRef::new(0));
        m.emissive_factor = [0.1, 0.2, 0.3];
        m.alpha_mode = AlphaMode::Mask;
        m.alpha_cutoff = 0.25;
        m.double_sided = true;
        m.normal_texture = Some(IrTextureRef::new(1));
        let d = material_desc(&m);
        assert_eq!((d.name.as_str(), d.base_color, d.emissive_factor), ("skin", [0.5, 0.6, 0.7, 0.8], [0.1, 0.2, 0.3]));
        assert_eq!((d.alpha_mode, d.alpha_cutoff, d.double_sided), (bw_render::AlphaMode::Mask, 0.25, true));
        let b = d.base_texture.unwrap();
        assert_eq!((b.image, b.uv_set), (2, 1));
        assert_eq!((b.sampler.wrap_u, b.sampler.wrap_v), (Wrap::ClampToEdge, Wrap::MirroredRepeat));
        assert_eq!((b.sampler.mag_filter, b.sampler.min_filter), (Some(RMag::Nearest), Some(RMin::LinearMipmapNearest)));
        assert_eq!(b.transform, Some(UvTransform { offset: [0.1, 0.2], rotation: 0.5, scale: [2.0, 3.0] }));
        assert_eq!(d.emissive_texture.unwrap().image, 0);
        // A factor-only material converts to a plain colour.
        assert_eq!(material_desc(&IrMaterial::basic("", [1.0; 4], 0.0, 1.0)), MaterialDesc::colored([1.0; 4]));
    }

    #[test]
    fn parts_follow_submeshes_that_tile_the_indices() {
        let m = mesh(12, &[(6, 6, Some(1)), (0, 6, Some(0))]);
        let p = mesh_parts(&m, 2);
        assert_eq!(p, vec![MeshPart { first_index: 0, index_count: 6, material: Some(0) }, MeshPart { first_index: 6, index_count: 6, material: Some(1) }]);
        // A material index past the list means no material.
        assert_eq!(mesh_parts(&m, 1)[1].material, None);
    }

    #[test]
    fn parts_fall_back_to_the_whole_mesh() {
        // Gap, overlap, past the end, not whole triangles, none at all.
        for subs in [vec![(0, 6, Some(1)), (9, 3, Some(0))], vec![(0, 9, Some(1)), (6, 6, Some(0))], vec![(0, 15, Some(1))], vec![(0, 4, Some(1)), (4, 8, Some(0))], vec![]] {
            let m = mesh(12, &subs);
            let want = subs.first().and_then(|s| s.2).filter(|k| *k < 2).map(|k| k as usize);
            assert_eq!(mesh_parts(&m, 2), vec![MeshPart { first_index: 0, index_count: 12, material: want }], "{subs:?}");
        }
        assert!(mesh_parts(&mesh(0, &[]), 1).is_empty());
        // Stray indices that do not make a triangle are not drawn.
        assert_eq!(mesh_parts(&mesh(7, &[]), 1)[0].index_count, 6);
    }

    #[test]
    fn uv_sets_zero_and_one_are_copied() {
        let mut m = mesh(3, &[]);
        m.uvs = vec![vec![[0.1, 0.2], [0.3, 0.4]], vec![[0.5, 0.6]], vec![[0.9, 0.9]; 2]];
        let mut v = vec![MeshVertex::new([0.0; 3], [0.0; 3]); 3];
        fill_uvs(&mut v, &m);
        assert_eq!((v[0].uv0, v[1].uv0, v[2].uv0), ([0.1, 0.2], [0.3, 0.4], [0.0, 0.0]));
        assert_eq!((v[0].uv1, v[1].uv1), ([0.5, 0.6], [0.0, 0.0]));
    }

    #[test]
    fn images_are_passed_as_encoded_bytes() {
        let mut s = IrScene::default();
        s.images.push(IrImage { name: "a.png".into(), mime_type: "image/png".into(), data: vec![1, 2, 3], uri: None });
        let i = image_inputs(&s);
        assert_eq!((i.len(), i[0].name, i[0].data), (1, "a.png", &[1u8, 2, 3][..]));
    }
}
