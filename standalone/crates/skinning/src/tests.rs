//! Unit tests for bw_skinning.

use crate::auto::{AutoInput, AutoSettings, Method, auto_weights, choose};
use crate::bones::{default_name_rules, mirror_bone_map, mirror_name, radial_bone_map};
use crate::ops::{self, MirrorDirection, TransferSource, Weights, canonical, normalize_one, weight_of};
use crate::paint::{Brush, BrushSettings, Falloff, Painter, Stroke};
use crate::spatial::{KdTree, TriBvh};
use crate::topology::{Topology, to_f64};
use crate::validate::{StressSettings, check_skin, collapse_hotspots};
use crate::{AutoError, plan_bind};
use bw_core::Cmd;
use bw_ir::{Influence, IrBone, IrMesh, IrNode, IrScene, IrSkeleton, SymmetrySettings};
use bw_math::{Trs, quat_from_axis_angle};

fn inf(b: u32, w: f32) -> Influence {
    Influence { bone_index: b, weight: w }
}

/// Closed capped tube along +Y from `y0` to `y1` (radius `r`).
fn tube(y0: f32, y1: f32, r: f32, rings: usize, segs: usize) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut p = Vec::new();
    let mut idx = Vec::new();
    for i in 0..rings {
        let y = y0 + (y1 - y0) * i as f32 / (rings - 1) as f32;
        for j in 0..segs {
            let a = std::f32::consts::TAU * j as f32 / segs as f32;
            p.push([r * a.cos(), y, r * a.sin()]);
        }
    }
    for i in 0..rings - 1 {
        for j in 0..segs {
            let a = (i * segs + j) as u32;
            let b = (i * segs + (j + 1) % segs) as u32;
            let c = a + segs as u32;
            let d = b + segs as u32;
            idx.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }
    let bottom = p.len() as u32;
    p.push([0.0, y0, 0.0]);
    let top = p.len() as u32;
    p.push([0.0, y1, 0.0]);
    let last = ((rings - 1) * segs) as u32;
    for j in 0..segs as u32 {
        let k = (j + 1) % segs as u32;
        idx.extend_from_slice(&[bottom, j, k]);
        idx.extend_from_slice(&[top, last + k, last + j]);
    }
    (p, idx)
}

/// Two-bone chain along +Y inside the tube `0..2`.
fn chain() -> IrSkeleton {
    let b0 = IrBone::new(1, -1, "upper", Trs { t: [0.0, 0.05, 0.0], ..Trs::IDENTITY }, 0.95);
    let b1 = IrBone::new(2, 0, "lower", Trs { t: [0.0, 0.95, 0.0], ..Trs::IDENTITY }, 0.95);
    let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones: vec![b0, b1], root_count: 0 };
    sk.recount_roots();
    sk
}

fn run(method: Method, p: &[[f32; 3]], i: &[u32], sk: &IrSkeleton) -> crate::AutoOutput {
    let s = AutoSettings { method, voxel_resolution: 40, ..AutoSettings::default() };
    auto_weights(&AutoInput { positions: p, indices: i, skeleton: sk, existing: None }, &s, &mut |_, _| true).expect("weights")
}

fn assert_bottom_top(out: &crate::AutoOutput, p: &[[f32; 3]]) {
    assert!(out.check.is_valid(), "{:?}", out.check);
    for (v, q) in p.iter().enumerate() {
        let sum: f32 = out.weights[v].iter().map(|x| x.weight).sum();
        assert!((sum - 1.0).abs() < 1e-4, "vertex {v} sums to {sum}");
        if q[1] < 0.35 {
            assert!(weight_of(&out.weights[v], 0) > 0.85, "{:?} bottom vertex {v} {:?}", out.method, out.weights[v]);
        }
        if q[1] > 1.65 {
            assert!(weight_of(&out.weights[v], 1) > 0.85, "{:?} top vertex {v} {:?}", out.method, out.weights[v]);
        }
    }
    // The joint blends.
    let mid = p.iter().position(|q| (q[1] - 1.0).abs() < 1e-4 && q[0] > 0.29).expect("mid ring");
    assert_eq!(out.weights[mid].len(), 2, "{:?} joint {:?}", out.method, out.weights[mid]);
}

/// A torso tube with a long "pelvis" at its back and a "thigh" whose head
/// sits forward and low, pointing down (her hips: the thigh heads forward of
/// the spine). Scaled by `k`.
fn hip_rig(k: f64) -> IrSkeleton {
    let pelvis = IrBone::new(1, -1, "pelvis", Trs { t: [0.0, 0.8 * k, -0.2 * k], ..Trs::IDENTITY }, 0.6 * k);
    let thigh = IrBone::new(2, 0, "thigh", Trs { t: [0.0, 0.0, 0.4 * k], r: quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::PI), s: [1.0; 3] }, 0.75 * k);
    let mut sk = IrSkeleton { id: 1, name: "hips".into(), bones: vec![pelvis, thigh], root_count: 0 };
    sk.recount_roots();
    sk
}

#[test]
fn heat_gives_skin_behind_a_bones_head_to_its_parent_at_any_size() {
    for k in [0.3f32, 1.0, 3.0] {
        let (p0, i) = tube(0.0, 2.0, 0.3, 41, 16);
        let p: Vec<[f32; 3]> = p0.iter().map(|q| [q[0] * k, q[1] * k, q[2] * k]).collect();
        let sk = hip_rig(k as f64);
        let segs = crate::bones::bind_segments(&sk);
        let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &AutoSettings { method: Method::Heat, ..Default::default() }, &mut |_, _| true).expect("weights");
        assert_eq!(out.method, Method::Heat);
        let kk = k as f64;
        let (mut belly, mut leg) = (0, 0);
        for (v, q) in p.iter().enumerate() {
            let (y, z) = (q[1] as f64 / kk, q[2] as f64 / kk);
            let x = q[0] as f64 / kk;
            let front = z > 0.25 && x.abs() < 0.15;
            if front && (1.1..=1.25).contains(&y) {
                // The setup matters: plain nearest-bone picks the thigh here.
                let qd = to_f64(*q);
                assert!(crate::bones::seg_distance(qd, &segs[1]) < crate::bones::seg_distance(qd, &segs[0]), "size {k}: thigh must be nearer at y {y}");
                let w = weight_of(&out.weights[v], 0);
                assert!(w > 0.5, "size {k}: belly vertex y {y:.2} must be led by the pelvis, got {:?}", out.weights[v]);
                belly += 1;
            }
            if front && y < 0.55 {
                let w = weight_of(&out.weights[v], 1);
                assert!(w > 0.6, "size {k}: vertex y {y:.2} below the hip must follow the thigh, got {:?}", out.weights[v]);
                leg += 1;
            }
        }
        assert!(belly >= 6 && leg >= 6, "size {k}: sampled {belly} belly / {leg} leg vertices");
    }
}

