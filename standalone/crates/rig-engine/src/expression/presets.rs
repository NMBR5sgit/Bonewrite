//! Expression preset lists (ARKit, VRM 1.0) and the conservative mapper
//! from mesh blend-shape names to presets (spec §6.4.3).
//!
//! Sources (names are data; nothing is copied from their code):
//! * ARKit: the 52 `ARFaceAnchor.BlendShapeLocation` identifiers in
//!   Apple's ARKit documentation (eyes 14, jaw 4, mouth 23, brow 5,
//!   cheek 3, nose 2, tongue 1).
//! * VRM: the 18 preset expression names of VRM 1.0
//!   (`VRMC_vrm.expressions.preset`).

use bw_ir::{ExpressionCategory, IrExpression, IrScene, MeshId, MorphBinding};

/// The 52 ARKit blend-shape channel names, in Apple's documentation order
/// grouped by facial region.
pub const ARKIT_BLENDSHAPES: [&str; 52] = [
    "eyeBlinkLeft",
    "eyeLookDownLeft",
    "eyeLookInLeft",
    "eyeLookOutLeft",
    "eyeLookUpLeft",
    "eyeSquintLeft",
    "eyeWideLeft",
    "eyeBlinkRight",
    "eyeLookDownRight",
    "eyeLookInRight",
    "eyeLookOutRight",
    "eyeLookUpRight",
    "eyeSquintRight",
    "eyeWideRight",
    "jawForward",
    "jawLeft",
    "jawRight",
    "jawOpen",
    "mouthClose",
    "mouthFunnel",
    "mouthPucker",
    "mouthLeft",
    "mouthRight",
    "mouthSmileLeft",
    "mouthSmileRight",
    "mouthFrownLeft",
    "mouthFrownRight",
    "mouthDimpleLeft",
    "mouthDimpleRight",
    "mouthStretchLeft",
    "mouthStretchRight",
    "mouthRollLower",
    "mouthRollUpper",
    "mouthShrugLower",
    "mouthShrugUpper",
    "mouthPressLeft",
    "mouthPressRight",
    "mouthLowerDownLeft",
    "mouthLowerDownRight",
    "mouthUpperUpLeft",
    "mouthUpperUpRight",
    "browDownLeft",
    "browDownRight",
    "browInnerUp",
    "browOuterUpLeft",
    "browOuterUpRight",
    "cheekPuff",
    "cheekSquintLeft",
    "cheekSquintRight",
    "noseSneerLeft",
    "noseSneerRight",
    "tongueOut",
];

/// The 18 VRM 1.0 preset expression names.
pub const VRM_PRESETS: [&str; 18] = [
    "happy", "angry", "sad", "relaxed", "surprised", "aa", "ih", "ou", "ee", "oh", "blink", "blinkLeft", "blinkRight", "lookUp", "lookDown", "lookLeft", "lookRight", "neutral",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetSet {
    Arkit,
    Vrm,
}

impl PresetSet {
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Self::Arkit => &ARKIT_BLENDSHAPES,
            Self::Vrm => &VRM_PRESETS,
        }
    }
    /// Namespace used in `IrExpression::preset`.
    pub fn namespace(self) -> &'static str {
        match self {
            Self::Arkit => "arkit",
            Self::Vrm => "vrm",
        }
    }
}

/// VRM group of a VRM preset name (`Custom` for unknown names).
pub fn vrm_category(name: &str) -> ExpressionCategory {
    match name {
        "happy" | "angry" | "sad" | "relaxed" | "surprised" | "neutral" => ExpressionCategory::Emotion,
        "aa" | "ih" | "ou" | "ee" | "oh" => ExpressionCategory::LipSync,
        "blink" | "blinkLeft" | "blinkRight" => ExpressionCategory::Blink,
        "lookUp" | "lookDown" | "lookLeft" | "lookRight" => ExpressionCategory::LookAt,
        _ => ExpressionCategory::Custom,
    }
}

fn arkit_category(name: &str) -> ExpressionCategory {
    if name.starts_with("eyeBlink") {
        ExpressionCategory::Blink
    } else if name.starts_with("eyeLook") {
        ExpressionCategory::LookAt
    } else {
        ExpressionCategory::Custom
    }
}

/// Normalised comparison key: separator-insensitive and case-insensitive,
/// a trailing `L`/`R` token means Left/Right, and tool prefixes such as
/// `blendShape1.` or `CTRL_expressions_` are ignored.
/// `eyeBlink_L`, `EyeBlinkLeft` and `eyeblink.left` all give `eyeblinkleft`.
pub(super) fn key(raw: &str) -> String {
    let mut tokens: Vec<String> = raw.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_lowercase).collect();
    const PREFIXES: [&str; 6] = ["blendshape", "blendshape1", "blendshapes", "bs", "ctrl", "expressions"];
    while tokens.len() > 1 && PREFIXES.contains(&tokens[0].as_str()) {
        tokens.remove(0);
    }
    if tokens.len() > 1 {
        let last = tokens.len() - 1;
        match tokens[last].as_str() {
            "l" => tokens[last] = "left".into(),
            "r" => tokens[last] = "right".into(),
            _ => {}
        }
    }
    tokens.concat()
}

