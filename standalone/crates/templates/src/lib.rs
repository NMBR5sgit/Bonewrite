//! Data-driven rig templates, landmark fitting and the modular creature
//! builder (spec §6.2.1, §6.2.5).
//!
//! # File format (`bonewrite.template/1`, TOML)
//!
//! ```toml
//! format = "bonewrite.template/1"
//! id = "tail-demo"
//! name = "Tail demo"
//! family = "demo"
//! reference_size = 1.0            # metres the default landmarks are authored for
//! naming = "dot_upper"            # dot_upper | underscore_lower | underscore_upper | word
//!
//! [[parameters]]                  # int | float | bool | enum
//! name = "segments"
//! type = "int"
//! default = 6
//! min = 1
//! max = 32
//!
//! [[landmarks]]                   # placed by the user; `mirror` adds the reflected partner
//! name = "tail_base"
//! pos = [0.0, 0.5, 0.0]
//!
//! [[landmarks]]
//! name = "tail_tip"
//! pos = [0.0, 0.3, 1.0]
//!
//! [[modules]]
//! id = "tail"
//! kind = "tail"                   # spine neck head jaw tail leg arm wing digit tentacle ...
//! path = ["tail_base", { at = [0.0, 0.4, 0.5] }, "tail_tip"]
//! segments = "${segments}"
//! ```
//!
//! A *module* is a bone chain through its `path`: a landmark name (the
//! joint sits on the fitted landmark), an offset `[x, y, z]` from the
//! module origin (the tail of the bone it attaches to) or a free point
//! `{ at = [..] }` that follows the landmarks by inverse-distance
//! weighting (see [`fit`]). `segments` resamples the polyline into equal
//! bones. Modules attach with `attach = "module@first|last|nearest|N"`,
//! repeat with `repeat = { count, mirror, step, angle, axis, center }`
//! (the copies carry everything attached below), switch on parameters with
//! `when = "digitigrade"`, and emit `ik` / `constraints` defaults, roles,
//! tags, control shapes, weighting hints and standard-skeleton names.
//! Numbers are literals or `"${param}"`, `"${param*2}"`, `"${a-1}"`.
//!
//! Every struct rejects unknown keys; [`Template::parse`] reports
//! syntax/schema errors with line and column and rule violations with the
//! path (`modules[2].attach: ...`).
//!
//! # Generation
//!
//! [`generate`] turns a template, parameter values and landmark positions
//! into one `Cmd::Batch` built only from existing rig tools (one undo
//! step, deterministic). [`attach_module`] / [`attach_group`] drop modules
//! on any existing bone (the modular creature builder).

mod error;
pub mod fit;
mod generate;
mod library;
mod model;
mod params;
mod resolve;
mod save;
mod validate;

pub use error::{TemplateError, TemplateIssue};
pub use fit::{Fit, Frame, LandmarkPositions};
pub use generate::{AttachOptions, Generated, ModuleReport, Target, attach_group, attach_module, generate};
pub use library::{LoadError, LoadReport, builtin, load_dir};
pub use model::{
    Angle, ConstraintSpec, DisplaySpec, ExportHints, FORMAT, FreePoint, IkKind, IkSpec, IkTarget, LandmarkDecl, Module, ModuleKind, NamingConvention, ParamDecl, ParamKind, PathPoint,
    Repeat, SegSel, SideSpec, Template, Weighting,
};
pub use params::{Cond, Num, ParamValue, ParamValues};
pub use resolve::{Resolved, SIZE_RANGE};
pub use save::{SavedTemplate, USER_TEMPLATE_DIR, save_template, template_id, write_template};
pub use validate::{IMPLICIT_PARAMS, MAX_COUNT, MODULE_CONSTRAINTS};
