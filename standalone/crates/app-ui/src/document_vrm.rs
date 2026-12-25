//! VRM 1.0 meta on the [`Document`] (ADR-0054): the `vrm:VRMC_vrm` entry of
//! the scene's extension bag, edited field by field through
//! `Cmd::SetExtension`, one undo step per field. Nothing here depends on the
//! UI. Bonewrite never guesses authorship or licence terms: every value in
//! this module comes from the user (or from a VRM 1.0 file they imported).

use crate::document::Document;
use bw_core::Cmd;
use bw_ir::IrScene;
use serde_json::{Map, Value};

/// Extension-bag key of the VRM 1.0 root extension (written by the glTF
/// importer, read by the `.vrm` exporter).
pub const VRM1_KEY: &str = "vrm:VRMC_vrm";
/// Extension-bag key of a VRM 0.x import. Its licence cannot be converted.
pub const VRM0_KEY: &str = "vrm:VRM0";
/// The licence URL the panel offers as a suggestion (never filled in alone).
pub const VRM_PUBLIC_LICENSE_1_0: &str = "https://vrm.dev/licenses/1.0/";

/// The 15 humanoid bones a `.vrm` export requires. Copied from
/// `human_bones()` in `formats/gltf/src/vrm.rs` (the entries with
/// `required: true`); the test `required_bones_match_the_exporter` keeps this
/// list in step with the exporter's own check.
pub const REQUIRED_HUMANOID_BONES: [&str; 15] = [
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

/// Free-text meta fields (VRMC_vrm.meta.schema.json), in panel order.
pub const META_TEXT_FIELDS: [&str; 7] = ["name", "version", "copyrightInformation", "contactInformation", "licenseUrl", "otherLicenseUrl", "thirdPartyLicenses"];
/// String-list meta fields.
pub const META_LIST_FIELDS: [&str; 2] = ["authors", "references"];
/// The three fields without which `.vrm` export fails (`VRM_META_REQUIRED`).
pub const META_REQUIRED: [&str; 3] = ["name", "authors", "licenseUrl"];

/// A meta field with a fixed set of values and the schema's default.
pub struct MetaEnum {
    pub field: &'static str,
    pub label: &'static str,
    pub values: &'static [&'static str],
    pub default: &'static str,
}

/// A yes/no meta field; the schema default is `false` for all of them.
pub struct MetaBool {
    pub field: &'static str,
    pub label: &'static str,
}

pub const META_ENUMS: [MetaEnum; 4] = [
    MetaEnum { field: "avatarPermission", label: "Who may use the avatar", values: &["onlyAuthor", "onlySeparatelyLicensedPerson", "everyone"], default: "onlyAuthor" },
    MetaEnum { field: "commercialUsage", label: "Commercial use", values: &["personalNonProfit", "personalProfit", "corporation"], default: "personalNonProfit" },
    MetaEnum { field: "creditNotation", label: "Credit notation", values: &["required", "unnecessary"], default: "required" },
    MetaEnum { field: "modification", label: "Modification", values: &["prohibited", "allowModification", "allowModificationRedistribution"], default: "prohibited" },
];

pub const META_BOOLS: [MetaBool; 5] = [
    MetaBool { field: "allowExcessivelyViolentUsage", label: "Allow excessively violent use" },
    MetaBool { field: "allowExcessivelySexualUsage", label: "Allow excessively sexual use" },
    MetaBool { field: "allowPoliticalOrReligiousUsage", label: "Allow political or religious use" },
    MetaBool { field: "allowAntisocialOrHateUsage", label: "Allow antisocial or hateful use" },
    MetaBool { field: "allowRedistribution", label: "Allow redistribution" },
];

/// The stored VRM 1.0 meta (empty when there is none).
pub fn meta_of(scene: &IrScene) -> Map<String, Value> {
    scene.extensions.data.get(VRM1_KEY).and_then(|v| v.get("meta")).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// The stored VRM 0.x meta, when the scene came from a VRM 0.x file.
pub fn legacy_meta_of(scene: &IrScene) -> Option<Map<String, Value>> {
    scene.extensions.data.get(VRM0_KEY).and_then(|v| v.get("meta")).and_then(Value::as_object).cloned()
}

/// Whether the scene holds VRM 0.x data.
pub fn has_legacy_vrm(scene: &IrScene) -> bool {
    scene.extensions.data.contains_key(VRM0_KEY)
}

/// The required meta fields that are missing or empty, with the same test as
/// the exporter's `check_meta`: a non-empty `name` and `licenseUrl`, and
/// `authors` with at least one entry, none of them empty.
pub fn missing_meta_fields(meta: &Map<String, Value>) -> Vec<&'static str> {
    let non_empty = |k: &str| meta.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let authors_ok = meta.get("authors").and_then(Value::as_array).is_some_and(|a| !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())));
    META_REQUIRED.into_iter().filter(|f| if *f == "authors" { !authors_ok } else { !non_empty(f) }).collect()
}