#[test]
fn behind_head_is_the_distance_past_the_head_plane() {
    let s = crate::bones::BoneSeg { index: 0, head: [0.0, 1.0, 0.0], tail: [0.0, 0.0, 0.0], deform: true };
    // The bone points down: above its head is behind it.
    assert!((crate::heat::behind_head([0.3, 1.25, 0.0], &s) - 0.25).abs() < 1e-12);
    assert_eq!(crate::heat::behind_head([0.3, 0.5, 0.0], &s), 0.0);
    assert_eq!(crate::heat::behind_head([0.3, 1.0, 0.0], &s), 0.0);
    // A zero-length bone has no direction: never behind.
    let z = crate::bones::BoneSeg { tail: [0.0, 1.0, 0.0], ..s };
    assert_eq!(crate::heat::behind_head([0.0, 2.0, 0.0], &z), 0.0);
}

#[test]
fn canonical_sums_sorts_and_drops() {
    let c = canonical(&[inf(2, 0.25), inf(0, 0.5), inf(2, 0.25), inf(9, 1.0), inf(1, -0.1), inf(3, f32::NAN)], 4);
    assert_eq!(c, vec![inf(0, 0.5), inf(2, 0.5)]);
}

#[test]
fn normalize_respects_locks() {
    let mut l = vec![inf(0, 0.5), inf(1, 0.2), inf(2, 0.2)];
    assert!(normalize_one(&mut l, &[true, false, false]));
    assert_eq!(l[0].weight, 0.5);
    assert!((l[1].weight - 0.25).abs() < 1e-6 && (l[2].weight - 0.25).abs() < 1e-6);
    let mut w = vec![vec![inf(0, 2.0)]];
    let st = ops::normalize(&mut w, None, &[], 1);
    assert_eq!(w[0], vec![inf(0, 1.0)]);
    assert_eq!(st.changed, vec![0]);
    // Only locked weights: cannot normalise.
    let mut l = vec![inf(0, 0.5)];
    assert!(!normalize_one(&mut l, &[true]));
    assert_eq!(l, vec![inf(0, 0.5)]);
}

#[test]
fn topology_welds_seams_and_counts_islands() {
    // Two triangles with a split (duplicated) shared edge, plus a far island.
    let p = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [5.0, 0.0, 0.0], [6.0, 0.0, 0.0], [5.0, 1.0, 0.0]];
    let i = vec![0, 1, 2, 3, 5, 4, 6, 7, 8];
    let t = Topology::new(&p, &i, 1e-6);
    assert_eq!(t.welded_len(), 7);
    assert_eq!(t.weld[1], t.weld[3]);
    assert_eq!(t.island_count, 2);
    assert_eq!(t.stats.boundary_edges, 7);
    assert!(!t.stats.is_clean());
    let (tp, ti) = tube(0.0, 2.0, 0.3, 6, 8);
    let tt = Topology::new(&tp, &ti, 1e-6);
    assert!(tt.stats.is_clean(), "{:?}", tt.stats);
    assert_eq!(tt.island_count, 1);
}

