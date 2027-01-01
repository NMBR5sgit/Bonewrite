//! VRM 1.0 humanoid map of a skeleton from its names and hierarchy.
//!
//! A `.vrm` export needs `standard_map["humanoid"]` on the bones: the 15
//! required ones, every name on one bone, and each bone below its VRM parent
//! (`spine` below `hips`, `leftShoulder` below `upperChest`, ...). Name
//! aliases alone do not give that on anatomical rigs: the muscle rigs have
//! five `spine_NN` bones (all alias to `spine`) and both `shoulder_l` and
//! `clavicle_l` (both alias to `leftShoulder`, but only the shoulder is
//! above the upper arm). [`vrm_humanoid_map`] resolves those by structure;
//! [`assign_vrm_humanoid`] writes the result into the bones.

use std::collections::BTreeMap;

use bw_ir::IrSkeleton;

/// The 15 humanoid bones a `.vrm` export requires.
pub const VRM_REQUIRED_BONES: [&str; 15] = [
    "hips",
    "spine",
    "head",
    "leftUpperArm",
    "leftLowerArm",
    "leftHand",
    "rightUpperArm",
    "rightLowerArm",
    "rightHand",
    "leftUpperLeg",
    "leftLowerLeg",
    "leftFoot",
    "rightUpperLeg",
    "rightLowerLeg",
    "rightFoot",
];

/// Every VRM 1.0 humanoid bone name, body first (torso, head, legs, arms),
/// then the fingers: the names a bone's `standard_map["humanoid"]` can
/// carry.
pub const VRM_HUMANOID_BONES: [&str; 55] = [
    "hips",
    "spine",
    "chest",
    "upperChest",
    "neck",
    "head",
    "leftEye",
    "rightEye",
    "jaw",
    "leftUpperLeg",
    "leftLowerLeg",
    "leftFoot",
    "leftToes",
    "rightUpperLeg",
    "rightLowerLeg",
    "rightFoot",
    "rightToes",
    "leftShoulder",
    "leftUpperArm",
    "leftLowerArm",
    "leftHand",
    "rightShoulder",
    "rightUpperArm",
    "rightLowerArm",
    "rightHand",
    "leftThumbMetacarpal",
    "leftThumbProximal",
    "leftThumbDistal",
    "leftIndexProximal",
    "leftIndexIntermediate",
    "leftIndexDistal",
    "leftMiddleProximal",
    "leftMiddleIntermediate",
    "leftMiddleDistal",
    "leftRingProximal",
    "leftRingIntermediate",
    "leftRingDistal",
    "leftLittleProximal",
    "leftLittleIntermediate",
    "leftLittleDistal",
    "rightThumbMetacarpal",
    "rightThumbProximal",
    "rightThumbDistal",
    "rightIndexProximal",
    "rightIndexIntermediate",
    "rightIndexDistal",
    "rightMiddleProximal",
    "rightMiddleIntermediate",
    "rightMiddleDistal",
    "rightRingProximal",
    "rightRingIntermediate",
    "rightRingDistal",
    "rightLittleProximal",
    "rightLittleIntermediate",
    "rightLittleDistal",
];

/// The result of [`assign_vrm_humanoid`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HumanoidAssignment {
    /// Humanoid name -> bone name, for every bone that carries one afterwards.
    pub mapped: BTreeMap<String, String>,
    /// Bones that got a new `standard_map["humanoid"]` entry.
    pub written: usize,
    /// [`VRM_REQUIRED_BONES`] that no bone carries.
    pub missing_required: Vec<String>,
}

struct Tree {
    parent: Vec<Option<usize>>,
}

