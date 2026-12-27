//! `--fit-skeleton`, `--save-skeleton` and `--save-template` (ADR-0073).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use bw_autorig::Limits;
use bw_autorig::fit_skeleton::{FitOptions, ScaleMode, default_landmarks, fit_after};
use bw_ir::IrScene;
use serde::Deserialize;
use serde_json::{Value, json};

/// `--fit-options` JSON. Meshes are named (or given by id); landmarks are
/// world positions of joints (`bone` = head, `bone#tail` = tail).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitOptionsJson {
    #[serde(default)]
    pub meshes: Vec<MeshRef>,
    #[serde(default)]
    pub scale: Option<String>,
    #[serde(default)]
    pub landmarks: BTreeMap<String, [f64; 3]>,
    #[serde(default)]
    pub forward: Option<[f64; 3]>,
    #[serde(default)]
    pub snap_to_volume: Option<bool>,
    #[serde(default)]
    pub mirror: Option<bool>,
    #[serde(default)]
    pub bind: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum MeshRef {
    Id(u32),
    Name(String),
}

/// Parse and check `--fit-options` (everything but mesh names, which need
/// the scene).
pub fn parse_fit_options(text: &str) -> Result<FitOptionsJson, String> {
    let o: FitOptionsJson = serde_json::from_str(text).map_err(|e| format!("--fit-options: {e}"))?;
    if let Some(s) = &o.scale
        && !ScaleMode::ALL.iter().any(|(id, _)| id == s)
    {
        return Err(format!("--fit-options: scale must be uniform or per_axis, got '{s}'"));
    }
    for (n, p) in &o.landmarks {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(format!("--fit-options: landmark '{n}' is not a finite position"));
        }
    }
    if let Some(f) = o.forward
        && (!f.iter().all(|v| v.is_finite()) || f[0].hypot(f[2]) < 1e-9)
    {
        return Err("--fit-options: forward must be a finite direction with an X or Z part".into());
    }
    Ok(o)
}

fn resolve(scene: &IrScene, o: &FitOptionsJson) -> Result<FitOptions, String> {
    let mut meshes = Vec::new();
    for m in &o.meshes {
        let id = match m {
            MeshRef::Id(id) => scene.meshes.iter().find(|x| x.id == *id).map(|x| x.id),
            MeshRef::Name(n) => scene.meshes.iter().find(|x| x.name == *n).map(|x| x.id),
        };
        meshes.push(id.ok_or_else(|| {
            let names: Vec<&str> = scene.meshes.iter().map(|x| x.name.as_str()).collect();
            format!("mesh {m:?} is not in the scene (meshes: {})", names.join(", "))
        })?);
    }
    let d = FitOptions::default();
    Ok(FitOptions {
        meshes,
        scale: o.scale.as_deref().and_then(|s| ScaleMode::ALL.iter().find(|(id, _)| *id == s).map(|(_, m)| *m)).unwrap_or(d.scale),
        landmarks: o.landmarks.clone(),
        forward: o.forward,
        source_forward: None,
        snap_to_volume: o.snap_to_volume.unwrap_or(d.snap_to_volume),
        mirror: o.mirror.unwrap_or(d.mirror),
        bind: o.bind.unwrap_or(d.bind),
    })
}

