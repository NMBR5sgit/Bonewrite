//! Built-in templates (embedded in the binary) and user/plugin template
//! directories.

use std::path::Path;

use crate::error::TemplateError;
use crate::model::Template;

/// A template file that could not be loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadError {
    pub file: String,
    pub error: TemplateError,
}

/// Templates loaded from a directory (or the built-in set) plus one error
/// per file that failed. Nothing is skipped silently.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadReport {
    pub templates: Vec<Template>,
    pub errors: Vec<LoadError>,
}

impl LoadReport {
    pub fn find(&self, id: &str) -> Option<&Template> {
        self.templates.iter().find(|t| t.id == id)
    }

    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
    }

    fn add(&mut self, file: String, text: &str) {
        match Template::parse(text, &file) {
            Err(error) => self.errors.push(LoadError { file, error }),
            Ok(t) => {
                if self.templates.iter().any(|o| o.id == t.id) {
                    let error = TemplateError::Invalid { source: file.clone(), issues: vec![crate::error::TemplateIssue::new("id", format!("template id '{}' is already defined by another file", t.id))] };
                    self.errors.push(LoadError { file, error });
                } else {
                    self.templates.push(t);
                }
            }
        }
    }
}

macro_rules! builtin_files {
    ($($name:literal),* $(,)?) => {
        const BUILTIN: &[(&str, &str)] = &[$(($name, include_str!(concat!("../../../assets/templates/", $name)))),*];
    };
}

builtin_files!(
    "biped.toml",
    "anatomical.toml",
    "quadruped.toml",
    "bird.toml",
    "dragon.toml",
    "arachnid.toml",
    "snake.toml",
    "fish.toml",
    "tentacle.toml",
    "mech_arm.toml",
    "vehicle.toml",
    "robot.toml",
    "face.toml",
    "generic_limbs.toml",
);

/// The templates shipped with Bonewrite, in a fixed order. They are
/// embedded, so this does not depend on the working directory. A built-in
/// that failed to load (a bug the tests catch) is reported in `errors`.
pub fn builtin() -> LoadReport {
    let mut r = LoadReport::default();
    for (name, text) in BUILTIN {
        r.add(format!("builtin:{name}"), text);
    }
    r
}

/// Load every `*.toml` file of `dir` (not recursive), in file-name order.
/// Per-file problems are reported in [`LoadReport::errors`]; only an
/// unreadable directory is an `Err`.
pub fn load_dir(dir: &Path) -> Result<LoadReport, TemplateError> {
    let io = |p: &Path, e: std::io::Error| TemplateError::Io { path: p.display().to_string(), message: e.to_string() };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| io(dir, e))? {
        let path = entry.map_err(|e| io(dir, e))?.path();
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml")) && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    let mut r = LoadReport::default();
    for path in files {
        let label = path.display().to_string();
        match std::fs::read(&path) {
            Err(e) => r.errors.push(LoadError { file: label, error: io(&path, e) }),
            Ok(bytes) => match String::from_utf8(bytes) {
                Err(_) => r.errors.push(LoadError { file: label.clone(), error: TemplateError::Parse { source: label, message: "the file is not valid UTF-8".to_string() } }),
                Ok(text) => r.add(label, &text),
            },
        }
    }
    Ok(r)
}