impl Tree {
    fn of(sk: &IrSkeleton) -> Tree {
        let n = sk.bones.len();
        let parent = sk.bones.iter().map(|b| usize::try_from(b.parent_index).ok().filter(|&p| p < n)).collect();
        Tree { parent }
    }
    /// `a` is a strict ancestor of `x`.
    fn above(&self, a: usize, mut x: usize) -> bool {
        for _ in 0..self.parent.len() {
            match self.parent[x] {
                Some(p) if p == a => return true,
                Some(p) => x = p,
                None => return false,
            }
        }
        false
    }
    /// Bones from `x` up to (excluding) the strict ancestor `a`, nearest to
    /// `a` first. Empty when `a` is not above `x`.
    fn between(&self, a: usize, x: usize) -> Vec<usize> {
        if !self.above(a, x) {
            return Vec::new();
        }
        let mut path = Vec::new();
        let mut c = self.parent[x];
        while let Some(p) = c {
            if p == a {
                break;
            }
            path.push(p);
            c = self.parent[p];
        }
        path.reverse();
        path
    }
    fn children(&self, i: usize) -> Vec<usize> {
        (0..self.parent.len()).filter(|&c| self.parent[c] == Some(i)).collect()
    }
}

/// `(side, finger, ordinal)` of a finger bone name: `index_01_l`, `finger2_01.L`
/// (1 = thumb .. 5 = little), `LeftHandIndex1`, `pinky.02.R`.
fn finger_of(sk: &IrSkeleton, i: usize) -> Option<(&'static str, &'static str)> {
    let (side, stem) = crate::retarget::name_key(&sk.bones[i]);
    let side = match side {
        bw_ir::BoneSide::Left => "left",
        bw_ir::BoneSide::Right => "right",
        _ => return None,
    };
    let stem = stem.strip_prefix("hand").unwrap_or(&stem);
    for (k, f) in [("thumb", "Thumb"), ("index", "Index"), ("middle", "Middle"), ("ring", "Ring"), ("little", "Little"), ("pinky", "Little"), ("finger1", "Thumb"), ("finger2", "Index"), ("finger3", "Middle"), ("finger4", "Ring"), ("finger5", "Little")] {
        if let Some(rest) = stem.strip_prefix(k)
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            return Some((side, f));
        }
    }
    None
}