/// Which humanoid bones the scene maps (`standard_map["humanoid"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanoidStatus {
    /// Required bones that no bone maps, in [`REQUIRED_HUMANOID_BONES`] order.
    pub unmapped: Vec<&'static str>,
    /// Humanoid names mapped by any bone, required or not.
    pub mapped_total: usize,
}

impl HumanoidStatus {
    pub fn required_mapped(&self) -> usize {
        REQUIRED_HUMANOID_BONES.len() - self.unmapped.len()
    }
}

pub fn humanoid_status(scene: &IrScene) -> HumanoidStatus {
    let mapped: std::collections::BTreeSet<&str> = scene.skeletons.iter().flat_map(|s| s.bones.iter()).filter_map(|b| b.standard_map.get("humanoid")).map(String::as_str).collect();
    HumanoidStatus { unmapped: REQUIRED_HUMANOID_BONES.into_iter().filter(|n| !mapped.contains(n)).collect(), mapped_total: mapped.len() }
}

/// Reject a value the exporter would reject (`VRM_META_INVALID`), and
/// fields the panel does not edit (`thumbnailImage` is kept as it is).
fn validate(field: &str, value: &Value) -> Result<(), String> {
    let strings = |v: &Value| v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())));
    let ok = if META_TEXT_FIELDS.contains(&field) {
        value.as_str().is_some_and(|s| !s.is_empty())
    } else if META_LIST_FIELDS.contains(&field) {
        strings(value)
    } else if META_BOOLS.iter().any(|b| b.field == field) {
        value.is_boolean()
    } else if let Some(e) = META_ENUMS.iter().find(|e| e.field == field) {
        value.as_str().is_some_and(|s| e.values.contains(&s))
    } else {
        return Err(format!("'{field}' is not an editable VRM 1.0 meta field"));
    };
    if ok { Ok(()) } else { Err(format!("invalid value for VRM meta field '{field}'")) }
}

impl Document {
    /// Set (`Some`) or remove (`None`) one field of the VRM 1.0 meta as one
    /// undo step. Every other part of `vrm:VRMC_vrm` (humanoid, look-at,
    /// first-person, expressions, `thumbnailImage`, unknown keys) is kept as
    /// it is. When the scene has no `vrm:VRMC_vrm` the first edit creates
    /// `{"meta": {field: value}}`. Returns false, with no undo step, when the
    /// value is already stored.
    pub fn set_vrm_meta_field(&mut self, field: &str, value: Option<Value>) -> Result<bool, String> {
        if let Some(v) = &value {
            validate(field, v)?;
        } else if !META_TEXT_FIELDS.contains(&field) && !META_LIST_FIELDS.contains(&field) && !META_BOOLS.iter().any(|b| b.field == field) && !META_ENUMS.iter().any(|e| e.field == field) {
            return Err(format!("'{field}' is not an editable VRM 1.0 meta field"));
        }
        let mut root = match self.scene.extensions.data.get(VRM1_KEY) {
            None => Map::new(),
            Some(Value::Object(o)) => o.clone(),
            Some(_) => return Err(format!("{VRM1_KEY} is not an object; it is left unchanged")),
        };
        let mut meta = match root.get("meta") {
            None => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err(format!("{VRM1_KEY}.meta is not an object; it is left unchanged")),
        };
        if meta.get(field) == value.as_ref() {
            return Ok(false);
        }
        match value {
            Some(v) => meta.insert(field.to_string(), v),
            None => meta.remove(field),
        };
        root.insert("meta".into(), Value::Object(meta));
        let cmd = Cmd::SetExtension { key: VRM1_KEY.into(), value: Some(Value::Object(root)) };
        self.group(&format!("VRM meta: {field}"), |d| d.run(cmd))?;
        Ok(true)
    }
}