/// Load `file` (`.bwskel`) into `scene` and fit it to the scene's meshes,
/// as one step. Returns the JSON record, success and the fitted skeleton.
pub fn run_fit_skeleton(
    scene: &mut IrScene,
    file: &Path,
    options: Option<&str>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    text: bool,
) -> (Value, bool, Option<(u32, Vec<String>)>) {
    let fail = |err: &mut dyn Write, msg: String| {
        let _ = writeln!(err, "error: --fit-skeleton: {msg}");
        (json!({ "ok": false, "applied": false, "file": file, "error": msg }), false, None)
    };
    let o = match options.map(parse_fit_options).transpose() {
        Ok(o) => o.unwrap_or_default(),
        Err(e) => return fail(err, e),
    };
    let mut opts = match resolve(scene, &o) {
        Ok(x) => x,
        Err(e) => return fail(err, e),
    };
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => return fail(err, format!("cannot read {}: {e}", file.display())),
    };
    let (load, load_report) = match bw_project::load_skeleton(scene, &bytes) {
        Ok(x) => x,
        Err(e) => return fail(err, format!("{}: {e}", file.display())),
    };
    let source = match bw_project::skeleton_source_bounds(&bytes) {
        Ok(b) => b.map(|b| (b.min, b.max)),
        Err(e) => return fail(err, format!("{}: {e}", file.display())),
    };
    opts.source_forward = match bw_project::skeleton_source_facing(&bytes) {
        Ok(f) => f.map(|f| f.forward),
        Err(e) => return fail(err, format!("{}: {e}", file.display())),
    };
    let fitted = match fit_after(scene, load, source, &opts, &Limits::default()) {
        Ok(f) => f,
        Err(e) => return fail(err, e.to_string()),
    };
    if let Err(e) = fitted.cmd.clone().apply(scene) {
        return fail(err, format!("the fit did not apply: {e}"));
    }
    let r = &fitted.report;
    if text {
        let s = r.scale;
        let _ = writeln!(
            out,
            "fitted skeleton '{}' from {} to {}: scale ({:.4}, {:.4}, {:.4}) {}",
            r.skeleton_name,
            file.display(),
            r.targets.join(", "),
            s[0],
            s[1],
            s[2],
            r.scale_mode.id()
        );
        let _ = writeln!(
            out,
            "    {} landmark(s) ({} mirrored), {} joint(s) projected into the mesh, {} outside, {} symmetry violation(s){}",
            r.landmarks.len(),
            r.mirrored_landmarks.len(),
            r.projected.len(),
            r.outside.len(),
            r.symmetry_violations.len(),
            if r.bound.is_empty() { String::new() } else { format!(", bound to {}", r.bound.join(", ")) }
        );
        let _ = writeln!(out, "    {}", r.facing_summary());
        for a in &r.assumptions {
            let _ = writeln!(out, "    assumption: {a}");
        }
        for w in &r.warnings {
            let _ = writeln!(out, "    warning: {w}");
        }
        let _ = write!(out, "{}", load_report.to_text());
    }
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    v["ok"] = json!(true);
    v["applied"] = json!(true);
    v["file"] = json!(file);
    v["load_report"] = serde_json::to_value(&load_report).unwrap_or(Value::Null);
    let landmarks = if opts.landmarks.is_empty() { None } else { Some(opts.landmarks.keys().cloned().collect()) };
    let sk = r.skeleton;
    let lm = landmarks.unwrap_or_else(|| scene.skeleton(sk).map(default_landmarks).unwrap_or_default());
    (v, true, Some((sk, lm)))
}

/// Save a skeleton of `scene` to `path` as `.bwskel` (with its rig data,
/// source mesh box and facing, as Studio's Save skeleton). `fitted` = the
/// skeleton `--fit-skeleton` produced; else the first skeleton.
pub fn run_save_skeleton(scene: &IrScene, path: &Path, fitted: Option<u32>, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    let fail = |err: &mut dyn Write, msg: String| {
        let _ = writeln!(err, "error: --save-skeleton: {msg}");
        (json!({ "ok": false, "path": path, "error": msg }), false)
    };
    let mut notes = Vec::new();
    let sk = match fitted {
        Some(id) => id,
        None => {
            let Some(sk) = scene.skeletons.first() else { return fail(err, "the scene has no skeleton".into()) };
            if scene.skeletons.len() > 1 {
                notes.push(format!("the scene has {} skeletons; saved the first, '{}' (--merge-skeletons joins skeletons of one rig)", scene.skeletons.len(), sk.name));
            }
            sk.id
        }
    };
    let name = scene.skeleton(sk).map(|s| s.name.clone()).unwrap_or_default();
    let bones = scene.skeleton(sk).map_or(0, |s| s.bones.len());
    let (bytes, report) = match bw_autorig::fit_skeleton::save_skeleton_bytes(scene, sk) {
        Ok(x) => x,
        Err(e) => return fail(err, e),
    };
    let facing = bw_project::skeleton_source_facing(&bytes).ok().flatten();
    let bounds = bw_project::skeleton_source_bounds(&bytes).ok().flatten().is_some();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return fail(err, format!("cannot create {}: {e}", parent.display()));
    }
    if let Err(e) = std::fs::write(path, &bytes) {
        return fail(err, format!("cannot write {}: {e}", path.display()));
    }
    let facing_text = match &facing {
        Some(f) => format!("facing ({:.2}, {:.2}, {:.2}) from its {}", f.forward[0], f.forward[1], f.forward[2], f.from),
        None => "no facing (it is detected when the file is fitted)".to_string(),
    };
    if text {
        let _ = writeln!(
            out,
            "saved skeleton '{name}' to {}: {bones} bone(s), {}, {facing_text}",
            path.display(),
            if bounds { "source mesh box stored" } else { "no source mesh box (not bound to a mesh)" }
        );
        for n in &notes {
            let _ = writeln!(out, "    {n}");
        }
        let _ = write!(out, "{}", report.to_text());
    }
    (
        json!({
            "ok": true,
            "path": path,
            "skeleton": sk,
            "name": name,
            "bones": bones,
            "source_bounds": bounds,
            "facing": facing.map(|f| json!({ "forward": f.forward, "from": f.from, "confidence": f.confidence, "evidence": f.evidence })),
            "notes": notes,
            "report": serde_json::to_value(&report).unwrap_or(Value::Null),
        }),
        true,
    )
}

