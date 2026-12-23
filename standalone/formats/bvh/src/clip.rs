//! Animation clips carried in the scene extension [`ANIMATION_KEY`].
//!
//! Plugin ABI v1 has no animation functions, so `IrScene.animations`
//! cannot be filled or read by a plugin. The importer stores the MOTION
//! section as typed keyframes in the extension bag instead (reported as
//! Converted `BVH_MOTION_AS_EXTENSION`), and the exporter reads them back.
//! The shape is format-neutral IR space, so a later ABI can map it onto
//! `IrAnimationClip` one to one:
//!
//! ```json
//! {"clips": [{
//!   "name": "walk", "skeleton": 0, "frame_time": 0.0333,
//!   "times": [0.0, 0.0333, ...],                     // seconds, ascending
//!   "tracks": [{
//!     "bone_id": 0, "bone": "Hips",
//!     "translation": [[x, y, z], ...],               // local, metres, optional
//!     "rotation": [[x, y, z, w], ...]                // local, unit quaternion, optional
//!   }]
//! }]}
//! ```
//!
//! Values are absolute local transforms (the same space as the bone's
//! `rest_local`), one per entry of `times`.

use serde_json::{Map, Value, json};

pub const ANIMATION_KEY: &str = "bvh:animation";
pub const JOINTS_KEY: &str = "bvh:joints";

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub bone_id: u32,
    pub bone: String,
    pub translation: Option<Vec<[f64; 3]>>,
    pub rotation: Option<Vec<[f64; 4]>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub name: String,
    pub skeleton: Option<u32>,
    pub frame_time: Option<f64>,
    pub times: Vec<f64>,
    pub tracks: Vec<Track>,
}

pub fn to_json(clips: &[Clip]) -> Value {
    let clips: Vec<Value> = clips
        .iter()
        .map(|c| {
            let tracks: Vec<Value> = c
                .tracks
                .iter()
                .map(|t| {
                    let mut o = Map::new();
                    o.insert("bone_id".into(), json!(t.bone_id));
                    o.insert("bone".into(), json!(t.bone));
                    if let Some(v) = &t.translation {
                        o.insert("translation".into(), json!(v));
                    }
                    if let Some(v) = &t.rotation {
                        o.insert("rotation".into(), json!(v));
                    }
                    Value::Object(o)
                })
                .collect();
            let mut o = Map::new();
            o.insert("name".into(), json!(c.name));
            if let Some(s) = c.skeleton {
                o.insert("skeleton".into(), json!(s));
            }
            if let Some(ft) = c.frame_time {
                o.insert("frame_time".into(), json!(ft));
            }
            o.insert("times".into(), json!(c.times));
            o.insert("tracks".into(), Value::Array(tracks));
            Value::Object(o)
        })
        .collect();
    json!({ "clips": clips })
}

/// What [`from_json`] could not use (each is reported by the exporter).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// Clips without a valid `times` array (or not objects).
    pub clips: usize,
    /// Tracks with a bad bone id or value arrays not matching `times`.
    pub tracks: usize,
    /// Track keys other than translation/rotation (e.g. `scale`).
    pub other_channels: usize,
}

fn vec_n<const N: usize>(v: &Value) -> Option<[f64; N]> {
    let a = v.as_array().filter(|a| a.len() == N)?;
    let mut o = [0.0; N];
    for (d, s) in o.iter_mut().zip(a) {
        *d = s.as_f64().filter(|x| x.is_finite())?;
    }
    Some(o)
}

fn values<const N: usize>(v: Option<&Value>, n: usize) -> Result<Option<Vec<[f64; N]>>, ()> {
    match v {
        None => Ok(None),
        Some(v) => {
            let a = v.as_array().filter(|a| a.len() == n).ok_or(())?;
            a.iter().map(vec_n::<N>).collect::<Option<Vec<_>>>().map(Some).ok_or(())
        }
    }
}