#[test]
fn topology_detects_non_manifold_fins() {
    // Five triangles sharing one edge.
    let mut p = vec![[0.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut i = Vec::new();
    for k in 0..5 {
        let a = k as f32 * 1.2;
        p.push([a.cos(), 0.5, a.sin()]);
        i.extend_from_slice(&[0, 1, 2 + k]);
    }
    let t = Topology::new(&p, &i, 1e-6);
    assert_eq!(t.stats.non_manifold_edges, 1);
    assert!(t.stats.non_manifold_ratio() > 0.9);
    assert_eq!(choose(&t, &AutoSettings::default()), Method::Voxel);
}

#[test]
fn spatial_queries_match_brute_force() {
    let (p, i) = tube(0.0, 2.0, 0.3, 6, 8);
    let pts: Vec<_> = p.iter().map(|q| to_f64(*q)).collect();
    let tris: Vec<[u32; 3]> = i.chunks(3).map(|t| [t[0], t[1], t[2]]).collect();
    let bvh = TriBvh::new(pts.clone(), tris);
    // From the axis to outside the wall is blocked; along the axis is not.
    assert!(bvh.segment_blocked([0.0, 1.0, 0.0], [1.0, 1.0, 0.0], &[], 1e-9));
    assert!(!bvh.segment_blocked([0.0, 0.5, 0.0], [0.0, 1.5, 0.0], &[], 1e-9));
    let (_, q, bary, d) = bvh.closest([1.0, 1.0, 0.0]).unwrap();
    assert!((d - 0.7).abs() < 0.05 && (q[0] - 0.3).abs() < 0.05);
    assert!((bary.iter().sum::<f64>() - 1.0).abs() < 1e-9);
    let tree = KdTree::new(pts.clone());
    for probe in [[0.1, 0.2, 0.3], [2.0, -1.0, 0.0], [0.0, 1.0, 0.0]] {
        let (k, d) = tree.nearest(probe).unwrap();
        let brute = pts.iter().map(|q| bw_math::length(bw_math::sub(*q, probe))).fold(f64::INFINITY, f64::min);
        assert!((d - brute).abs() < 1e-12);
        assert!((bw_math::length(bw_math::sub(pts[k as usize], probe)) - brute).abs() < 1e-12);
    }
    let near = tree.within([0.0, 0.0, 0.0], 0.31);
    assert_eq!(near.len(), 9); // bottom ring + bottom cap centre
}

#[test]
fn every_method_weights_a_two_bone_tube() {
    let (p, i) = tube(0.0, 2.0, 0.3, 21, 12);
    let sk = chain();
    for m in [Method::Heat, Method::Bbw, Method::Voxel, Method::Envelope] {
        let out = run(m, &p, &i, &sk);
        assert_eq!(out.method, m);
        assert!(out.notes.iter().any(|n| n.code == "SKIN_AUTO_METHOD"));
        if m != Method::Envelope {
            assert_bottom_top(&out, &p);
        } else {
            assert!(out.check.is_valid());
            assert!(out.notes.iter().any(|n| n.code == "SKIN_ROUGH_WEIGHTS"));
        }
    }
    // Auto picks BBW on a clean closed tube.
    assert_eq!(run(Method::Auto, &p, &i, &sk).method, Method::Bbw);
}

#[test]
fn weights_are_bit_identical_across_runs() {
    let (p, i) = tube(0.0, 2.0, 0.3, 15, 10);
    let sk = chain();
    for m in [Method::Heat, Method::Bbw, Method::Voxel] {
        let a = run(m, &p, &i, &sk);
        let b = run(m, &p, &i, &sk);
        let bits = |w: &Weights| w.iter().flat_map(|l| l.iter().map(|x| (x.bone_index, x.weight.to_bits()))).collect::<Vec<_>>();
        assert_eq!(bits(&a.weights), bits(&b.weights), "{m:?}");
        assert_eq!(a.notes, b.notes);
    }
}

#[test]
fn bbw_failure_falls_back_to_heat_and_is_reported() {
    let (mut p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    p.push([0.0, 1.0, 5.0]); // isolated vertex: BBW cannot solve it
    let out = run(Method::Bbw, &p, &i, &chain());
    assert_eq!(out.method, Method::Heat);
    assert!(out.notes.iter().any(|n| n.code == "SKIN_METHOD_FALLBACK"));
    assert!(out.notes.iter().any(|n| n.code == "HEAT_ISOLATED_VERTICES"));
    assert!(out.check.is_valid());
}

#[test]
fn cancel_stops_the_run() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let sk = chain();
    let mut calls = 0;
    let r = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &AutoSettings { method: Method::Heat, ..Default::default() }, &mut |f, _| {
        assert!((0.0..=1.0).contains(&f));
        calls += 1;
        calls < 3
    });
    assert_eq!(r.unwrap_err(), AutoError::Cancelled);
}

#[test]
fn rigid_islands_bind_whole_parts_to_one_bone() {
    let (mut p, mut i) = tube(0.0, 0.9, 0.3, 4, 6);
    let (p2, i2) = tube(1.1, 2.0, 0.3, 4, 6);
    let off = p.len() as u32;
    p.extend(p2);
    i.extend(i2.iter().map(|x| x + off));
    let sk = chain();
    let s = AutoSettings { method: Method::Rigid, ..Default::default() };
    let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &s, &mut |_, _| true).unwrap();
    for (v, w) in out.weights.iter().enumerate() {
        let want = if (v as u32) < off { 0 } else { 1 };
        assert_eq!(w, &vec![inf(want, 1.0)], "vertex {v}");
    }
    // Hybrid: only the second island rigid, the first is smooth (heat).
    let t = Topology::new(&p, &i, crate::topology::default_weld_eps(&p));
    let mut flags = vec![false; t.island_count];
    flags[t.island[t.weld[off as usize] as usize] as usize] = true;
    let s = AutoSettings { method: Method::Heat, rigid_islands: flags, ..Default::default() };
    let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &s, &mut |_, _| true).unwrap();
    assert!(out.weights[off as usize..].iter().all(|w| w == &vec![inf(1, 1.0)]));
    assert!(out.notes.iter().any(|n| n.code == "SKIN_RIGID_ISLANDS"));
}

#[test]
fn vertex_and_bone_masks_limit_the_region() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let sk = chain();
    let existing: Weights = vec![vec![inf(1, 1.0)]; p.len()];
    let mask: Vec<bool> = p.iter().map(|q| q[1] < 0.5).collect();
    let s = AutoSettings { method: Method::Heat, vertex_mask: Some(mask.clone()), bone_mask: Some(vec![true, false]), ..Default::default() };
    let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: Some(&existing) }, &s, &mut |_, _| true).unwrap();
    for (v, w) in out.weights.iter().enumerate() {
        if mask[v] {
            assert_eq!(w, &vec![inf(0, 1.0)]);
        } else {
            assert_eq!(w, &existing[v]);
        }
    }
}

/// Horizontal tube along X with arm.L (+X) and arm.R (−X).
fn arms() -> (Vec<[f32; 3]>, Vec<u32>, IrSkeleton) {
    let (p, i) = tube(-2.0, 2.0, 0.3, 21, 12);
    let p: Vec<[f32; 3]> = p.iter().map(|q| [q[1], q[0], q[2]]).collect();
    // Swapping two axes mirrors the mesh: restore the winding.
    let i: Vec<u32> = i.chunks(3).flat_map(|t| [t[0], t[2], t[1]]).collect();
    let l = IrBone::new(1, -1, "arm.L", Trs { t: [0.05, 0.0, 0.0], r: quat_from_axis_angle([0.0, 0.0, 1.0], -std::f64::consts::FRAC_PI_2), s: [1.0; 3] }, 1.9);
    let r = IrBone::new(2, -1, "arm.R", Trs { t: [-0.05, 0.0, 0.0], r: quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2), s: [1.0; 3] }, 1.9);
    let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones: vec![l, r], root_count: 0 };
    sk.recount_roots();
    (p, i, sk)
}

#[test]
fn bone_maps_by_name_and_geometry() {
    assert_eq!(mirror_name("arm.L", &default_name_rules()).as_deref(), Some("arm.R"));
    assert_eq!(mirror_name("hand_r", &default_name_rules()).as_deref(), Some("hand_l"));
    assert_eq!(mirror_name("LeftFoot", &default_name_rules()).as_deref(), Some("RightFoot"));
    assert_eq!(mirror_name("spine.lower", &default_name_rules()), None);
    let (_, _, mut sk) = arms();
    let sym = SymmetrySettings::default();
    assert_eq!(mirror_bone_map(&sk, &sym, &default_name_rules()), vec![Some(1), Some(0)]);
    sk.bones[0].name = "a".into();
    sk.bones[1].name = "b".into();
    assert_eq!(mirror_bone_map(&sk, &sym, &[]), vec![Some(1), Some(0)], "geometric match");
    // Radial: rotating the +X bone by 180° about Y lands on the −X bone.
    assert_eq!(radial_bone_map(&sk, [0.0, 1.0, 0.0], [0.0; 3], std::f64::consts::PI), vec![Some(1), Some(0)]);
}

