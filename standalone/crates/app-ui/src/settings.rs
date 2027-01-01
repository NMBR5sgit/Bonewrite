//! Studio preferences (spec §6.6.6, §13 accessibility; ADR-0037): theme,
//! heatmap palette, UI scale and reduced motion. No UI code: this is the
//! model, its validation and its JSON persistence. How the settings reach
//! egui lives in [`crate::theme`], the window in `settings_window.rs`.
//!
//! The file is `<user data dir>/settings.json` (`BONEWRITE_DATA_DIR` applies,
//! see `bw_platform::user_data_dir`). Loading never fails: a missing file
//! gives the defaults silently, anything else that is not understood gives
//! the defaults (or the understood part) plus a note for the status bar.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// File name inside the user data directory.
pub const SETTINGS_FILE: &str = "settings.json";
/// Schema version written to the file.
pub const SETTINGS_VERSION: u32 = 1;
/// UI scale limits (egui zoom factor).
pub const MIN_UI_SCALE: f32 = 0.75;
pub const MAX_UI_SCALE: f32 = 2.0;

/// Window/widget colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Dark,
    Light,
    /// Black/white with yellow focus and thick strokes (WCAG AAA contrast).
    HighContrast,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Dark, Theme::Light, Theme::HighContrast];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Dark => "Dark",
            Theme::Light => "Light",
            Theme::HighContrast => "High contrast",
        }
    }
}

/// Colour ramp of the weight heatmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HeatPalette {
    /// Blue → cyan → green → yellow → red.
    #[default]
    Classic,
    /// Perceptually uniform, monotonic in luminance and safe for the common
    /// colour-vision deficiencies (a viridis ramp).
    ColorblindSafe,
}

impl HeatPalette {
    pub const ALL: [HeatPalette; 2] = [HeatPalette::Classic, HeatPalette::ColorblindSafe];

    pub fn label(self) -> &'static str {
        match self {
            HeatPalette::Classic => "Classic (blue to red)",
            HeatPalette::ColorblindSafe => "Colour-blind safe (viridis)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub theme: Theme,
    pub palette: HeatPalette,
    /// egui zoom factor, `MIN_UI_SCALE..=MAX_UI_SCALE`.
    pub ui_scale: f32,
    /// No UI animations (egui `animation_time` 0).
    pub reduce_motion: bool,
    /// Viewport display option "Textures" (ADR-0050): sample material
    /// textures. Off shows the material colours alone.
    pub show_textures: bool,
    /// Open the help window at Getting started when the Studio starts
    /// (ADR-0052). On until the user unticks "Show at startup".
    pub show_getting_started: bool,
    /// After importing a model that sits clearly off the grid, offer to
    /// place it on the grid (ADR-0067). Never moves anything by itself.
    pub offer_place_on_grid: bool,
    /// Gizmo snap increments, used while Ctrl is held and by the keyboard
    /// nudge (ADR-0074): world distance, degrees and scale factor.
    pub gizmo_snap_distance: f32,
    pub gizmo_snap_degrees: f32,
    pub gizmo_snap_scale: f32,
    /// The motion library folder the user chose (ADR-0084 amendment 1);
    /// `None`: `<user data>/motions`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion_library: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            palette: HeatPalette::Classic,
            ui_scale: 1.0,
            reduce_motion: false,
            show_textures: true,
            show_getting_started: true,
            offer_place_on_grid: true,
            gizmo_snap_distance: 0.1,
            gizmo_snap_degrees: 15.0,
            gizmo_snap_scale: 0.1,
            motion_library: None,
        }
    }
}

/// Gizmo snap increments must be finite and in this range.
pub const GIZMO_STEP_RANGE: std::ops::RangeInclusive<f32> = 0.0001..=1000.0;

/// The result of reading settings: always usable, plus what to tell the user.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub settings: Settings,
    /// One line per problem (unknown keys, invalid values, clamped scale).
    pub notes: Vec<String>,
}

/// Clamp a scale into range; non-finite values become 1.0.
pub fn clamp_scale(s: f32) -> f32 {
    if s.is_finite() { s.clamp(MIN_UI_SCALE, MAX_UI_SCALE) } else { 1.0 }
}