/// Extra accepted spellings (normalised keys) per preset, matched only when
/// no shape carries the preset's own name. Keys are unique across presets.
pub(super) fn aliases(set: PresetSet, preset: &str) -> &'static [&'static str] {
    match (set, preset) {
        (PresetSet::Vrm, "happy") => &["joy"],
        (PresetSet::Vrm, "relaxed") => &["fun"],
        (PresetSet::Vrm, "sad") => &["sorrow"],
        (PresetSet::Vrm, "surprised") => &["surprise"],
        (PresetSet::Vrm, "aa") => &["a", "mouthopen", "visemeaa", "vrcvaa", "vowela"],
        (PresetSet::Vrm, "ih") => &["i", "visemeih", "vrcvih", "voweli"],
        (PresetSet::Vrm, "ou") => &["u", "visemeou", "vrcvou", "vowelu"],
        (PresetSet::Vrm, "ee") => &["e", "visemeee", "vrcvee", "vowele"],
        (PresetSet::Vrm, "oh") => &["o", "visemeoh", "vrcvoh", "vowelo"],
        (PresetSet::Vrm, "blink") => &["eyesclosed", "eyeblink"],
        (PresetSet::Vrm, "blinkLeft") => &["eyeblinkleft", "eyeclosedleft"],
        (PresetSet::Vrm, "blinkRight") => &["eyeblinkright", "eyeclosedright"],
        _ => &[],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetKind {
    /// The shape's normalised name equals the preset's.
    Exact,
    /// Matched through an alias spelling.
    Alias,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetMatch {
    pub preset: String,
    pub mesh: MeshId,
    pub shape: String,
    pub kind: PresetKind,
}

/// A mesh with several equally good candidate shapes for one preset: none
/// of them is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousPreset {
    pub preset: String,
    pub mesh: MeshId,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetReport {
    pub set: PresetSet,
    pub matched: Vec<PresetMatch>,
    /// Presets for which no mesh has a matching shape (and that were not
    /// ambiguous anywhere).
    pub unmatched: Vec<String>,
    pub ambiguous: Vec<AmbiguousPreset>,
    /// Presets not proposed because the scene already has an expression of
    /// that name or preset.
    pub skipped_existing: Vec<String>,
}

impl PresetReport {
    /// One-line human summary.
    pub fn summary(&self) -> String {
        format!(
            "{} binding(s), {} unmatched preset(s), {} ambiguous, {} already present",
            self.matched.len(),
            self.unmatched.len(),
            self.ambiguous.len(),
            self.skipped_existing.len()
        )
    }
}

/// Propose one expression per preset of `set` that has at least one
/// unambiguous matching blend shape. Matching is per mesh: a shape whose
/// normalised name equals the preset's wins; alias spellings are used only
/// when no exact shape exists; several candidates of the same quality in one
/// mesh are reported as ambiguous and not bound. Nothing is guessed:
/// anything not matched is listed in the report.
///
/// New ids continue from the scene's next expression id. The caller applies
/// the result as `Cmd::SetExpression` commands inside one `Cmd::Batch`.
pub fn propose_expressions(scene: &IrScene, set: PresetSet) -> (Vec<IrExpression>, PresetReport) {
    let mut report = PresetReport { set, matched: Vec::new(), unmatched: Vec::new(), ambiguous: Vec::new(), skipped_existing: Vec::new() };
    let mut out: Vec<IrExpression> = Vec::new();
    let mut next_id = scene.rig.next_expression_id();
    let ns = set.namespace();
    let shape_keys: Vec<(MeshId, Vec<(String, String)>)> =
        scene.meshes.iter().filter(|m| !m.blend_shapes.is_empty()).map(|m| (m.id, m.blend_shapes.iter().map(|b| (b.name.clone(), key(&b.name))).collect())).collect();

    for &name in set.names() {
        let tag = format!("{ns}:{name}");
        if scene.rig.expressions.iter().any(|x| x.name == name || x.preset.as_deref() == Some(tag.as_str())) {
            report.skipped_existing.push(name.to_string());
            continue;
        }
        let ident = key(name);
        let alias = aliases(set, name);
        let mut x = IrExpression::new(next_id, name);
        x.preset = Some(tag);
        x.category = match set {
            PresetSet::Arkit => arkit_category(name),
            PresetSet::Vrm => vrm_category(name),
        };
        let mut was_ambiguous = false;
        for (mesh, shapes) in &shape_keys {
            let exact: Vec<&str> = shapes.iter().filter(|(_, k)| *k == ident).map(|(n, _)| n.as_str()).collect();
            let (cands, kind) = if exact.is_empty() {
                (shapes.iter().filter(|(_, k)| alias.contains(&k.as_str())).map(|(n, _)| n.as_str()).collect::<Vec<_>>(), PresetKind::Alias)
            } else {
                (exact, PresetKind::Exact)
            };
            match cands.as_slice() {
                [] => {}
                [one] => {
                    x.morphs.push(MorphBinding { mesh: *mesh, shape: (*one).to_string(), weight: 1.0 });
                    report.matched.push(PresetMatch { preset: name.to_string(), mesh: *mesh, shape: (*one).to_string(), kind });
                }
                many => {
                    was_ambiguous = true;
                    report.ambiguous.push(AmbiguousPreset { preset: name.to_string(), mesh: *mesh, candidates: many.iter().map(|s| (*s).to_string()).collect() });
                }
            }
        }
        if x.morphs.is_empty() {
            if !was_ambiguous {
                report.unmatched.push(name.to_string());
            }
            continue;
        }
        next_id += 1;
        out.push(x);
    }
    (out, report)
}