#[test]
fn symmetric_auto_weights_mirror_exactly() {
    let (p, i, sk) = arms();
    let s = AutoSettings { method: Method::Heat, symmetry: Some((SymmetrySettings::default(), MirrorDirection::PositiveToNegative)), ..Default::default() };
    let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &s, &mut |_, _| true).unwrap();
    assert!(out.notes.iter().any(|n| n.code == "SKIN_SYMMETRIZED"));
    let tree = KdTree::new(p.iter().map(|q| to_f64(*q)).collect());
    for (v, q) in p.iter().enumerate() {
        if q[0] < -0.01 {
            let (m, _) = tree.nearest([-q[0] as f64, q[1] as f64, q[2] as f64]).unwrap();
            let swapped: Vec<Influence> = canonical(&out.weights[m as usize].iter().map(|x| inf(1 - x.bone_index, x.weight)).collect::<Vec<_>>(), 2);
            assert_eq!(out.weights[v], swapped, "vertex {v}");
        }
    }
    assert!(weight_of(&out.weights[p.iter().position(|q| q[0] > 1.9).unwrap()], 0) > 0.9);
}

#[test]
fn limit_prune_and_paste() {
    let mut w: Weights = vec![vec![inf(0, 0.4), inf(1, 0.3), inf(2, 0.2), inf(3, 0.1)]];
    let st = ops::limit(&mut w, 2, None, &[], 4);
    assert_eq!(st.removed, 2);
    assert_eq!(w[0].iter().map(|x| x.bone_index).collect::<Vec<_>>(), vec![0, 1]);
    assert!((w[0][0].weight - 0.4 / 0.7).abs() < 1e-6);
    // A locked weak bone survives the limit.
    let mut w: Weights = vec![vec![inf(0, 0.4), inf(1, 0.3), inf(2, 0.2), inf(3, 0.1)]];
    ops::limit(&mut w, 2, None, &[false, false, false, true], 4);
    assert_eq!(w[0].iter().map(|x| x.bone_index).collect::<Vec<_>>(), vec![0, 3]);
    // A tie at the cut drops the whole tied group (order-independent).
    let mut w: Weights = vec![vec![inf(0, 0.5), inf(1, 0.2), inf(2, 0.2), inf(3, 0.1)], vec![inf(0, 0.25), inf(1, 0.25), inf(2, 0.25), inf(3, 0.25)]];
    ops::limit(&mut w, 2, None, &[], 4);
    assert_eq!(w[0], vec![inf(0, 1.0)]);
    assert_eq!(w[1].iter().map(|x| x.bone_index).collect::<Vec<_>>(), vec![0, 1], "all tied: lower index wins");
    let mut w: Weights = vec![vec![inf(0, 0.995), inf(1, 0.005)], vec![inf(0, 0.004), inf(1, 0.004)]];
    ops::prune(&mut w, 0.01, None, &[], 2);
    assert_eq!(w[0], vec![inf(0, 1.0)]);
    assert_eq!(w[1], vec![inf(0, 1.0)], "never prunes a vertex empty");
    let st = ops::paste(&mut w, &[1, 7], &[inf(1, 1.0)], 2);
    assert_eq!(st.changed, vec![1]);
    assert_eq!(ops::diff(&[vec![inf(0, 1.0)], vec![]], &w), vec![(1, vec![inf(1, 1.0)])]);
}

#[test]
fn smoothing_keeps_seams_and_sums() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let t = Topology::new(&p, &i, 1e-6);
    let mut w: Weights = p.iter().map(|q| vec![inf(if q[1] < 1.0 { 0 } else { 1 }, 1.0)]).collect();
    let st = ops::smooth(&mut w, &t, None, 3, 0.5, &[], 2);
    assert!(!st.changed.is_empty());
    for l in &w {
        let s: f32 = l.iter().map(|x| x.weight).sum();
        assert!((s - 1.0).abs() < 1e-5);
    }
    let at_joint = p.iter().position(|q| (q[1] - 1.0).abs() < 1e-4 && q[0] > 0.29).unwrap();
    assert_eq!(w[at_joint].len(), 2);
    // Locked bone 0 keeps its weights where present.
    let mut w2: Weights = p.iter().map(|q| vec![inf(if q[1] < 1.0 { 0 } else { 1 }, 1.0)]).collect();
    ops::smooth(&mut w2, &t, None, 3, 0.5, &[true, false], 2);
    for (v, q) in p.iter().enumerate() {
        if q[1] < 1.0 {
            assert_eq!(weight_of(&w2[v], 0), 1.0);
        }
    }
}

#[test]
fn transfer_reproduces_weights_on_the_same_surface() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let sk = chain();
    let src = run(Method::Heat, &p, &i, &sk).weights;
    let mut dst: Weights = vec![Vec::new(); p.len()];
    let st = ops::transfer(&TransferSource { positions: &p, indices: &i, weights: &src }, &[Some(0), Some(1)], &p, &mut dst, None, 1e-3, 2);
    assert!(st.failed.is_empty());
    for (a, b) in src.iter().zip(&dst) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert_eq!(x.bone_index, y.bone_index);
            assert!((x.weight - y.weight).abs() < 1e-5);
        }
    }
    // Too far: left unchanged.
    let far: Vec<[f32; 3]> = vec![[10.0, 0.0, 0.0]];
    let mut d: Weights = vec![vec![]];
    let st = ops::transfer(&TransferSource { positions: &p, indices: &i, weights: &src }, &[Some(0), Some(1)], &far, &mut d, None, 1.0, 2);
    assert_eq!(st.failed, vec![0]);
}

#[test]
fn radial_copies_the_source_sector() {
    let (p, i, sk) = arms();
    let _ = i;
    let src: Weights = p.iter().map(|q| if q[0] > 0.0 { vec![inf(0, 1.0)] } else { vec![] }).collect();
    let mut w = src.clone();
    let map = radial_bone_map(&sk, [0.0, 1.0, 0.0], [0.0; 3], std::f64::consts::PI);
    let st = ops::radial(&mut w, &p, [0.0, 1.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0], 2, &[map], 1e-3);
    assert!(st.failed.is_empty(), "{:?}", st.failed);
    for (v, q) in p.iter().enumerate() {
        if q[0] < -0.01 {
            assert_eq!(w[v], vec![inf(1, 1.0)], "vertex {v}");
        }
    }
}