const KNOWN: [&str; 12] = [
    "version",
    "theme",
    "palette",
    "ui_scale",
    "reduce_motion",
    "show_textures",
    "show_getting_started",
    "offer_place_on_grid",
    "gizmo_snap_distance",
    "gizmo_snap_degrees",
    "gizmo_snap_scale",
    "motion_library",
];

impl Settings {
    /// Parse the file text. Each field is read on its own so one bad value
    /// does not discard the others; everything not used is reported.
    pub fn parse(text: &str) -> Loaded {
        let mut s = Settings::default();
        let mut notes = Vec::new();
        let obj: Map<String, Value> = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(o)) => o,
            Ok(_) => return Loaded { settings: s, notes: vec!["settings file is not a JSON object; using the defaults".into()] },
            Err(e) => return Loaded { settings: s, notes: vec![format!("settings file is not valid JSON ({e}); using the defaults")] },
        };
        if let Some(v) = obj.get("version") {
            match v.as_u64() {
                Some(n) if n > u64::from(SETTINGS_VERSION) => notes.push(format!("settings file version {n} is newer than this build ({SETTINGS_VERSION}); reading what is understood")),
                Some(_) => {}
                None => notes.push(format!("settings: invalid version {v}")),
            }
        }
        if let Some(v) = obj.get("theme") {
            match serde_json::from_value::<Theme>(v.clone()) {
                Ok(t) => s.theme = t,
                Err(_) => notes.push(format!("settings: unknown theme {v}; using {}", s.theme.label())),
            }
        }
        if let Some(v) = obj.get("palette") {
            match serde_json::from_value::<HeatPalette>(v.clone()) {
                Ok(p) => s.palette = p,
                Err(_) => notes.push(format!("settings: unknown palette {v}; using {}", s.palette.label())),
            }
        }
        if let Some(v) = obj.get("ui_scale") {
            match v.as_f64() {
                Some(x) => {
                    let c = clamp_scale(x as f32);
                    if (c - x as f32).abs() > f32::EPSILON {
                        notes.push(format!("settings: ui_scale {x} is outside {MIN_UI_SCALE}-{MAX_UI_SCALE}; using {c}"));
                    }
                    s.ui_scale = c;
                }
                None => notes.push(format!("settings: invalid ui_scale {v}; using 1.0")),
            }
        }
        if let Some(v) = obj.get("reduce_motion") {
            match v.as_bool() {
                Some(b) => s.reduce_motion = b,
                None => notes.push(format!("settings: invalid reduce_motion {v}; using false")),
            }
        }
        if let Some(v) = obj.get("show_textures") {
            match v.as_bool() {
                Some(b) => s.show_textures = b,
                None => notes.push(format!("settings: invalid show_textures {v}; using true")),
            }
        }
        if let Some(v) = obj.get("show_getting_started") {
            match v.as_bool() {
                Some(b) => s.show_getting_started = b,
                None => notes.push(format!("settings: invalid show_getting_started {v}; using true")),
            }
        }
        if let Some(v) = obj.get("offer_place_on_grid") {
            match v.as_bool() {
                Some(b) => s.offer_place_on_grid = b,
                None => notes.push(format!("settings: invalid offer_place_on_grid {v}; using true")),
            }
        }
        for (key, slot) in [("gizmo_snap_distance", &mut s.gizmo_snap_distance), ("gizmo_snap_degrees", &mut s.gizmo_snap_degrees), ("gizmo_snap_scale", &mut s.gizmo_snap_scale)] {
            if let Some(v) = obj.get(key) {
                match v.as_f64().map(|x| x as f32).filter(|x| x.is_finite() && GIZMO_STEP_RANGE.contains(x)) {
                    Some(x) => *slot = x,
                    None => notes.push(format!("settings: invalid {key} {v}; using {slot}")),
                }
            }
        }
        match obj.get("motion_library") {
            None | Some(Value::Null) => {}
            Some(Value::String(p)) if !p.trim().is_empty() => s.motion_library = Some(PathBuf::from(p)),
            Some(v) => notes.push(format!("settings: invalid motion_library {v}; using the default folder")),
        }
        let unknown: Vec<&str> = obj.keys().map(String::as_str).filter(|k| !KNOWN.contains(k)).collect();
        if !unknown.is_empty() {
            notes.push(format!("settings: ignored unknown key(s) {}; they are removed the next time settings are saved", unknown.join(", ")));
        }
        Loaded { settings: s, notes }
    }

    /// `<user data dir>/settings.json`, `None` without a data directory.
    pub fn default_path() -> Option<PathBuf> {
        bw_platform::user_data_dir().map(|d| d.join(SETTINGS_FILE))
    }

    /// Read `path`. Missing: defaults, no note. Unreadable or corrupt: the
    /// defaults with a note; a corrupt file is kept as `<name>.invalid`.
    pub fn load(path: &Path) -> Loaded {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut l = Self::parse(&text);
                let corrupt = l.notes.first().is_some_and(|n| n.contains("not valid JSON") || n.contains("not a JSON object"));
                if corrupt {
                    let kept = path.with_extension("json.invalid");
                    match std::fs::rename(path, &kept) {
                        Ok(()) => l.notes.push(format!("the old file was kept as {}", kept.display())),
                        Err(e) => l.notes.push(format!("the old file could not be kept: {e}")),
                    }
                }
                l
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded { settings: Settings::default(), notes: Vec::new() },
            Err(e) => Loaded { settings: Settings::default(), notes: vec![format!("settings file could not be read ({e}); using the defaults")] },
        }
    }

    /// The JSON written to disk.
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct Out<'a> {
            version: u32,
            #[serde(flatten)]
            s: &'a Settings,
        }
        serde_json::to_string_pretty(&Out { version: SETTINGS_VERSION, s: self }).unwrap_or_else(|_| "{}".into())
    }

    /// Write atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&tmp, self.to_json()))
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(|e| format!("settings not saved to {}: {e}", path.display()))
    }
}

