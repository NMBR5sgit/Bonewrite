//! Corrective shape brushes (ADR-0078 slice 2).

use crate::paint::Falloff;
use crate::sculpt::*;

/// A flat 5×5 grid in the XZ plane, 0.25 apart, centred on the origin
/// (vertex 12 is the centre), plus a seam duplicate of the centre (25).
fn grid() -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut p = Vec::new();
    for z in 0..5 {
        for x in 0..5 {
            p.push([(x as f32 - 2.0) * 0.25, 0.0, (z as f32 - 2.0) * 0.25]);
        }
    }
    let mut idx = Vec::new();
    for z in 0..4u32 {
        for x in 0..4u32 {
            let a = z * 5 + x;
            idx.extend([a, a + 5, a + 1, a + 1, a + 5, a + 6]);
        }
    }
    p.push(p[12]);
    // Re-point one triangle at the duplicate, as a UV seam would.
    let t = idx.iter().position(|&v| v == 12).unwrap();
    idx[t] = 25;
    (p, idx)
}

fn settings(brush: CorrectiveBrush) -> SculptSettings {
    SculptSettings { brush, radius: 0.3, strength: 1.0, inflate: 0.1, falloff: Falloff::Linear }
}

#[test]
fn grab_moves_the_caught_vertices_and_keeps_seams_together() {
    let (p, idx) = grid();
    let sc = Sculptor::new(&p, &idx);
    let mut d = vec![[0.0f32; 3]; p.len()];
    let s = settings(CorrectiveBrush::Grab);
    let mut st = SculptStroke::new();
    st.grab(&sc, &mut d, &s, [0.0; 3], [0.0, 0.1, 0.0]);
    // The second call moves the same vertices, even with the cursor elsewhere.
    st.grab(&sc, &mut d, &s, [5.0, 0.0, 0.0], [0.0, 0.1, 0.0]);
    assert!((d[12][1] - 0.2).abs() < 1e-6, "{:?}", d[12]);
    assert_eq!(d[25], d[12], "the seam twin moves with it");
    assert!(d[13][1] > 0.0 && d[13][1] < d[12][1], "falloff");
    assert_eq!(d[0], [0.0; 3], "outside the radius");
    let changed = st.changed(&d);
    assert!(changed.contains(&12) && changed.contains(&25) && !changed.contains(&0));
    st.revert(&mut d);
    assert!(d.iter().all(|v| *v == [0.0; 3]));
}

#[test]
fn inflate_pushes_along_the_normal() {
    let (p, idx) = grid();
    let sc = Sculptor::new(&p, &idx);
    let mut d = vec![[0.0f32; 3]; p.len()];
    let mut st = SculptStroke::new();
    st.dab(&sc, &mut d, &settings(CorrectiveBrush::Inflate), [0.0; 3], 1.0);
    assert!((d[12][1].abs() - 0.03).abs() < 1e-6, "radius 0.3 x 0.1: {:?}", d[12]);
    assert!(d[12][0].abs() < 1e-7 && d[12][2].abs() < 1e-7);
    // A negative amount goes the other way.
    let mut e = vec![[0.0f32; 3]; p.len()];
    let s = SculptSettings { inflate: -0.1, ..settings(CorrectiveBrush::Inflate) };
    SculptStroke::new().dab(&sc, &mut e, &s, [0.0; 3], 1.0);
    assert!((e[12][1] + d[12][1]).abs() < 1e-7);
    // Grab settings make `dab` do nothing.
    let mut g = vec![[0.0f32; 3]; p.len()];
    SculptStroke::new().dab(&sc, &mut g, &settings(CorrectiveBrush::Grab), [0.0; 3], 1.0);
    assert!(g.iter().all(|v| *v == [0.0; 3]));
}

#[test]
fn smooth_spreads_a_spike_and_leaves_uniform_corrections_alone() {
    let (p, idx) = grid();
    let sc = Sculptor::new(&p, &idx);
    let mut d = vec![[0.0f32; 3]; p.len()];
    d[12] = [0.0, 1.0, 0.0];
    d[25] = [0.0, 1.0, 0.0];
    let s = SculptSettings { strength: 0.5, ..settings(CorrectiveBrush::Smooth) };
    SculptStroke::new().dab(&sc, &mut d, &s, [0.0; 3], 1.0);
    assert!(d[12][1] < 1.0 && d[12][1] > 0.0);
    assert!(d[13][1] > 0.0);
    let mut u = vec![[0.1f32, 0.2, 0.3]; p.len()];
    SculptStroke::new().dab(&sc, &mut u, &s, [0.0; 3], 1.0);
    assert!(u.iter().all(|v| (v[0] - 0.1).abs() < 1e-6 && (v[1] - 0.2).abs() < 1e-6 && (v[2] - 0.3).abs() < 1e-6));
}

#[test]
fn relax_evens_spacing_without_leaving_the_surface() {
    let (p, idx) = grid();
    let sc = Sculptor::new(&p, &idx);
    let mut d = vec![[0.0f32; 3]; p.len()];
    d[12] = [0.1, 0.0, 0.05];
    d[25] = d[12];
    let mut st = SculptStroke::new();
    for _ in 0..3 {
        st.dab(&sc, &mut d, &settings(CorrectiveBrush::Relax), [0.0; 3], 1.0);
    }
    assert!(d[12][0].abs() < 0.1 && d[12][2].abs() < 0.05, "pulled back towards even spacing: {:?}", d[12]);
    assert!(d.iter().all(|v| v[1].abs() < 1e-6), "a flat surface stays flat");
    // Repeatable bit for bit.
    let mut again = vec![[0.0f32; 3]; p.len()];
    again[12] = [0.1, 0.0, 0.05];
    again[25] = again[12];
    let mut st = SculptStroke::new();
    for _ in 0..3 {
        st.dab(&sc, &mut again, &settings(CorrectiveBrush::Relax), [0.0; 3], 1.0);
    }
    assert_eq!(again, d);
}