#[test]
fn validation_flags_every_problem() {
    let sk = chain();
    let w: Weights = vec![vec![], vec![inf(0, 0.5)], vec![inf(5, 1.0)], vec![inf(0, -0.5), inf(1, 1.5)], vec![inf(0, 1.0)]];
    let c = check_skin(&w, 5, &sk, 4);
    assert!(!c.is_valid());
    // Vertex 2's only influence is out of range: also effectively unweighted.
    assert_eq!(c.unweighted, vec![0, 2]);
    assert!(c.non_normalized.contains(&1));
    assert_eq!(c.bad_bone_index, vec![2]);
    assert_eq!(c.negative, vec![3]);
    let ok = check_skin(&[vec![inf(0, 1.0)], vec![inf(1, 1.0)]], 2, &sk, 4);
    assert!(ok.is_valid() && ok.is_clean(), "{ok:?}");
    assert!(check_skin(&[vec![inf(0, 1.0)]], 2, &sk, 4).count_mismatch);
}

#[test]
fn rigid_weights_have_no_collapse_hotspots() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let sk = chain();
    let w: Weights = vec![vec![inf(0, 1.0)]; p.len()];
    assert!(collapse_hotspots(&sk, &p, &i, &w, StressSettings::default()).is_empty());
}

fn scene_with_tube(mesh_offset: [f64; 3]) -> IrScene {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let p: Vec<[f32; 3]> = p.iter().map(|q| [q[0] - mesh_offset[0] as f32 + 1.0, q[1] - mesh_offset[1] as f32, q[2] - mesh_offset[2] as f32]).collect();
    let mut s = IrScene::default();
    s.skeletons.push(chain());
    s.meshes.push(IrMesh { id: 7, name: "tube".into(), normals: p.iter().map(|_| [0.0, 1.0, 0.0]).collect(), positions: p, indices: i, ..Default::default() });
    let node = |id, name: &str, t, mesh, skeleton| IrNode { id, name: name.into(), parent: None, local: Trs { t, ..Trs::IDENTITY }, mesh, skeleton, tags: vec![], visible: true };
    s.nodes.push(node(1, "armature", [1.0, 0.0, 0.0], None, Some(1)));
    s.nodes.push(node(2, "body", mesh_offset, Some(7), None));
    s.nodes.push(IrNode { parent: Some(2), ..node(3, "prop", [0.0, 0.5, 0.0], None, None) });
    s
}

fn world_points(s: &IrScene, node: u32) -> Vec<[f64; 3]> {
    let m = bw_core::ops::node_world(s, node);
    s.meshes[0].positions.iter().map(|q| bw_math::mat4_transform_point(&m, to_f64(*q))).collect()
}

#[test]
fn bind_bakes_node_transform_and_undoes_cleanly() {
    let original = scene_with_tube([1.0, 0.5, 0.0]);
    let before = world_points(&original, 2);
    let prop_world = bw_core::ops::node_world(&original, 3);
    let plan = plan_bind(&original, 7, 1).unwrap();
    assert!(plan.notes.iter().any(|n| n.code == "BIND_MESH_BAKED"));
    // Positions are in skeleton space: the tube runs 0..2 along the bones.
    let ys: Vec<f32> = plan.positions.iter().map(|q| q[1]).collect();
    assert!(ys.iter().cloned().fold(f32::INFINITY, f32::min).abs() < 1e-5);
    let sk = original.skeleton(1).unwrap().clone();
    let w = auto_weights(&AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: None }, &AutoSettings::default(), &mut |_, _| true).unwrap();
    let cmd = plan.finish(w.weights).unwrap();
    let mut s = original.clone();
    let inverse = cmd.apply(&mut s).unwrap();
    let after = world_points(&s, 2);
    for (a, b) in before.iter().zip(&after) {
        assert!(bw_math::length(bw_math::sub(*a, *b)) < 1e-5);
    }
    assert!(bw_math::mat4_max_abs_diff(&prop_world, &bw_core::ops::node_world(&s, 3)) < 1e-9, "child keeps its place");
    let skin = s.meshes[0].skin.as_ref().unwrap();
    assert_eq!(skin.inverse_bind_matrices.len(), 2);
    assert!(check_skin(&skin.influences_per_vertex, s.meshes[0].positions.len(), &sk, 4).is_valid());
    inverse.apply(&mut s).unwrap();
    assert_eq!(s, original);
}

#[test]
fn bind_rejects_bad_input_and_keeps_existing_weights() {
    let mut s = scene_with_tube([1.0, 0.0, 0.0]);
    assert_eq!(plan_bind(&s, 99, 1).unwrap_err().code, "MESH_MISSING");
    let plan = plan_bind(&s, 7, 1).unwrap();
    assert!(plan.notes.is_empty(), "nothing to bake");
    assert!(plan.existing.is_none());
    let n = s.meshes[0].positions.len();
    s.meshes[0].skin = Some(bw_ir::IrSkinBinding { skeleton: 1, influences_per_vertex: vec![vec![inf(1, 1.0)]; n], inverse_bind_matrices: vec![bw_math::IDENTITY; 2] });
    assert_eq!(plan_bind(&s, 7, 1).unwrap().existing.unwrap()[0], vec![inf(1, 1.0)]);
    for b in s.skeletons[0].bones.iter_mut() {
        b.deform = false;
    }
    assert_eq!(plan_bind(&s, 7, 1).unwrap_err().code, "BIND_NO_DEFORM_BONES");
    // Instanced with different transforms.
    let mut s = scene_with_tube([1.0, 0.0, 0.0]);
    s.nodes.push(IrNode { id: 9, name: "copy".into(), parent: None, local: Trs { t: [3.0, 0.0, 0.0], ..Trs::IDENTITY }, mesh: Some(7), skeleton: None, tags: vec![], visible: true });
    assert_eq!(plan_bind(&s, 7, 1).unwrap_err().code, "BIND_MESH_INSTANCED");
}