// ---------------------------------------------------------------- palettes

/// Five stops of matplotlib's *viridis* (CC0 / public-domain colour map by
/// van der Walt and Smith), at 0, 0.25, 0.5, 0.75 and 1.
const VIRIDIS: [[f32; 3]; 5] = [[0.267_004, 0.004_874, 0.329_415], [0.229_739, 0.322_361, 0.545_706], [0.127_568, 0.566_949, 0.550_556], [0.369_214, 0.788_888, 0.382_914], [0.993_248, 0.906_157, 0.143_936]];

const CLASSIC: [[f32; 3]; 5] = [[0.02, 0.05, 0.6], [0.0, 0.6, 0.8], [0.1, 0.8, 0.1], [0.95, 0.85, 0.05], [0.9, 0.05, 0.02]];

/// Heatmap colour of weight `w` (clamped to 0..1; NaN reads as 0).
pub fn heat_color(palette: HeatPalette, w: f32) -> [f32; 4] {
    let w = if w.is_finite() { w.clamp(0.0, 1.0) } else { 0.0 };
    let stops = match palette {
        HeatPalette::Classic => &CLASSIC,
        HeatPalette::ColorblindSafe => &VIRIDIS,
    };
    let x = w * 4.0;
    let i = (x.floor() as usize).min(3);
    let f = x - i as f32;
    let (a, b) = (stops[i], stops[i + 1]);
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, 1.0]
}

/// Colour of flagged vertices in the problems view, and of the rest.
pub fn problem_colors(palette: HeatPalette) -> ([f32; 4], [f32; 4]) {
    match palette {
        HeatPalette::Classic => ([0.95, 0.1, 0.05, 1.0], [0.55, 0.55, 0.6, 1.0]),
        // Orange on dark grey: separated by luminance, not by red/green.
        HeatPalette::ColorblindSafe => ([1.0, 0.75, 0.0, 1.0], [0.25, 0.25, 0.3, 1.0]),
    }
}

/// Relative luminance (Rec. 709 weights) of a ramp colour; used to check
/// that the colour-blind-safe ramp is monotonic.
pub fn luminance(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
