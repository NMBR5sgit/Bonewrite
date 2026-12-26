//! The scene an exporter sees through the C ABI, rebuilt as an
//! [`IrScene`] so the rig engine can evaluate it (ADR-0065).
//!
//! Plugins never see the host's IR, only [`SceneReader`] handles. Every
//! element gets its handle index as its id (nodes, meshes, skeletons), bone
//! ids are the bone's own id, and the host's v3 rig data JSON is merged back
//! with the host's parser (`bw_plugin_host::rig_json::apply`) so constraints,
//! attributes and expressions evaluate as they do in the Studio. What the
//! ABI does not carry (node tags and visibility, stored diagnostics) is
//! reported by the host itself (`report_unexposed_for`).

use crate::write::Issue;
use bw_core::{Category, FidelityReport};
use bw_ir::{
    AnimPath, AnimTarget, Influence, Interpolation, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrMaterial, IrMesh, IrNode, IrScene, IrSkeleton,
    IrSkinBinding, Submesh,
};
use bw_math::{Mat4, Trs};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;

fn trs(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

/// Handle `i` as an id when it names one of `n` elements.
fn handle(i: i32, n: usize) -> Option<u32> {
    usize::try_from(i).ok().filter(|&i| i < n).and_then(|i| u32::try_from(i).ok())
}

fn chunks<const N: usize>(v: Option<&[f32]>) -> Vec<[f32; N]> {
    v.map_or_else(Vec::new, |v| v.as_chunks::<N>().0.to_vec())
}

fn missing(what: &str, i: usize) -> String {
    format!("the host returned no data for {what} {i}")
}

/// Rebuild the scene. Errors only when the host fails to return an element
/// it counted (a host bug); problems with the data itself become issues.
pub fn read_scene(r: &SceneReader) -> Result<(IrScene, Vec<Issue>), String> {
    let mut sc = IrScene::default();
    let mut issues = Vec::new();
    let (nn, nm, nk, nmat) = (r.node_count(), r.mesh_count(), r.skeleton_count(), r.material_count());

    for s in 0..nk {
        let (name, bone_count) = r.skeleton(s).ok_or_else(|| missing("skeleton", s))?;
        let mut sk = IrSkeleton { id: s as u32, name, bones: Vec::with_capacity(bone_count), root_count: 0 };
        for b in 0..bone_count {
            let bi = r.bone(s, b).ok_or_else(|| missing("bone", b))?;
            let mut bone = IrBone::new(bi.id, bi.parent_index, bi.name, trs(&bi.rest_local), bi.length);
            bone.bind_local = trs(&bi.bind_local);
            bone.roll = bi.roll;
            bone.deform = bi.deform;
            sk.bones.push(bone);
        }
        sk.recount_roots();
        sc.skeletons.push(sk);
    }

    for i in 0..nmat {
        let m = r.material(i).ok_or_else(|| missing("material", i))?;
        sc.materials.push(IrMaterial { name: m.name, base_color: m.base_color, metallic: m.metallic, roughness: m.roughness, ..IrMaterial::default() });
    }

    for i in 0..nm {
        let info = r.mesh(i).ok_or_else(|| missing("mesh", i))?;
        let mut m = IrMesh {
            id: i as u32,
            name: r.mesh_name(i).unwrap_or_default(),
            positions: info.positions.to_vec(),
            indices: info.indices.to_vec(),
            normals: chunks::<3>(r.vertex_attr(i, RIG_ATTR_NORMAL, 0)),
            tangents: chunks::<4>(r.vertex_attr(i, RIG_ATTR_TANGENT, 0)),
            ..IrMesh::default()
        };
        for set in 0..info.uv_set_count {
            m.uvs.push(chunks::<2>(r.vertex_attr(i, RIG_ATTR_UV, set as u32)));
        }
        for set in 0..info.color_set_count {
            m.colors.push(chunks::<4>(r.vertex_attr(i, RIG_ATTR_COLOR, set as u32)));
        }
        for k in 0..info.submesh_count {
            let (start, count, material) = r.submesh(i, k).ok_or_else(|| missing("submesh", k))?;
            m.submeshes.push(Submesh { start, count, material: handle(material, nmat) });
        }
        for k in 0..info.morph_count {
            let t = r.morph(i, k).ok_or_else(|| missing("morph target", k))?;
            m.blend_shapes.push(IrBlendShape {
                name: t.name,
                position_deltas: t.position_deltas.to_vec(),
                normal_deltas: t.normal_deltas.map(<[_]>::to_vec),
                default_weight: t.default_weight,
            });
        }
        if let Some(skeleton) = handle(info.skin_skeleton, nk) {
            let s = r.skin(i).ok_or_else(|| missing("skin of mesh", i))?;
            let mut at = 0usize;
            let mut per_vertex = Vec::with_capacity(s.counts.len());
            for &c in s.counts {
                let end = at
                    .checked_add(c as usize)
                    .filter(|&e| e <= s.bones.len() && e <= s.weights.len())
                    .ok_or_else(|| format!("skin of mesh {i}: influence counts exceed the influence list"))?;
                per_vertex.push(s.bones[at..end].iter().zip(&s.weights[at..end]).map(|(&bone_index, &weight)| Influence { bone_index, weight }).collect());
                at = end;
            }
            let inverse_bind_matrices: Vec<Mat4> = s.inverse_bind_matrices.to_vec();
            m.skin = Some(IrSkinBinding { skeleton, influences_per_vertex: per_vertex, inverse_bind_matrices });
        }
        sc.meshes.push(m);
    }

    for i in 0..nn {
        let n = r.node(i).ok_or_else(|| missing("node", i))?;
        sc.nodes.push(IrNode {
            id: i as u32,
            name: n.name,
            parent: handle(n.parent, nn),
            local: trs(&n.local),
            mesh: handle(n.mesh, nm),
            skeleton: handle(n.skeleton, nk),
            tags: Vec::new(),
            visible: true,
        });
    }

    let mut bad_channels = 0usize;
    for c in 0..r.animation_count() {
        let (name, count) = r.animation(c).ok_or_else(|| missing("animation clip", c))?;
        let mut clip = IrAnimationClip { name, channels: Vec::with_capacity(count) };
        for k in 0..count {
            let ch = r.anim_channel(c, k).ok_or_else(|| missing("animation channel", k))?;
            let target = match ch.target_kind {
                RIG_ANIM_TARGET_BONE => handle(ch.target, nk).and_then(|s| {
                    let b = usize::try_from(ch.bone).ok()?;
                    Some(AnimTarget::Bone { skeleton: s, bone_id: sc.skeletons[s as usize].bones.get(b)?.id })
                }),
                RIG_ANIM_TARGET_NODE => handle(ch.target, nn).map(|node| AnimTarget::Node { node }),
                RIG_ANIM_TARGET_MORPH => handle(ch.target, nm).map(|mesh| AnimTarget::Morph { mesh }),
                _ => None,
            };
            match (target, AnimPath::from_code(ch.path), Interpolation::from_code(ch.interpolation)) {
                (Some(target), Some(path), Some(interpolation)) => {
                    clip.channels.push(IrAnimChannel { target, path, interpolation, times: ch.times.to_vec(), values: ch.values.to_vec() })
                }
                _ => bad_channels += 1,
            }
        }
        sc.animations.push(clip);
    }
    if bad_channels > 0 {
        issues.push(Issue {
            category: RIG_CAT_DROPPED,
            severity: RIG_SEV_MEDIUM,
            code: "ABC_CHANNELS_INVALID",
            message: format!("{bad_channels} animation channel(s) with an unknown target, path or interpolation code are not evaluated"),
        });
    }

    // Extensions are only counted (Alembic has no place for them).
    for i in 0..r.extension_count() {
        let (key, json) = r.extension(i).ok_or_else(|| missing("extension", i))?;
        sc.extensions.data.insert(key, serde_json::from_str(&json).unwrap_or(serde_json::Value::Null));
    }

    if let Some(text) = r.rig_json() {
        let mut rep = FidelityReport::new("export", crate::PLUGIN_ID);
        bw_plugin_host::rig_json::apply(&mut sc, &mut rep, &text);
        let problems: Vec<String> = rep
            .entries
            .iter()
            .filter(|e| matches!(e.category, Category::Warning | Category::Error | Category::Dropped))
            .map(|e| format!("{}: {}", e.code, e.message))
            .collect();
        if !problems.is_empty() {
            issues.push(Issue {
                category: RIG_CAT_WARNING,
                severity: RIG_SEV_MEDIUM,
                code: "ABC_RIG_DATA_PARTIAL",
                message: format!(
                    "{} part(s) of the rig data could not be applied for evaluation, so the bake runs without them: {}",
                    problems.len(),
                    problems.join("; ")
                ),
            });
        }
    }
    Ok((sc, issues))
}
