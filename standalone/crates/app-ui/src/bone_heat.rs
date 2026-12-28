//! Bone heat visualization (roadmap features 7-8): colour skinned meshes
//! by weight influence in the viewport without weight-paint mode. Modes:
//! the active bone's weight (feature 7), all bones as a rainbow by bone
//! index, per-vertex influence count, and problem vertices (unweighted,
//! over the influence limit, or not normalised).

use crate::settings::{HeatPalette, heat_color, problem_colors};
use bw_ir::{BoneKey, IrScene};

/// What the bone-heat colours show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoneHeatMode {
    /// The active bone's weight: blue 0 to red 1 (feature 7).
    #[default]
    ActiveBone,
    /// Every bone as a rainbow by bone index (the dominant bone's hue).
    AllBones,
    /// Per-vertex influence count, grayscale from 1 to the mesh maximum.
    InfluenceCount,
    /// Problems only: unweighted, over the influence limit or not
    /// normalised are red, the rest neutral.
    Problems,
}

impl BoneHeatMode {
    pub const ALL: [BoneHeatMode; 4] = [BoneHeatMode::ActiveBone, BoneHeatMode::AllBones, BoneHeatMode::InfluenceCount, BoneHeatMode::Problems];

    pub fn label(&self) -> &'static str {
        match self {
            Self::ActiveBone => "Active bone",
            Self::AllBones => "All bones",
            Self::InfluenceCount => "Influence count",
            Self::Problems => "Problems",
        }
    }
}

/// More than this many influences on a vertex is a problem (as the skin
/// validation's default limit).
pub const LIMIT: usize = 4;

/// Per-vertex colours of mesh `mesh_index` in `mode`. Meshes without skin
/// come back empty. `ActiveBone` without a bone on this mesh's skeleton is
/// empty too.
pub fn colors(scene: &IrScene, mesh_index: usize, mode: BoneHeatMode, bone: Option<BoneKey>, palette: HeatPalette) -> Vec<[f32; 4]> {
    let Some(mesh) = scene.meshes.get(mesh_index) else { return vec![] };
    let Some(skin) = mesh.skin.as_ref() else { return vec![] };
    let Some(sk) = scene.skeleton(skin.skeleton) else { return vec![] };
    let active = match (mode, bone) {
        (BoneHeatMode::ActiveBone, Some(b)) => sk.index_of(b.bone),
        _ => None,
    };
    if mode == BoneHeatMode::ActiveBone && active.is_none() {
        return vec![];
    }
    let max_count = skin.influences_per_vertex.iter().map(|v| v.len()).max().unwrap_or(1).max(1);
    let (bad, ok) = problem_colors(palette);
    skin.influences_per_vertex
        .iter()
        .map(|influences| match mode {
            BoneHeatMode::ActiveBone => {
                let w: f32 = influences.iter().filter(|i| i.bone_index as usize == active.unwrap()).map(|i| i.weight).sum();
                heat_color(palette, w)
            }
            BoneHeatMode::AllBones => {
                let Some(best) = influences.iter().max_by(|a, b| a.weight.total_cmp(&b.weight)) else { return ok };
                let hue = best.bone_index as f32 / sk.bones.len().max(1) as f32;
                hsv(hue, 0.85, 0.95)
            }
            BoneHeatMode::InfluenceCount => {
                let t = (influences.len() as f32 / max_count as f32).clamp(0.0, 1.0);
                [t, t, t, 1.0]
            }
            BoneHeatMode::Problems => {
                let sum: f32 = influences.iter().map(|i| i.weight).sum();
                let problem = influences.is_empty() || influences.len() > LIMIT || (sum - 1.0).abs() > 0.01;
                if problem { bad } else { ok }
            }
        })
        .collect()
}

/// HSV (h in 0..1) to RGBA, full saturation and value.
fn hsv(h: f32, s: f32, v: f32) -> [f32; 4] {
    let h = (h % 1.0) * 6.0;
    let i = h.floor();
    let f = h - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i as u32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [r, g, b, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{IrBone, IrMesh, IrSkinBinding, IrSkeleton};

    fn scene() -> IrScene {
        let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones: vec![IrBone::new(10, -1, "a", bw_math::Trs::IDENTITY, 1.0), IrBone::new(20, 0, "b", bw_math::Trs::IDENTITY, 1.0)], root_count: 0 };
        sk.recount_roots();
        let mesh = IrMesh {
            id: 5,
            name: "m".into(),
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
            indices: vec![0, 1, 2],
            skin: Some(IrSkinBinding {
                skeleton: 1,
                influences_per_vertex: vec![
                    vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }],
                    vec![bw_ir::Influence { bone_index: 0, weight: 0.5 }, bw_ir::Influence { bone_index: 1, weight: 0.5 }],
                    vec![bw_ir::Influence { bone_index: 1, weight: 0.25 }],
                    vec![],
                ],
                inverse_bind_matrices: vec![bw_math::IDENTITY; 2],
            }),
            ..Default::default()
        };
        IrScene { skeletons: vec![sk], meshes: vec![mesh], ..Default::default() }
    }

    #[test]
    fn active_bone_ramps_by_weight() {
        let s = scene();
        let c = colors(&s, 0, BoneHeatMode::ActiveBone, Some(BoneKey { skeleton: 1, bone: 10 }), HeatPalette::Classic);
        assert_eq!(c.len(), 4);
        assert_ne!(c[0], c[1]);
        assert_eq!(c[2], heat_color(HeatPalette::Classic, 0.0));
        assert_eq!(c[3], heat_color(HeatPalette::Classic, 0.0));
        // No active bone: nothing.
        assert!(colors(&s, 0, BoneHeatMode::ActiveBone, None, HeatPalette::Classic).is_empty());
    }

    #[test]
    fn other_modes_colour_by_index_count_and_problems() {
        let s = scene();
        let c = colors(&s, 0, BoneHeatMode::AllBones, None, HeatPalette::Classic);
        assert_eq!(c.len(), 4);
        assert_eq!(c[3], problem_colors(HeatPalette::Classic).1); // unweighted: neutral
        let c = colors(&s, 0, BoneHeatMode::InfluenceCount, None, HeatPalette::Classic);
        assert_eq!(c[0], [0.5, 0.5, 0.5, 1.0]); // 1 of max 2 influences
        assert_eq!(c[1], [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(c[3], [0.0, 0.0, 0.0, 1.0]); // 0 influences: black
        let (bad, ok) = problem_colors(HeatPalette::Classic);
        let c = colors(&s, 0, BoneHeatMode::Problems, None, HeatPalette::Classic);
        assert_eq!(c[0], ok); // normalised, single influence
        assert_eq!(c[1], ok); // normalised
        assert_eq!(c[2], bad); // 0.25: not normalised
        assert_eq!(c[3], bad); // unweighted
    }
}