/// Humanoid name -> bone index for `sk`, satisfying the VRM 1.0 rules:
/// unique names and bones, each mapped bone below its nearest mapped VRM
/// parent. Explicit `standard_map["humanoid"]` entries are kept as they are;
/// the rest come from name aliases resolved by hierarchy:
/// - hips: the alias, else the bone both thighs hang from;
/// - legs, arms: each joint below the previous one (an alias that is not on
///   the chain, e.g. a clavicle beside the shoulder, is passed over);
/// - spine / chest / upperChest: the bones between hips and the neck, cut
///   at the bone the arms branch from, spread first / middle / last;
/// - neck: the alias between that branch and the head;
/// - fingers: each named finger chain under the hand, by depth;
/// - eyes, jaw: aliases below the head.
pub fn vrm_humanoid_map(sk: &IrSkeleton) -> BTreeMap<String, usize> {
    let t = Tree::of(sk);
    let n = sk.bones.len();
    let mut map: BTreeMap<String, usize> = BTreeMap::new();
    let mut taken = vec![false; n];
    for (i, b) in sk.bones.iter().enumerate() {
        if let Some(h) = crate::retarget::humanoid_explicit(b)
            && !map.contains_key(h)
        {
            map.insert(h.to_string(), i);
            taken[i] = true;
        }
    }
    let mut cands: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if crate::retarget::humanoid_explicit(b).is_none()
            && let Some(h) = crate::transplant::humanoid_of(b)
        {
            cands.entry(h).or_default().push(i);
        }
    }
    // Pick `name`: the first free candidate below `under` (and above every
    // bone of `over`), nearest to `under`.
    let pick = |map: &mut BTreeMap<String, usize>, taken: &mut Vec<bool>, name: &str, under: Option<usize>, over: &[usize]| -> Option<usize> {
        if let Some(&i) = map.get(name) {
            return Some(i);
        }
        let mut c: Vec<usize> = cands
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&i| !taken[i])
            .filter(|&i| under.is_none_or(|u| t.above(u, i)))
            .filter(|&i| over.iter().all(|&o| t.above(i, o)))
            .collect();
        c.sort_by_key(|&i| under.map_or(0, |u| t.between(u, i).len()));
        let i = *c.first()?;
        map.insert(name.to_string(), i);
        taken[i] = true;
        Some(i)
    };

    // Limbs first from the hand / foot up, so a chain is the one that ends
    // in the hand (her muscle rig: clavicle_l is a leftShoulder alias too,
    // but only shoulder_l is above upper_arm_l).
    let limb = |map: &mut BTreeMap<String, usize>, taken: &mut Vec<bool>, names: &[&str]| {
        // names: root-to-tip, e.g. [UpperArm, LowerArm, Hand]
        let tip = names.len() - 1;
        let Some(end) = pick(map, taken, names[tip], None, &[]) else { return };
        let mut below = end;
        for k in (0..tip).rev() {
            match pick(map, taken, names[k], None, &[below]) {
                Some(i) => below = i,
                None => return,
            }
        }
    };
    for s in ["left", "right"] {
        limb(&mut map, &mut taken, &[&format!("{s}UpperArm"), &format!("{s}LowerArm"), &format!("{s}Hand")]);
        limb(&mut map, &mut taken, &[&format!("{s}UpperLeg"), &format!("{s}LowerLeg"), &format!("{s}Foot")]);
    }
    let (lt, rt) = (map.get("leftUpperLeg").copied(), map.get("rightUpperLeg").copied());
    let (la, ra) = (map.get("leftUpperArm").copied(), map.get("rightUpperArm").copied());
    let legs: Vec<usize> = [lt, rt].into_iter().flatten().collect();
    // Hips: above both thighs; else the thighs' common parent.
    let hips = pick(&mut map, &mut taken, "hips", None, &legs).or_else(|| match (lt, rt) {
        (Some(l), Some(r)) => {
            let p = t.parent[l]?;
            (t.parent[r] == Some(p) && !taken[p]).then(|| {
                map.insert("hips".into(), p);
                taken[p] = true;
                p
            })
        }
        _ => None,
    });
    let Some(hips) = hips else { return map };
    // Legs must hang below the hips, arms and head too.
    for k in ["leftUpperLeg", "rightUpperLeg", "leftUpperArm", "rightUpperArm"] {
        if map.get(k).is_some_and(|&i| !t.above(hips, i)) {
            drop_chain(&mut map, &mut taken, k);
        }
    }
    let head = pick(&mut map, &mut taken, "head", Some(hips), &[]);
    // The bone the arms branch from: the deepest bone above both upper arms.
    let arms: Vec<usize> = [la, ra].into_iter().flatten().filter(|&a| t.above(hips, a)).collect();
    let branch = head.and_then(|h| {
        let path = t.between(hips, h);
        let mut b = None;
        for &p in &path {
            if !arms.is_empty() && arms.iter().all(|&a| t.above(p, a)) {
                b = Some(p);
            }
        }
        b.or(path.last().copied())
    });
    if let (Some(h), Some(br)) = (head, branch) {
        // Neck: an alias between the branch and the head, else the bone just
        // below the head if the head is two or more bones past the branch.
        let between = t.between(br, h);
        let neck = map.get("neck").copied().or_else(|| {
            let c: Vec<usize> = cands.get("neck").into_iter().flatten().copied().filter(|&i| !taken[i] && between.contains(&i)).collect();
            c.first().copied().or_else(|| between.first().copied())
        });
        if let Some(nk) = neck
            && !map.contains_key("neck")
        {
            map.insert("neck".into(), nk);
            taken[nk] = true;
        }
        let mut torso = t.between(hips, br);
        torso.push(br);
        let free: Vec<usize> = torso.into_iter().filter(|&i| !taken[i]).collect();
        let slots: &[&str] = match free.len() {
            0 => &[],
            1 => &["spine"],
            2 => &["spine", "chest"],
            _ => &["spine", "chest", "upperChest"],
        };
        let at = |k: usize| -> usize {
            match (slots.len(), k) {
                (3, 1) => free[free.len() / 2],
                (_, 0) => free[0],
                _ => free[free.len() - 1],
            }
        };
        for (k, s) in slots.iter().enumerate() {
            if !map.contains_key(*s) {
                let i = at(k);
                map.insert((*s).to_string(), i);
                taken[i] = true;
            }
        }
        // Shoulders: between the branch and the upper arm.
        for s in ["left", "right"] {
            if let Some(&ua) = map.get(&format!("{s}UpperArm")) {
                pick(&mut map, &mut taken, &format!("{s}Shoulder"), Some(br), &[ua]);
            }
        }
        // Eyes and jaw below the head.
        for k in ["leftEye", "rightEye", "jaw"] {
            pick(&mut map, &mut taken, k, Some(h), &[]);
        }
    }
    for s in ["left", "right"] {
        if let Some(&ft) = map.get(&format!("{s}Foot")) {
            pick(&mut map, &mut taken, &format!("{s}Toes"), Some(ft), &[]);
        }
    }

    // Fingers: each named chain under the hand.
    for s in ["left", "right"] {
        let Some(&hand) = map.get(&format!("{s}Hand")) else { continue };
        for c in t.children(hand) {
            let Some((side, f)) = finger_of(sk, c) else { continue };
            if side != s {
                continue;
            }
            let names: [&str; 3] = if f == "Thumb" { ["Metacarpal", "Proximal", "Distal"] } else { ["Proximal", "Intermediate", "Distal"] };
            let mut cur = Some(c);
            for seg in names {
                let Some(i) = cur else { break };
                let key = format!("{s}{f}{seg}");
                if map.contains_key(&key) || taken[i] {
                    break;
                }
                map.insert(key, i);
                taken[i] = true;
                cur = t.children(i).into_iter().find(|&k| finger_of(sk, k) == Some((side, f)));
            }
        }
    }
    map
}