#[test]
fn replace_mesh_command_round_trips_and_validates() {
    let mut s = scene_with_tube([1.0, 0.0, 0.0]);
    let orig = s.clone();
    let mut m = s.meshes[0].clone();
    m.positions[0] = [9.0, 9.0, 9.0];
    let inv = Cmd::ReplaceMesh { mesh: m.clone() }.apply(&mut s).unwrap();
    assert_eq!(s.meshes[0], m);
    inv.apply(&mut s).unwrap();
    assert_eq!(s, orig);
    let mut bad = m;
    bad.normals.pop();
    assert_eq!(Cmd::ReplaceMesh { mesh: bad }.apply(&mut s).unwrap_err().code, "MESH_SHAPE");
}

#[test]
fn paint_strokes_are_one_undo_step_and_respect_locks() {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let sk = chain();
    let base = run(Method::Heat, &p, &i, &sk).weights;
    let mut painter = Painter::new(&p, &i, 2);
    let s = BrushSettings { brush: Brush::Add, radius: 0.6, strength: 1.0, value: 1.0, falloff: Falloff::Constant, ..Default::default() };
    let mut w = base.clone();
    let mut st = Stroke::new();
    st.dab(&painter, &mut w, &s, 0, [0.0, 2.0, 0.0], 1.0);
    st.dab(&painter, &mut w, &s, 0, [0.0, 1.9, 0.0], 1.0);
    for (v, q) in p.iter().enumerate() {
        let sum: f32 = w[v].iter().map(|x| x.weight).sum();
        assert!((sum - 1.0).abs() < 1e-5);
        if q[1] > 1.9 && q[0].abs() + q[2].abs() < 0.5 {
            assert!(weight_of(&w[v], 0) > 0.999, "vertex {v} {:?}", w[v]);
        }
    }
    let Some(Cmd::SetInfluences { mesh, vertices }) = st.clone().finish(7, &w) else { panic!("no command") };
    assert_eq!(mesh, 7);
    assert!(!vertices.is_empty());
    st.revert(&mut w);
    assert_eq!(w, base);
    // Locked bone 1: Add on bone 0 cannot take its weight.
    painter.locked = vec![false, true];
    let mut st = Stroke::new();
    st.dab(&painter, &mut w, &s, 0, [0.0, 2.0, 0.0], 1.0);
    for v in 0..p.len() {
        assert_eq!(weight_of(&w[v], 1), weight_of(&base[v], 1));
    }
    // Smooth / blur / erase / gradient keep sums at 1.
    painter.locked = vec![false; 2];
    for b in [Brush::Smooth, Brush::Blur, Brush::Erase, Brush::Average, Brush::Replace, Brush::Subtract] {
        let s = BrushSettings { brush: b, radius: 0.5, strength: 0.7, value: 0.3, ..Default::default() };
        let mut w = base.clone();
        let mut st = Stroke::new();
        st.dab(&painter, &mut w, &s, 0, [0.3, 1.0, 0.0], 1.0);
        st.dab(&painter, &mut w, &s, 0, [0.3, 1.1, 0.0], 1.0);
        for l in &w {
            let sum: f32 = l.iter().map(|x| x.weight).sum();
            assert!((sum - 1.0).abs() < 1e-4, "{b:?} {l:?}");
        }
    }
    let mut w = base.clone();
    let mut st = Stroke::new();
    st.gradient(&painter, &mut w, &BrushSettings { brush: Brush::Gradient, radius: f64::INFINITY, strength: 1.0, value: 1.0, ..Default::default() }, 0, [0.0, 0.0, 0.0], [0.0, 2.0, 0.0]);
    let mid = p.iter().position(|q| (q[1] - 1.0).abs() < 1e-4).unwrap();
    assert!((weight_of(&w[mid], 0) - 0.5).abs() < 1e-4);
}

#[test]
fn symmetric_paint_mirrors_the_bone() {
    let (p, i, sk) = arms();
    let _ = &sk;
    let mut painter = Painter::new(&p, &i, 2);
    painter.mirror_map = vec![Some(1), Some(0)];
    let mut w: Weights = p.iter().map(|q| vec![inf(if q[0] > 0.0 { 0 } else { 1 }, 0.5), inf(if q[0] > 0.0 { 1 } else { 0 }, 0.5)]).collect();
    let s = BrushSettings { brush: Brush::Replace, radius: 0.5, strength: 1.0, value: 1.0, falloff: Falloff::Constant, symmetry: Some(SymmetrySettings::default()), auto_normalize: true };
    let mut st = Stroke::new();
    st.dab(&painter, &mut w, &s, 0, [1.5, 0.0, 0.0], 1.0);
    let right = p.iter().position(|q| (q[0] - 1.6).abs() < 1e-4).unwrap();
    let left = p.iter().position(|q| (q[0] + 1.6).abs() < 1e-4).unwrap();
    assert_eq!(w[right], vec![inf(0, 1.0)]);
    assert_eq!(w[left], vec![inf(1, 1.0)]);
}

#[test]
fn mirror_op_copies_across_the_plane() {
    let (p, _, sk) = arms();
    let map = mirror_bone_map(&sk, &SymmetrySettings::default(), &default_name_rules());
    let mut w: Weights = p.iter().map(|q| if q[0] > 0.0 { vec![inf(0, 0.8), inf(1, 0.2)] } else { vec![] }).collect();
    let st = ops::mirror(&mut w, &p, &SymmetrySettings::default(), MirrorDirection::PositiveToNegative, &map, 1e-3, &[]);
    assert!(st.failed.is_empty());
    for (v, q) in p.iter().enumerate() {
        if q[0] < -0.01 {
            assert_eq!(w[v], vec![inf(0, 0.2), inf(1, 0.8)]);
        }
    }
}

// ------------------------------------------------------- scaling guards

/// CSR accumulation merges duplicate `(row, col)` entries deterministically.
#[test]
fn accumulate_rows_merges_duplicates_in_csr() {
    let rows = crate::topology::accumulate_rows(
        3,
        vec![(0, 1, 0.5), (0, 0, 1.0), (0, 1, 0.25), (2, 2, 1.0), (0, 0, -1.0)],
    );
    // Row 0: cols [0, 1], vals [0.0, 0.75]; row 1 empty; row 2: col [2], val [1.0].
    assert_eq!(rows.indptr, vec![0, 2, 2, 3]);
    assert_eq!(rows.cols, vec![0, 1, 2]);
    assert_eq!(rows.vals, vec![0.0, 0.75, 1.0]);
}