pub fn from_json(v: &Value) -> (Vec<Clip>, Rejected) {
    let mut rej = Rejected::default();
    let mut out = Vec::new();
    let Some(list) = v.get("clips").and_then(Value::as_array) else {
        rej.clips += 1;
        return (out, rej);
    };
    for c in list {
        let times: Option<Vec<f64>> = c.get("times").and_then(Value::as_array).and_then(|a| a.iter().map(|t| t.as_f64().filter(|x| x.is_finite())).collect());
        let Some(times) = times.filter(|t| t.windows(2).all(|w| w[0] <= w[1])) else {
            rej.clips += 1;
            continue;
        };
        let mut tracks = Vec::new();
        for t in c.get("tracks").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let id = t.get("bone_id").and_then(Value::as_u64).and_then(|i| u32::try_from(i).ok());
            let tr = values::<3>(t.get("translation"), times.len());
            let ro = values::<4>(t.get("rotation"), times.len());
            if let Some(o) = t.as_object() {
                rej.other_channels += o.keys().filter(|k| !matches!(k.as_str(), "bone_id" | "bone" | "translation" | "rotation")).count();
            }
            match (id, tr, ro) {
                (Some(bone_id), Ok(translation), Ok(rotation)) => tracks.push(Track {
                    bone_id,
                    bone: t.get("bone").and_then(Value::as_str).unwrap_or_default().to_string(),
                    translation,
                    rotation,
                }),
                _ => rej.tracks += 1,
            }
        }
        out.push(Clip {
            name: c.get("name").and_then(Value::as_str).unwrap_or("clip").to_string(),
            skeleton: c.get("skeleton").and_then(Value::as_u64).and_then(|s| u32::try_from(s).ok()),
            frame_time: c.get("frame_time").and_then(Value::as_f64).filter(|f| f.is_finite() && *f > 0.0),
            times,
            tracks,
        });
    }
    (out, rej)
}

/// Linear interpolation of `v` (keys at `times`) at `t`, clamped at the ends.
pub fn sample_vec(times: &[f64], v: &[[f64; 3]], t: f64) -> Option<[f64; 3]> {
    let (i, w) = segment(times, t)?;
    let a = *v.get(i)?;
    if w == 0.0 {
        return Some(a);
    }
    let b = *v.get(i + 1)?;
    Some([0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * w))
}

/// Spherical interpolation of `q` at `t`, clamped at the ends.
pub fn sample_quat(times: &[f64], q: &[[f64; 4]], t: f64) -> Option<[f64; 4]> {
    let (i, w) = segment(times, t)?;
    let a = *q.get(i)?;
    if w == 0.0 {
        return Some(a);
    }
    let b = *q.get(i + 1)?;
    Some(bw_math::quat_slerp(a, b, w))
}

/// Key index and blend weight towards the next key.
fn segment(times: &[f64], t: f64) -> Option<(usize, f64)> {
    let last = times.len().checked_sub(1)?;
    if t <= times[0] {
        return Some((0, 0.0));
    }
    if t >= times[last] {
        return Some((last, 0.0));
    }
    // First key strictly after t; t is inside (times[0], times[last]).
    let j = times.partition_point(|&k| k <= t);
    let i = j - 1;
    let span = times[j] - times[i];
    Some((i, if span > 0.0 { (t - times[i]) / span } else { 0.0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_and_rejects() {
        let c = Clip {
            name: "a".into(),
            skeleton: Some(0),
            frame_time: Some(0.5),
            times: vec![0.0, 0.5],
            tracks: vec![Track { bone_id: 3, bone: "x".into(), translation: Some(vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]), rotation: None }],
        };
        let (back, rej) = from_json(&to_json(std::slice::from_ref(&c)));
        assert_eq!(back, vec![c]);
        assert_eq!(rej, Rejected::default());

        let bad = json!({"clips": [
            {"times": [1.0, 0.0], "tracks": []},
            {"times": [0.0], "tracks": [{"bone_id": 1, "rotation": [[0, 0, 0]]}, {"bone_id": 2, "scale": [[1, 1, 1]]}]},
            7
        ]});
        let (clips, rej) = from_json(&bad);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].tracks.len(), 1);
        assert_eq!(rej, Rejected { clips: 2, tracks: 1, other_channels: 1 });
    }

    #[test]
    fn sampling_clamps_and_interpolates() {
        let t = [0.0, 1.0, 2.0];
        let v = [[0.0; 3], [2.0, 0.0, 0.0], [4.0, 0.0, 0.0]];
        assert_eq!(sample_vec(&t, &v, -1.0), Some([0.0; 3]));
        assert_eq!(sample_vec(&t, &v, 0.5), Some([1.0, 0.0, 0.0]));
        assert_eq!(sample_vec(&t, &v, 1.0), Some([2.0, 0.0, 0.0]));
        assert_eq!(sample_vec(&t, &v, 9.0), Some([4.0, 0.0, 0.0]));
        assert_eq!(sample_vec(&[], &[], 0.0), None);
    }
}
