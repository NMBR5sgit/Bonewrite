//! Errors of the template crate. Every variant says *where* and *why*.

use std::fmt;

/// One problem found in a template file: a path into the document such as
/// `modules[2].ik.at` and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateIssue {
    pub path: String,
    pub message: String,
}

impl TemplateIssue {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self { path: path.into(), message: message.into() }
    }
}

impl fmt::Display for TemplateIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TemplateError {
    /// TOML syntax or schema error (unknown key, wrong type, unknown
    /// module kind ...). `message` is the parser's text, which carries the
    /// line and column.
    Parse { source: String, message: String },
    /// The file parsed but breaks the template rules.
    Invalid { source: String, issues: Vec<TemplateIssue> },
    /// A parameter value is unknown, of the wrong type or out of range.
    Param { name: String, message: String },
    /// A landmark position is unknown or not finite.
    Landmark { name: String, message: String },
    /// The generation target (skeleton / bone) is unusable.
    Target { message: String },
    /// Generating `module` failed (zero-length bone, bad attach ...).
    Module { module: String, message: String },
    /// A file or directory could not be read.
    Io { path: String, message: String },
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { source, message } => write!(f, "{source}: {}", message.trim_end()),
            Self::Invalid { source, issues } => {
                write!(f, "{source}: {} problem(s)", issues.len())?;
                for i in issues {
                    write!(f, "\n  {i}")?;
                }
                Ok(())
            }
            Self::Param { name, message } => write!(f, "parameter '{name}': {message}"),
            Self::Landmark { name, message } => write!(f, "landmark '{name}': {message}"),
            Self::Target { message } => write!(f, "target: {message}"),
            Self::Module { module, message } => write!(f, "module '{module}': {message}"),
            Self::Io { path, message } => write!(f, "{path}: {message}"),
        }
    }
}

impl std::error::Error for TemplateError {}

pub(crate) fn module_err(module: &str, message: impl Into<String>) -> TemplateError {
    TemplateError::Module { module: module.to_string(), message: message.into() }
}