/// BVH build + visibility queries scale near-linearly with triangle count
/// (guards the per-query traversal stack reuse in `TriBvh`).
#[test]
fn bvh_visibility_scales_near_linearly() {
    let bench = |rings: usize| {
        let (p, i) = tube(0.0, 2.0, 0.3, rings, 32);
        let topo = Topology::new(&p, &i, crate::topology::default_weld_eps(&p));
        let t = std::time::Instant::now();
        let bvh = TriBvh::new(topo.positions.clone(), topo.triangles.clone());
        for w in (0..topo.welded_len()).step_by(7) {
            let q = topo.positions[w];
            std::hint::black_box(bvh.segment_blocked(q, [0.0, q[1], 0.0], &[w as u32], 1e-9));
        }
        t.elapsed().as_secs_f64()
    };
    let small = bench(400); // ~25k tris
    let large = bench(1600); // ~102k tris, 4x the size
    assert!(large <= 10.0 * small.max(1e-6), "BVH scaling regressed: {large:.3}s vs {small:.3}s");
}

/// Heat-diffusion weights scale near-linearly with triangle count (guards
/// the flat CSR Laplacian pipeline; 4x size ratio, generous bound).
#[test]
fn heat_weights_scale_near_linearly() {
    let bench = |rings: usize| {
        let (p, i) = tube(0.0, 2.0, 0.3, rings, 32);
        let t = std::time::Instant::now();
        let out = run(Method::Heat, &p, &i, &chain());
        assert!(out.weights.iter().all(|w| !w.is_empty()));
        t.elapsed().as_secs_f64()
    };
    let small = bench(400); // ~25k tris
    let large = bench(1600); // ~102k tris, 4x the size
    assert!(large <= 12.0 * small.max(1e-6), "heat scaling regressed: {large:.3}s vs {small:.3}s");
}

// ------------------------------------------------- parallel determinism (ADR-0040)

fn weight_bits(w: &Weights) -> Vec<(u32, u32)> {
    w.iter().flat_map(|l| l.iter().map(|x| (x.bone_index, x.weight.to_bits()))).collect()
}

/// `k` bones chained along +Y through the tube `0..2`.
fn long_chain(k: usize) -> IrSkeleton {
    let len = 1.9 / k as f64;
    let bones: Vec<IrBone> = (0..k)
        .map(|i| IrBone::new(i as u32 + 1, i as i32 - 1, format!("b{i}"), Trs { t: [0.0, if i == 0 { 0.05 } else { len }, 0.0], ..Trs::IDENTITY }, len))
        .collect();
    let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    sk
}

#[test]
fn partition_covers_the_range_in_order() {
    use crate::parallel::{map_parts, map_ranges, map_tasks, partition};
    assert!(partition(0, 4).is_empty());
    for (n, parts) in [(1, 8), (7, 3), (100, 8), (101, 1), (5, 5)] {
        let r = partition(n, parts);
        assert!(r.len() <= parts.max(1) && r.iter().all(|x| !x.is_empty()));
        assert_eq!(r.first().map(|x| x.start), Some(0));
        assert_eq!(r.last().map(|x| x.end), Some(n));
        assert!(r.windows(2).all(|w| w[0].end == w[1].start));
    }
    let seq: Vec<usize> = (0..10_000).map(|i| i * i).collect();
    for threads in [1, 2, 3, 8] {
        assert_eq!(map_ranges(10_000, threads, 100, |r| r.map(|i| i * i).collect()), seq);
        assert_eq!(map_parts(10_000, threads, 100, |r| r.len()).iter().sum::<usize>(), 10_000);
    }
    assert_eq!(map_tasks(3..9, |i| i * 10), vec![30, 40, 50, 60, 70, 80]);
}

#[test]
fn accumulate_rows_is_bit_identical_across_thread_counts() {
    // Many duplicates per cell with cancelling magnitudes: summation order matters.
    let n = 30_000usize;
    let mut s = 12345u64;
    let mut next = || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (s >> 33) as u32
    };
    let entries: Vec<(u32, u32, f64)> = (0..400_000)
        .map(|_| {
            let (r, c) = (next() % n as u32, next() % 12);
            (r, c, f64::from(next() % 2001) * 10f64.powi((next() % 9) as i32 - 4) - 1000.0)
        })
        .collect();
    let reference = crate::topology::accumulate_rows_with(n, entries.clone(), 1);
    assert_eq!(reference.indptr.len(), n + 1);
    for threads in [2, 3, 8] {
        let r = crate::topology::accumulate_rows_with(n, entries.clone(), threads);
        assert_eq!(r.indptr, reference.indptr, "threads {threads}");
        assert_eq!(r.cols, reference.cols, "threads {threads}");
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&r.vals), bits(&reference.vals), "threads {threads}");
    }
}

#[test]
fn laplacian_is_bit_identical_across_thread_counts() {
    let (p, i) = tube(0.0, 2.0, 0.3, 700, 32); // ~45k triangles: several chunks
    let topo = Topology::new(&p, &i, crate::topology::default_weld_eps(&p));
    let (a, ma) = crate::topology::cotan_laplacian_with(&topo, 1);
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    for threads in [2, 3, 8] {
        let (b, mb) = crate::topology::cotan_laplacian_with(&topo, threads);
        assert_eq!((&a.indptr, &a.cols, bits(&a.vals), bits(&ma)), (&b.indptr, &b.cols, bits(&b.vals), bits(&mb)), "threads {threads}");
    }
}

/// The whole heat pipeline (Laplacian, visibility, batched solves, cleanup)
/// gives the same bits and notes whatever the thread count, including with
/// one bone per solve batch so batches run concurrently.
#[test]
fn heat_weights_are_bit_identical_across_thread_counts() {
    let (p, i) = tube(0.0, 2.0, 0.3, 300, 32); // ~19k triangles, ~9.6k vertices
    for (bones, per_batch) in [(2, 32), (12, 1), (12, 5)] {
        let sk = if bones == 2 { chain() } else { long_chain(bones) };
        let run_with = |threads: usize| {
            let s = AutoSettings { method: Method::Heat, bones_per_batch: per_batch, threads, ..AutoSettings::default() };
            auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &s, &mut |_, _| true).expect("weights")
        };
        let reference = run_with(1);
        assert!(reference.check.is_valid(), "{:?}", reference.check);
        for threads in [2, 3, 8] {
            let out = run_with(threads);
            assert_eq!(weight_bits(&out.weights), weight_bits(&reference.weights), "{bones} bones, batch {per_batch}, threads {threads}");
            assert_eq!(out.notes, reference.notes);
        }
    }
}

