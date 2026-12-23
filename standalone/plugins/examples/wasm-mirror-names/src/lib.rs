//! Example Bonewrite WASM script (ABI `bonewrite-wasm/1`, ADR-0027): swap
//! left/right markers in bone names (`hand.L` ↔ `hand.R`, `L_arm` ↔
//! `R_arm`, `LeftFoot` ↔ `RightFoot`, ...) and return the renames as
//! `RenameBone` commands. The application applies them as one undo step.
//!
//! Arguments: `{"skeleton": <id>}` limits the script to one skeleton.

use bonewrite_wasm_guest::bw_core::Cmd;
use bonewrite_wasm_guest::bw_ir::IrScene;
use bonewrite_wasm_guest::serde_json::Value;
use bonewrite_wasm_guest::{PluginError, Report, WasmScriptPlugin, codes};

pub const PLUGIN_ID: &str = "com.bonewrite.example.wasm-mirror-names";

pub struct MirrorNames;

bonewrite_wasm_guest::export_plugin!(id: PLUGIN_ID, script: MirrorNames);

/// (left, right) markers, tried in order: suffixes, prefixes, then words.
const SUFFIXES: [(&str, &str); 6] = [(".L", ".R"), ("_L", "_R"), (".l", ".r"), ("_l", "_r"), ("-L", "-R"), (" L", " R")];
const PREFIXES: [(&str, &str); 4] = [("L_", "R_"), ("l_", "r_"), ("L.", "R."), ("l.", "r.")];
const WORDS: [(&str, &str); 3] = [("Left", "Right"), ("left", "right"), ("LEFT", "RIGHT")];

/// The mirrored name, or `None` when the name has no side marker.
pub fn mirror_name(name: &str) -> Option<String> {
    for (l, r) in SUFFIXES {
        if let Some(stem) = name.strip_suffix(l) {
            return Some(format!("{stem}{r}"));
        }
        if let Some(stem) = name.strip_suffix(r) {
            return Some(format!("{stem}{l}"));
        }
    }
    for (l, r) in PREFIXES {
        if let Some(rest) = name.strip_prefix(l) {
            return Some(format!("{r}{rest}"));
        }
        if let Some(rest) = name.strip_prefix(r) {
            return Some(format!("{l}{rest}"));
        }
    }
    for (l, r) in WORDS {
        if name.contains(l) {
            return Some(name.replacen(l, r, 1));
        }
        if name.contains(r) {
            return Some(name.replacen(r, l, 1));
        }
    }
    None
}

impl WasmScriptPlugin for MirrorNames {
    fn run(scene: &IrScene, args: &Value, report: &mut Report) -> Result<Vec<Cmd>, PluginError> {
        let only = match args.get("skeleton") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| PluginError::new(codes::RIG_ERR_INVALID, "MIRROR_ARGS", "'skeleton' must be a skeleton id"))?),
        };
        if let Some(id) = only.filter(|id| scene.skeleton(*id).is_none()) {
            return Err(PluginError::new(codes::RIG_ERR_NOT_FOUND, "MIRROR_SKELETON_MISSING", format!("skeleton {id} does not exist")));
        }
        let mut cmds = Vec::new();
        for sk in scene.skeletons.iter().filter(|s| only.is_none_or(|id| id == s.id)) {
            for b in &sk.bones {
                if let Some(name) = mirror_name(&b.name) {
                    cmds.push(Cmd::RenameBone { skeleton: sk.id, bone_id: b.id, name });
                }
            }
        }
        report.read("MIRROR_RENAMED", format!("{} bone name(s) mirrored", cmds.len()));
        Ok(cmds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_common_conventions() {
        assert_eq!(mirror_name("hand.L").as_deref(), Some("hand.R"));
        assert_eq!(mirror_name("arm_R").as_deref(), Some("arm_L"));
        assert_eq!(mirror_name("L_leg").as_deref(), Some("R_leg"));
        assert_eq!(mirror_name("LeftFoot").as_deref(), Some("RightFoot"));
        assert_eq!(mirror_name("spine"), None);
        assert_eq!(mirror_name("Ball"), None, "an inner 'l' is not a marker");
    }
}