fn drop_chain(map: &mut BTreeMap<String, usize>, taken: &mut [bool], upper: &str) {
    let (side, part) = if let Some(r) = upper.strip_prefix("left") { ("left", r) } else { ("right", upper.strip_prefix("right").unwrap_or(upper)) };
    let chain: &[&str] = if part == "UpperArm" { &["UpperArm", "LowerArm", "Hand"] } else { &["UpperLeg", "LowerLeg", "Foot"] };
    for c in chain {
        if let Some(i) = map.remove(&format!("{side}{c}")) {
            taken[i] = false;
        }
    }
}

/// Write [`vrm_humanoid_map`] into the bones' `standard_map["humanoid"]`
/// (bones that already have one keep it).
pub fn assign_vrm_humanoid(sk: &mut IrSkeleton) -> HumanoidAssignment {
    let map = vrm_humanoid_map(sk);
    let mut written = 0;
    for (h, &i) in &map {
        let b = &mut sk.bones[i];
        if crate::retarget::humanoid_explicit(b).is_none() {
            b.standard_map.insert("humanoid".into(), h.clone());
            written += 1;
        }
    }
    let mapped: BTreeMap<String, String> = map.iter().map(|(h, &i)| (h.clone(), sk.bones[i].name.clone())).collect();
    let missing_required = VRM_REQUIRED_BONES.iter().filter(|r| !mapped.contains_key(**r)).map(|r| r.to_string()).collect();
    HumanoidAssignment { mapped, written, missing_required }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::IrBone;

    fn rig(spec: &[(&str, &str)]) -> IrSkeleton {
        let mut bones: Vec<IrBone> = Vec::new();
        for (i, (name, parent)) in spec.iter().enumerate() {
            let p = if parent.is_empty() { -1 } else { spec.iter().position(|(n, _)| n == parent).unwrap_or_else(|| panic!("{parent}")) as i32 };
            assert!(p < i as i32, "parents first: {name}");
            let trs = bw_math::Trs { t: [0.0, 0.1, 0.0], r: bw_math::QUAT_IDENTITY, s: [1.0; 3] };
            bones.push(IrBone {
                id: i as u32,
                parent_index: p,
                name: (*name).into(),
                rest_local: trs,
                bind_local: trs,
                length: 0.1,
                roll: 0.0,
                role: Default::default(),
                side: Default::default(),
                deform: true,
                semantic_tags: Vec::new(),
                limits: None,
                symmetry_partner: None,
                standard_map: Default::default(),
                display: Default::default(),
                envelope: None,
                extensions: Default::default(),
            });
        }
        let mut sk = IrSkeleton { id: 0, name: "t".into(), bones, root_count: 0 };
        sk.recount_roots();
        sk
    }

    /// The VRM 1.0 parent of each humanoid bone (VRMC_vrm humanoid spec).
    fn vrm_parent(h: &str) -> Option<String> {
        let (side, rest) = if let Some(r) = h.strip_prefix("left") { ("left", r) } else if let Some(r) = h.strip_prefix("right") { ("right", r) } else { ("", h) };
        let p = match rest {
            "hips" => return None,
            "spine" => "hips",
            "chest" => "spine",
            "upperChest" => "chest",
            "neck" => "upperChest",
            "head" => "neck",
            "jaw" | "Eye" => "head",
            "UpperLeg" => "hips",
            "LowerLeg" => "UpperLeg",
            "Foot" => "LowerLeg",
            "Toes" => "Foot",
            "Shoulder" => "upperChest",
            "UpperArm" => "Shoulder",
            "LowerArm" => "UpperArm",
            "Hand" => "LowerArm",
            "ThumbMetacarpal" => "Hand",
            "ThumbProximal" => "ThumbMetacarpal",
            "ThumbDistal" => "ThumbProximal",
            f if f.ends_with("Proximal") => "Hand",
            f if f.ends_with("Intermediate") => return Some(format!("{side}{}Proximal", &f[..f.len() - 12])),
            f if f.ends_with("Distal") => return Some(format!("{side}{}Intermediate", &f[..f.len() - 6])),
            other => panic!("not a VRM humanoid bone: {h} ({other})"),
        };
        let unsided = ["hips", "spine", "chest", "upperChest", "neck", "head"];
        Some(if unsided.contains(&p) { p.to_string() } else { format!("{side}{p}") })
    }

    #[test]
    fn the_name_list_is_the_vrm_set_each_name_once_with_a_vrm_parent() {
        let mut seen = std::collections::BTreeSet::new();
        for h in VRM_HUMANOID_BONES {
            assert!(seen.insert(h), "{h} twice");
            // Panics on a name outside VRM 1.0; every parent is in the list.
            if let Some(p) = vrm_parent(h) {
                assert!(VRM_HUMANOID_BONES.contains(&p.as_str()), "{h}'s parent {p} is missing");
            }
        }
        for r in VRM_REQUIRED_BONES {
            assert!(seen.contains(r), "required {r} missing");
        }
    }

    /// The exporter's rules, checked independently: one bone per name, one
    /// name per bone, each bone below its nearest mapped VRM parent.
    fn assert_vrm_valid(sk: &IrSkeleton, map: &BTreeMap<String, usize>) {
        let t = Tree::of(sk);
        let mut seen = BTreeMap::new();
        for (h, &i) in map {
            assert!(seen.insert(i, h.clone()).is_none(), "bone {} carries {h} and {}", sk.bones[i].name, seen[&i]);
            let mut p = vrm_parent(h);
            while let Some(q) = p {
                if let Some(&qi) = map.get(&q) {
                    assert!(t.above(qi, i), "{h} ({}) must be below {q} ({})", sk.bones[i].name, sk.bones[qi].name);
                    break;
                }
                p = vrm_parent(&q);
            }
        }
    }

    fn named(sk: &IrSkeleton, map: &BTreeMap<String, usize>) -> BTreeMap<String, String> {
        map.iter().map(|(h, &i)| (h.clone(), sk.bones[i].name.clone())).collect()
    }

    /// The human-muscle-rig hierarchy (left side and spine in full, the
    /// right arm without fingers), with its traps: five `spine_NN`, two
    /// `neck_NN`, a clavicle beside the shoulder chain, ease and muscle
    /// bones beside every joint.
    fn muscle_rig() -> IrSkeleton {
        let mut spec: Vec<(&str, &str)> = vec![
            ("root", ""),
            ("pelvis", "root"),
            ("spine_01", "pelvis"),
            ("thigh_l", "pelvis"),
            ("thigh_ease1_l", "pelvis"),
            ("thigh_r", "pelvis"),
            ("spine_02", "spine_01"),
            ("shin_l", "thigh_l"),
            ("shin_ease1_l", "thigh_l"),
            ("shin_r", "thigh_r"),
            ("spine_03", "spine_02"),
            ("foot_l", "shin_l"),
            ("foot_r", "shin_r"),
            ("spine_04", "spine_03"),
            ("toes_l", "foot_l"),
            ("toes_r", "foot_r"),
            ("spine_05", "spine_04"),
            ("neck_01", "spine_05"),
            ("girdle_l", "spine_05"),
            ("girdle_r", "spine_05"),
            ("neck_02", "neck_01"),
            ("shoulder_l", "girdle_l"),
            ("shoulder_r", "girdle_r"),
            ("head", "neck_02"),
            ("acromion_l", "shoulder_l"),
            ("acromion_r", "shoulder_r"),
            ("clavicle_l", "shoulder_l"),
            ("clavicle_r", "shoulder_r"),
            ("scapula_l", "acromion_l"),
            ("scapula_r", "acromion_r"),
            ("upper_arm_l", "scapula_l"),
            ("upper_arm_ease1_l", "scapula_l"),
            ("upper_arm_r", "scapula_r"),
            ("forearm_l", "upper_arm_l"),
            ("biceps_arm_l", "upper_arm_l"),
            ("forearm_r", "upper_arm_r"),
            ("radius_l", "forearm_l"),
            ("radius_ease1_l", "forearm_l"),
            ("radius_r", "forearm_r"),
            ("hand_l", "radius_l"),
            ("hand_r", "radius_r"),
        ];
        let fingers = [
            ("thumb_01_l", "hand_l"),
            ("thumb_02_l", "thumb_01_l"),
            ("thumb_03_l", "thumb_02_l"),
            ("index_01_l", "hand_l"),
            ("index_02_l", "index_01_l"),
            ("index_03_l", "index_02_l"),
            ("little_01_l", "hand_l"),
            ("little_02_l", "little_01_l"),
            ("little_03_l", "little_02_l"),
        ];
        spec.extend(fingers);
        rig(&spec)
    }

    #[test]
    fn muscle_rig_maps_every_vrm_bone_in_the_vrm_order() {
        let sk = muscle_rig();
        let map = vrm_humanoid_map(&sk);
        assert_vrm_valid(&sk, &map);
        let want: BTreeMap<String, String> = [
            ("hips", "pelvis"),
            ("spine", "spine_01"),
            ("chest", "spine_03"),
            ("upperChest", "spine_05"),
            ("neck", "neck_01"),
            ("head", "head"),
            ("leftShoulder", "shoulder_l"),
            ("rightShoulder", "shoulder_r"),
            ("leftUpperArm", "upper_arm_l"),
            ("leftLowerArm", "forearm_l"),
            ("leftHand", "hand_l"),
            ("rightUpperArm", "upper_arm_r"),
            ("rightLowerArm", "forearm_r"),
            ("rightHand", "hand_r"),
            ("leftUpperLeg", "thigh_l"),
            ("leftLowerLeg", "shin_l"),
            ("leftFoot", "foot_l"),
            ("leftToes", "toes_l"),
            ("rightUpperLeg", "thigh_r"),
            ("rightLowerLeg", "shin_r"),
            ("rightFoot", "foot_r"),
            ("rightToes", "toes_r"),
            ("leftThumbMetacarpal", "thumb_01_l"),
            ("leftThumbProximal", "thumb_02_l"),
            ("leftThumbDistal", "thumb_03_l"),
            ("leftIndexProximal", "index_01_l"),
            ("leftIndexIntermediate", "index_02_l"),
            ("leftIndexDistal", "index_03_l"),
            ("leftLittleProximal", "little_01_l"),
            ("leftLittleIntermediate", "little_02_l"),
            ("leftLittleDistal", "little_03_l"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(named(&sk, &map), want);
    }

    #[test]
    fn assign_writes_the_map_and_reports_it() {
        let mut sk = muscle_rig();
        let a = assign_vrm_humanoid(&mut sk);
        assert!(a.missing_required.is_empty(), "{:?}", a.missing_required);
        assert_eq!(a.written, a.mapped.len());
        assert_eq!(a.written, 31);
        let get = |n: &str| sk.bones.iter().find(|b| b.name == n).unwrap().standard_map.get("humanoid").cloned();
        assert_eq!(get("spine_03").as_deref(), Some("chest"));
        assert_eq!(get("shoulder_l").as_deref(), Some("leftShoulder"));
        assert_eq!(get("clavicle_l"), None, "the clavicle beside the chain stays unmapped");
        assert_eq!(get("upper_arm_ease1_l"), None);
        assert_eq!(get("neck_02"), None);
        // Idempotent: a second pass keeps every name and writes nothing.
        let again = assign_vrm_humanoid(&mut sk);
        assert_eq!(again.written, 0);
        assert_eq!(again.mapped, a.mapped);
    }

    #[test]
    fn explicit_names_are_kept_and_not_duplicated() {
        let mut sk = muscle_rig();
        let i = sk.bones.iter().position(|b| b.name == "spine_02").unwrap();
        sk.bones[i].standard_map.insert("humanoid".into(), "chest".into());
        let map = vrm_humanoid_map(&sk);
        assert_vrm_valid(&sk, &map);
        let named = named(&sk, &map);
        assert_eq!(named["chest"], "spine_02");
        assert_eq!(named["spine"], "spine_01");
        assert_eq!(named["upperChest"], "spine_05", "{named:?}");
    }

    #[test]
    fn mixamo_names_map_directly() {
        let sk = rig(&[
            ("mixamorig:Hips", ""),
            ("mixamorig:Spine", "mixamorig:Hips"),
            ("mixamorig:Spine1", "mixamorig:Spine"),
            ("mixamorig:Spine2", "mixamorig:Spine1"),
            ("mixamorig:Neck", "mixamorig:Spine2"),
            ("mixamorig:Head", "mixamorig:Neck"),
            ("mixamorig:LeftShoulder", "mixamorig:Spine2"),
            ("mixamorig:LeftArm", "mixamorig:LeftShoulder"),
            ("mixamorig:LeftForeArm", "mixamorig:LeftArm"),
            ("mixamorig:LeftHand", "mixamorig:LeftForeArm"),
            ("mixamorig:LeftHandIndex1", "mixamorig:LeftHand"),
            ("mixamorig:LeftHandIndex2", "mixamorig:LeftHandIndex1"),
            ("mixamorig:RightShoulder", "mixamorig:Spine2"),
            ("mixamorig:RightArm", "mixamorig:RightShoulder"),
            ("mixamorig:RightForeArm", "mixamorig:RightArm"),
            ("mixamorig:RightHand", "mixamorig:RightForeArm"),
            ("mixamorig:LeftUpLeg", "mixamorig:Hips"),
            ("mixamorig:LeftLeg", "mixamorig:LeftUpLeg"),
            ("mixamorig:LeftFoot", "mixamorig:LeftLeg"),
            ("mixamorig:LeftToeBase", "mixamorig:LeftFoot"),
            ("mixamorig:RightUpLeg", "mixamorig:Hips"),
            ("mixamorig:RightLeg", "mixamorig:RightUpLeg"),
            ("mixamorig:RightFoot", "mixamorig:RightLeg"),
        ]);
        let map = vrm_humanoid_map(&sk);
        assert_vrm_valid(&sk, &map);
        let n = named(&sk, &map);
        for (h, b) in [
            ("hips", "Hips"),
            ("spine", "Spine"),
            ("chest", "Spine1"),
            ("upperChest", "Spine2"),
            ("neck", "Neck"),
            ("head", "Head"),
            ("leftShoulder", "LeftShoulder"),
            ("leftUpperArm", "LeftArm"),
            ("leftLowerArm", "LeftForeArm"),
            ("leftHand", "LeftHand"),
            ("leftIndexProximal", "LeftHandIndex1"),
            ("leftIndexIntermediate", "LeftHandIndex2"),
            ("leftUpperLeg", "LeftUpLeg"),
            ("leftLowerLeg", "LeftLeg"),
            ("leftFoot", "LeftFoot"),
            ("leftToes", "LeftToeBase"),
            ("rightFoot", "RightFoot"),
        ] {
            assert_eq!(n.get(h).map(String::as_str), Some(format!("mixamorig:{b}").as_str()), "{h}: {n:?}");
        }
        assert_eq!(n.len(), sk.bones.len(), "every Mixamo bone here is a humanoid bone: {n:?}");
    }

    #[test]
    fn short_spines_fill_spine_then_chest() {
        let base = |spines: &[&'static str]| {
            let mut spec: Vec<(&str, &str)> = vec![("pelvis", "")];
            let mut last = "pelvis";
            for s in spines {
                spec.push((s, last));
                last = s;
            }
            spec.extend([("neck", last), ("head", "neck"), ("upperarm_l", last), ("forearm_l", "upperarm_l"), ("hand_l", "forearm_l")]);
            spec.extend([("upperarm_r", last), ("forearm_r", "upperarm_r"), ("hand_r", "forearm_r")]);
            spec.extend([("thigh_l", "pelvis"), ("shin_l", "thigh_l"), ("foot_l", "shin_l"), ("thigh_r", "pelvis"), ("shin_r", "thigh_r"), ("foot_r", "shin_r")]);
            rig(&spec)
        };
        let sk = base(&["spine_a"]);
        let m = vrm_humanoid_map(&sk);
        assert_vrm_valid(&sk, &m);
        let n = named(&sk, &m);
        assert_eq!(n["spine"], "spine_a");
        assert!(!n.contains_key("chest") && !n.contains_key("upperChest"));
        let sk = base(&["s1", "s2"]);
        let m = vrm_humanoid_map(&sk);
        assert_vrm_valid(&sk, &m);
        let n = named(&sk, &m);
        assert_eq!((n["spine"].as_str(), n["chest"].as_str()), ("s1", "s2"));
        assert!(VRM_REQUIRED_BONES.iter().all(|r| n.contains_key(*r)), "{n:?}");
    }

    #[test]
    fn head_rooted_rig_maps_only_what_the_vrm_order_allows() {
        // Her run-14 auto-rig: rooted at the neck (C1), the legs hang from L5
        // at the bottom of the spine, so no bone can be hips above the head.
        let sk = rig(&[
            ("C1", ""),
            ("head_01", "C1"),
            ("T1", "C1"),
            ("clavicle.L", "T1"),
            ("upperarm.L", "clavicle.L"),
            ("forearm.L", "upperarm.L"),
            ("hand.L", "forearm.L"),
            ("L5", "T1"),
            ("thigh.L", "L5"),
            ("shin.L", "thigh.L"),
            ("foot.L", "shin.L"),
            ("thigh.R", "L5"),
            ("shin.R", "thigh.R"),
            ("foot.R", "shin.R"),
        ]);
        let mut sk2 = sk.clone();
        let a = assign_vrm_humanoid(&mut sk2);
        assert_vrm_valid(&sk, &vrm_humanoid_map(&sk));
        assert_eq!(a.mapped.get("hips").map(String::as_str), Some("L5"));
        for m in ["head", "spine", "leftUpperArm", "rightUpperArm"] {
            assert!(a.missing_required.contains(&m.to_string()), "{m} must be reported missing: {a:?}");
            assert!(!a.mapped.contains_key(m));
        }
        assert_eq!(a.mapped.get("leftFoot").map(String::as_str), Some("foot.L"));
    }

    #[test]
    fn empty_and_unnamed_skeletons_map_nothing() {
        let sk = IrSkeleton { id: 0, name: "e".into(), bones: Vec::new(), root_count: 0 };
        assert!(vrm_humanoid_map(&sk).is_empty());
        let sk = rig(&[("a", ""), ("b", "a"), ("c", "b")]);
        let mut sk2 = sk.clone();
        let a = assign_vrm_humanoid(&mut sk2);
        assert!(a.mapped.is_empty() && a.written == 0);
        assert_eq!(a.missing_required.len(), 15);
    }
}