/// BVH queries from several threads agree with a single thread (the traversal
/// stack is per thread).
#[test]
fn bvh_queries_are_thread_safe_and_identical() {
    let (p, i) = tube(0.0, 2.0, 0.3, 200, 32);
    let topo = Topology::new(&p, &i, crate::topology::default_weld_eps(&p));
    let bvh = TriBvh::new(topo.positions.clone(), topo.triangles.clone());
    let query = |w: usize| {
        let q = topo.positions[w];
        (bvh.segment_blocked(q, [0.0, q[1], 0.0], &[w as u32], 1e-9), bvh.closest([q[0] * 0.5, q[1], q[2] * 0.5]).map(|c| (c.0, c.3.to_bits())))
    };
    let n = topo.welded_len();
    let seq: Vec<_> = (0..n).map(query).collect();
    let par = crate::parallel::map_ranges(n, 8, 64, |r| r.map(query).collect());
    assert_eq!(seq, par);
}

/// Parallel stages keep their cost near-linear in the triangle count (the
/// same ratio guard as the sequential ones, with threading on).
#[test]
fn threaded_heat_scales_near_linearly() {
    let bench = |rings: usize| {
        let (p, i) = tube(0.0, 2.0, 0.3, rings, 32);
        let s = AutoSettings { method: Method::Heat, threads: 4, ..AutoSettings::default() };
        let t = std::time::Instant::now();
        let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &chain(), existing: None }, &s, &mut |_, _| true).expect("weights");
        assert!(out.weights.iter().all(|w| !w.is_empty()));
        t.elapsed().as_secs_f64()
    };
    let small = bench(400);
    let large = bench(1600);
    assert!(large <= 12.0 * small.max(1e-6), "threaded heat scaling regressed: {large:.3}s vs {small:.3}s");
}

/// Bone count must not blow up the per-vertex visibility work (nearest-six
/// selection instead of a full sort): 20x the bones costs well under 20x.
#[test]
fn heat_cost_grows_sublinearly_in_bone_count() {
    let (p, i) = tube(0.0, 2.0, 0.3, 200, 32);
    let time = |k: usize| {
        let sk = long_chain(k);
        let s = AutoSettings { method: Method::Heat, threads: 1, ..AutoSettings::default() };
        let t = std::time::Instant::now();
        let out = auto_weights(&AutoInput { positions: &p, indices: &i, skeleton: &sk, existing: None }, &s, &mut |_, _| true).expect("weights");
        assert!(out.check.is_valid(), "{:?}", out.check);
        t.elapsed().as_secs_f64()
    };
    let few = time(4);
    let many = time(80);
    assert!(many <= 20.0 * few.max(1e-6), "bone-count scaling regressed: {many:.3}s vs {few:.3}s");
}
/// The nearest-six shortcut in the heat bone-visibility stage (select, truncate,
/// sort) keeps exactly the prefix a full sort would, in the same order.
#[test]
fn nearest_selection_matches_full_sort() {
    let mut s = 99u64;
    let mut next = || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (s >> 33) as u32
    };
    let order = |a: &(f64, u32, usize), b: &(f64, u32, usize)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
    for len in [1usize, 5, 6, 7, 40, 500] {
        for _ in 0..200 {
            // Few distinct distances, so ties on `d` are common; indices are unique.
            let cand: Vec<(f64, u32, usize)> = (0..len).map(|k| (f64::from(next() % 7) * 0.25, (k as u32 * 7919) % 100_003, k)).collect();
            let mut full = cand.clone();
            full.sort_by(order);
            full.truncate(6);
            let mut part = cand;
            if part.len() > 6 {
                part.select_nth_unstable_by(5, order);
                part.truncate(6);
            }
            part.sort_by(order);
            assert_eq!(full, part);
        }
    }
}
#[test]
fn continuous_limit_has_no_jump_where_bones_swap_the_last_slot() {
    let inf = |b: u32, w: f32| Influence { bone_index: b, weight: w };
    // Two neighbouring vertices: bones 3 and 4 swap 4th and 5th place.
    let a = vec![inf(0, 0.4), inf(1, 0.2), inf(2, 0.15), inf(3, 0.1201), inf(4, 0.1199)];
    let b = vec![inf(0, 0.4), inf(1, 0.2), inf(2, 0.15), inf(3, 0.1199), inf(4, 0.1201)];
    let jump = |w: &Weights| -> f32 { (0..5u32).map(|k| (ops::weight_of(&w[0], k) - ops::weight_of(&w[1], k)).abs()).sum() };
    let mut hard = vec![a.clone(), b.clone()];
    ops::limit(&mut hard, 4, None, &[], 5);
    let mut soft = vec![a, b];
    let st = ops::limit_continuous(&mut soft, 4, None, &[], 5);
    assert!(jump(&hard) > 0.2, "the hard cut swaps a whole bone: {}", jump(&hard));
    assert!(jump(&soft) < 0.01, "continuous: {}", jump(&soft));
    assert_eq!(st.changed, vec![0, 1]);
    for v in &soft {
        assert!(v.len() <= 4);
        assert!((v.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(v.windows(2).all(|p| p[0].bone_index < p[1].bone_index), "canonical");
    }
    // Locked bones and all-tied lists use the hard limit.
    let tied = vec![vec![inf(0, 0.2), inf(1, 0.2), inf(2, 0.2), inf(3, 0.2), inf(4, 0.2)]];
    let (mut x, mut y) = (tied.clone(), tied);
    ops::limit(&mut x, 4, None, &[], 5);
    ops::limit_continuous(&mut y, 4, None, &[], 5);
    assert_eq!(x, y);
    let lockd = vec![vec![inf(0, 0.4), inf(1, 0.2), inf(2, 0.15), inf(3, 0.13), inf(4, 0.12)]];
    let (mut x, mut y) = (lockd.clone(), lockd);
    let locked = [false, false, false, false, true];
    ops::limit(&mut x, 4, None, &locked, 5);
    ops::limit_continuous(&mut y, 4, None, &locked, 5);
    assert_eq!(x, y);
    // Under the limit: untouched.
    let mut z = vec![vec![inf(0, 0.5), inf(1, 0.5)]];
    assert!(ops::limit_continuous(&mut z, 4, None, &[], 2).changed.is_empty());
}