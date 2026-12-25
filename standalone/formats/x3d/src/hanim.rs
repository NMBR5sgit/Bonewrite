//! HAnim joint names → VRM 1.0 humanoid bone names (`standard_map
//! ["humanoid"]`) and sides.
//!
//! Only joints whose anatomy matches the VRM bone one to one are mapped
//! (ADR-0062 has the table and citations): HAnim 2.0 names (ISO/IEC
//! 19774-1:2019, 4.8 "Joint object names") and the HAnim 1.0 names of
//! ISO/IEC 19774:2006 Annex A that differ from them. The vertebrae between
//! `vl5` and `vc7`, `sacroiliac`, the finger carpometacarpal joints 2-5
//! and every joint without a VRM counterpart stay unmapped; VRM `chest` /
//! `upperChest` are left unassigned because no single HAnim vertebra is
//! that bone.

/// Joints that are the same on both sides, by HAnim name.
const CENTRAL: [(&str, &str); 6] =
    [("humanoid_root", "hips"), ("HumanoidRoot", "hips"), ("vl5", "spine"), ("vc7", "neck"), ("skullbase", "head"), ("temporomandibular", "jaw")];

/// Side-prefixed joints (`l_` / `r_` + name) → VRM bone without the
/// `left` / `right` prefix.
const SIDED: [(&str, &str); 42] = [
    ("eyeball_joint", "Eye"),
    ("sternoclavicular", "Shoulder"),
    ("shoulder", "UpperArm"),
    ("elbow", "LowerArm"),
    // HAnim 2.0 wrist; HAnim 1.0 `wrist`.
    ("radiocarpal", "Hand"),
    ("wrist", "Hand"),
    ("hip", "UpperLeg"),
    ("knee", "LowerLeg"),
    // HAnim 2.0 ankle; HAnim 1.0 `ankle`.
    ("talocrural", "Foot"),
    ("ankle", "Foot"),
    // HAnim 2.0 second toe base; HAnim 1.0 `metatarsal`.
    ("metatarsophalangeal_2", "Toes"),
    ("metatarsal", "Toes"),
    // HAnim 2.0 thumb.
    ("carpometacarpal_1", "ThumbMetacarpal"),
    ("metacarpophalangeal_1", "ThumbProximal"),
    ("carpal_interphalangeal_1", "ThumbDistal"),
    // HAnim 2.0 fingers 2-5.
    ("metacarpophalangeal_2", "IndexProximal"),
    ("carpal_proximal_interphalangeal_2", "IndexIntermediate"),
    ("carpal_distal_interphalangeal_2", "IndexDistal"),
    ("metacarpophalangeal_3", "MiddleProximal"),
    ("carpal_proximal_interphalangeal_3", "MiddleIntermediate"),
    ("carpal_distal_interphalangeal_3", "MiddleDistal"),
    ("metacarpophalangeal_4", "RingProximal"),
    ("carpal_proximal_interphalangeal_4", "RingIntermediate"),
    ("carpal_distal_interphalangeal_4", "RingDistal"),
    ("metacarpophalangeal_5", "LittleProximal"),
    ("carpal_proximal_interphalangeal_5", "LittleIntermediate"),
    ("carpal_distal_interphalangeal_5", "LittleDistal"),
    // HAnim 1.0 fingers.
    ("thumb1", "ThumbMetacarpal"),
    ("thumb2", "ThumbProximal"),
    ("thumb3", "ThumbDistal"),
    ("index1", "IndexProximal"),
    ("index2", "IndexIntermediate"),
    ("index3", "IndexDistal"),
    ("middle1", "MiddleProximal"),
    ("middle2", "MiddleIntermediate"),
    ("middle3", "MiddleDistal"),
    ("ring1", "RingProximal"),
    ("ring2", "RingIntermediate"),
    ("ring3", "RingDistal"),
    ("pinky1", "LittleProximal"),
    ("pinky2", "LittleIntermediate"),
    ("pinky3", "LittleDistal"),
];

/// Side of an HAnim joint: `l_` → left, `r_` → right, others centre.
pub(crate) fn side(name: &str) -> &'static str {
    if name.starts_with("l_") {
        "left"
    } else if name.starts_with("r_") {
        "right"
    } else {
        "center"
    }
}

/// VRM humanoid bone of an HAnim joint name, if the mapping is one to one.
pub(crate) fn humanoid(name: &str) -> Option<String> {
    if let Some((_, v)) = CENTRAL.iter().find(|(h, _)| *h == name) {
        return Some((*v).to_string());
    }
    let (prefix, rest) = if let Some(r) = name.strip_prefix("l_") { ("left", r) } else { ("right", name.strip_prefix("r_")?) };
    SIDED.iter().find(|(h, _)| *h == rest).map(|(_, v)| format!("{prefix}{v}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_one_to_one() {
        assert_eq!(humanoid("humanoid_root").as_deref(), Some("hips"));
        assert_eq!(humanoid("HumanoidRoot").as_deref(), Some("hips"));
        assert_eq!(humanoid("l_shoulder").as_deref(), Some("leftUpperArm"));
        assert_eq!(humanoid("r_radiocarpal").as_deref(), Some("rightHand"));
        assert_eq!(humanoid("r_wrist").as_deref(), Some("rightHand"));
        assert_eq!(humanoid("l_carpal_distal_interphalangeal_5").as_deref(), Some("leftLittleDistal"));
        assert_eq!(humanoid("r_pinky3").as_deref(), Some("rightLittleDistal"));
        assert_eq!(humanoid("l_metatarsophalangeal_2").as_deref(), Some("leftToes"));
        for unmapped in ["sacroiliac", "vl1", "vt6", "l_carpometacarpal_2", "l_metatarsophalangeal_3", "x_shoulder", "shoulder"] {
            assert_eq!(humanoid(unmapped), None, "{unmapped}");
        }
        assert_eq!((side("l_hip"), side("r_hip"), side("vl5")), ("left", "right", "center"));
        // Every mapped name is a VRM humanoid bone with the expected casing.
        for (_, v) in SIDED.iter() {
            assert!(v.chars().next().unwrap().is_ascii_uppercase());
        }
    }
}