/// Where `--save-template <spec>` writes: a path ending in `.toml` as
/// given, else `<user data>/templates/<id>.toml`.
pub fn template_destination(spec: &str) -> Result<(PathBuf, String), String> {
    let p = PathBuf::from(spec);
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml")) {
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok((p, bw_templates::template_id(&stem)));
    }
    if spec.contains(['/', '\\']) {
        return Err(format!("--save-template: '{spec}' is neither a template id nor a .toml file"));
    }
    let dir = bw_platform::user_data_dir().ok_or("--save-template: no user data folder; give a .toml path")?.join(bw_templates::USER_TEMPLATE_DIR);
    let id = bw_templates::template_id(spec);
    Ok((dir.join(format!("{id}.toml")), id))
}

/// Save a skeleton of `scene` as a user template. `fitted` = the skeleton
/// `--fit-skeleton` produced and its landmarks; else the first skeleton
/// with its default landmarks.
pub fn run_save_template(
    scene: &IrScene,
    spec: &str,
    fitted: Option<(u32, Vec<String>)>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    text: bool,
) -> (Value, bool) {
    let fail = |err: &mut dyn Write, msg: String| {
        let _ = writeln!(err, "error: --save-template: {msg}");
        (json!({ "ok": false, "error": msg }), false)
    };
    let (path, id) = match template_destination(spec) {
        Ok(x) => x,
        Err(e) => return fail(err, e),
    };
    let mut notes = Vec::new();
    let (sk, landmarks) = match fitted {
        Some(x) => x,
        None => {
            let Some(sk) = scene.skeletons.first() else { return fail(err, "the scene has no skeleton".into()) };
            if scene.skeletons.len() > 1 {
                notes.push(format!("the scene has {} skeletons; saved the first, '{}'", scene.skeletons.len(), sk.name));
            }
            (sk.id, default_landmarks(sk))
        }
    };
    let name = scene.skeleton(sk).map(|s| s.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.clone());
    let saved = match bw_templates::save_template(scene, sk, &id, &name, &landmarks) {
        Ok(s) => s,
        Err(e) => return fail(err, e.to_string()),
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return fail(err, format!("cannot create {}: {e}", parent.display()));
    }
    if let Err(e) = std::fs::write(&path, saved.text.as_bytes()) {
        return fail(err, format!("cannot write {}: {e}", path.display()));
    }
    notes.extend(saved.notes.iter().cloned());
    if text {
        let _ = writeln!(
            out,
            "saved template '{id}' to {}: {} module(s), {} landmark(s), round-trip error {:.3e} m",
            path.display(),
            saved.template.modules.len(),
            saved.template.landmarks.len(),
            saved.max_joint_error
        );
        for n in &notes {
            let _ = writeln!(out, "    {n}");
        }
    }
    let lm: Vec<&str> = saved.template.landmarks.iter().map(|l| l.name.as_str()).collect();
    (
        json!({ "ok": true, "path": path, "id": id, "name": name, "modules": saved.template.modules.len(), "landmarks": lm, "max_joint_error": saved.max_joint_error, "notes": notes }),
        true,
    )
}
