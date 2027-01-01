//! Every keyboard shortcut of the Studio in one table (ADR-0052).
//!
//! [`SHORTCUTS`] is read twice: [`poll`] and [`viewport_action`] use it to
//! decide what a key press does, and the Keyboard shortcuts window prints it.
//! So the list on screen cannot drift from what is handled. Rows with
//! [`Keys::Text`] (mouse operations, `Esc` in windows) are display only:
//! their handlers sit next to the widgets they belong to.

use eframe::egui::{Key, ModifierNames, Modifiers};

/// What a shortcut does. [`Action::Info`] marks display-only rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    Save,
    SaveAs,
    Undo,
    Redo,
    Settings,
    DeleteSelection,
    FrameAll,
    PlayPause,
    Help,
    OrbitLeft,
    OrbitRight,
    OrbitUp,
    OrbitDown,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
    ZoomIn,
    ZoomOut,
    /// Gizmo modes (ADR-0074): none (select only), move, rotate, scale.
    GizmoSelect,
    GizmoMove,
    GizmoRotate,
    GizmoScale,
    /// Skeleton Edit: toggle the Draw bones tool (ADR-0083).
    DrawBones,
    /// Keyboard nudge of the selected bones along a gizmo axis (-/+).
    NudgeXNeg,
    NudgeXPos,
    NudgeYNeg,
    NudgeYPos,
    NudgeZNeg,
    NudgeZPos,
    Info,
}

/// When a key press counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Always, also while a text field has the focus.
    Always,
    /// Not while a text field is being edited.
    NotTyping,
    /// Only while no widget at all holds keyboard focus (arrows then belong
    /// to the focused slider or list, and `Tab` navigation stays untouched).
    NothingFocused,
    /// Like `NothingFocused`, and the Timeline panel is open and the scene
    /// has animation clips.
    TimelineClips,
}

/// The keys of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keys {
    /// A key with modifiers. `Modifiers::COMMAND` is Ctrl, or Cmd on macOS.
    Key { mods: Modifiers, key: Key },
    /// Text for rows handled elsewhere (mouse operations, `Esc`).
    Text(&'static str),
}

/// One row of the table.
#[derive(Debug, Clone, Copy)]
pub struct Shortcut {
    pub action: Action,
    pub keys: Keys,
    pub description: &'static str,
    /// The group the row is listed under.
    pub context: &'static str,
    pub when: When,
}

const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const CMD: Modifiers = Modifiers::COMMAND;
const CMD_SHIFT: Modifiers = Modifiers { shift: true, command: true, ..Modifiers::NONE };
const ALT: Modifiers = Modifiers::ALT;

const fn key(action: Action, mods: Modifiers, key: Key, description: &'static str, context: &'static str, when: When) -> Shortcut {
    Shortcut { action, keys: Keys::Key { mods, key }, description, context, when }
}

const fn text(keys: &'static str, description: &'static str, context: &'static str) -> Shortcut {
    Shortcut { action: Action::Info, keys: Keys::Text(keys), description, context, when: When::Always }
}

/// Group names, in the order the window lists them.
pub const CONTEXTS: [&str; 8] = ["File", "Edit", "Windows and help", "Viewport", "Timeline", "Weight paint", "Mouse", "Panels"];

/// All shortcuts. Order matters for [`poll`]: with `consume_shortcut` an
/// extra `Shift` still matches, so a combination that needs `Shift` is
/// listed before the same key without it (`Ctrl+Shift+S` before `Ctrl+S`).
pub const SHORTCUTS: &[Shortcut] = &[
    key(Action::Open, CMD, Key::O, "Open a file", "File", When::Always),
    key(Action::SaveAs, CMD_SHIFT, Key::S, "Save project as", "File", When::Always),
    key(Action::Save, CMD, Key::S, "Save project", "File", When::Always),
    key(Action::Redo, CMD_SHIFT, Key::Z, "Redo", "Edit", When::Always),
    key(Action::Undo, CMD, Key::Z, "Undo", "Edit", When::Always),
    key(Action::Redo, CMD, Key::Y, "Redo", "Edit", When::Always),
    key(Action::DeleteSelection, NONE, Key::Delete, "Delete the selected bones, or the selected node and its children", "Edit", When::NotTyping),
    key(Action::Settings, CMD, Key::Comma, "Open Settings", "Windows and help", When::Always),
    key(Action::Help, NONE, Key::F1, "Open help for the panel under the pointer or with the focus", "Windows and help", When::Always),
    text("Esc", "Close the Settings, Help, Keyboard shortcuts or About window", "Windows and help"),
    key(Action::FrameAll, NONE, Key::F, "Frame the whole scene", "Viewport", When::NotTyping),
    key(Action::GizmoSelect, NONE, Key::Q, "Gizmo off: select only", "Viewport", When::NotTyping),
    key(Action::GizmoMove, NONE, Key::W, "Gizmo: move the selected bones", "Viewport", When::NotTyping),
    key(Action::GizmoRotate, NONE, Key::E, "Gizmo: rotate the selected bones", "Viewport", When::NotTyping),
    key(Action::GizmoScale, NONE, Key::R, "Gizmo: scale the selected bones", "Viewport", When::NotTyping),
    key(Action::DrawBones, NONE, Key::B, "Draw bones: click the model to place joints, each second click finishes a bone (again: off)", "Viewport", When::NotTyping),
    key(Action::NudgeXNeg, ALT, Key::ArrowLeft, "Nudge the selected bones along -X by one snap step (add Shift: a tenth); moves, rotates or scales like the gizmo mode", "Viewport", When::NothingFocused),
    key(Action::NudgeXPos, ALT, Key::ArrowRight, "Nudge the selected bones along +X by one snap step (add Shift: a tenth)", "Viewport", When::NothingFocused),
    key(Action::NudgeYNeg, ALT, Key::ArrowDown, "Nudge the selected bones along -Y by one snap step (add Shift: a tenth)", "Viewport", When::NothingFocused),
    key(Action::NudgeYPos, ALT, Key::ArrowUp, "Nudge the selected bones along +Y by one snap step (add Shift: a tenth)", "Viewport", When::NothingFocused),
    key(Action::NudgeZNeg, ALT, Key::PageDown, "Nudge the selected bones along -Z by one snap step (add Shift: a tenth)", "Viewport", When::NothingFocused),
    key(Action::NudgeZPos, ALT, Key::PageUp, "Nudge the selected bones along +Z by one snap step (add Shift: a tenth)", "Viewport", When::NothingFocused),
    key(Action::OrbitLeft, NONE, Key::ArrowLeft, "Orbit the viewport", "Viewport", When::NothingFocused),
    key(Action::OrbitRight, NONE, Key::ArrowRight, "Orbit the viewport", "Viewport", When::NothingFocused),
    key(Action::OrbitUp, NONE, Key::ArrowUp, "Orbit the viewport", "Viewport", When::NothingFocused),
    key(Action::OrbitDown, NONE, Key::ArrowDown, "Orbit the viewport", "Viewport", When::NothingFocused),
    key(Action::PanLeft, SHIFT, Key::ArrowLeft, "Pan the viewport", "Viewport", When::NothingFocused),
    key(Action::PanRight, SHIFT, Key::ArrowRight, "Pan the viewport", "Viewport", When::NothingFocused),
    key(Action::PanUp, SHIFT, Key::ArrowUp, "Pan the viewport", "Viewport", When::NothingFocused),
    key(Action::PanDown, SHIFT, Key::ArrowDown, "Pan the viewport", "Viewport", When::NothingFocused),
    key(Action::ZoomIn, NONE, Key::Plus, "Zoom in", "Viewport", When::NothingFocused),
    key(Action::ZoomIn, NONE, Key::Equals, "Zoom in", "Viewport", When::NothingFocused),
    key(Action::ZoomOut, NONE, Key::Minus, "Zoom out", "Viewport", When::NothingFocused),
    key(Action::PlayPause, NONE, Key::Space, "Play or pause the selected clip (Timeline panel open, scene has clips)", "Timeline", When::TimelineClips),
    text("Esc (while dragging a stroke)", "Cancel the stroke; nothing is changed", "Weight paint"),
    text("Alt+drag", "Orbit instead of paint", "Weight paint"),
    text("Alt+drag (on a joint)", "Move the joint: every bone end attached to it follows; one drag is one undo step", "Mouse"),
    text("Click (Draw bones)", "Place a joint on the model, centred inside it; a second click finishes the bone, a click on a joint connects to it", "Mouse"),
    text("Click, click (Draw spine)", "Click the hips, then the neck: a straight spine that follows the body's curve from the side, split into equal bones", "Mouse"),
    text("Esc or right-click (drawing bones)", "Stop the bone being drawn; Esc again leaves the tool", "Viewport"),
    text("Esc or right-click (while dragging a gizmo handle)", "Cancel the transform; the bones return to where they were", "Viewport"),
    text("Ctrl+drag (a gizmo handle)", "Snap to the steps in Settings (distance, degrees, scale)", "Mouse"),
    text("Drag a gizmo handle", "Move, rotate or scale the selected bones; one drag is one undo step", "Mouse"),
    text("Left-drag", "Orbit the viewport", "Mouse"),
    text("Right-drag, middle-drag or Shift+left-drag", "Pan the viewport", "Mouse"),
    text("Mouse wheel", "Zoom the viewport", "Mouse"),
    text("Click", "Select the bone under the cursor, else the mesh; empty space clears the selection", "Mouse"),
    text("Ctrl+click", "Add a bone to the selection or remove it (viewport and Outliner)", "Mouse"),
    text("? button", "Open the help topic of that panel (top right of each panel)", "Panels"),
];

impl Shortcut {
    /// Zoom keys act with or without `Shift` (on many keyboards `+` is
    /// `Shift+=`).
    fn shift_any(&self) -> bool {
        matches!(self.action, Action::ZoomIn | Action::ZoomOut)
    }

    /// Handled by [`viewport_action`] (arrows and zoom keys).
    fn is_viewport_key(&self) -> bool {
        matches!(
            self.action,
            Action::OrbitLeft | Action::OrbitRight | Action::OrbitUp | Action::OrbitDown | Action::PanLeft | Action::PanRight | Action::PanUp | Action::PanDown | Action::ZoomIn | Action::ZoomOut
        )
    }

    /// The keys as shown to the user: `Ctrl+Shift+S` (`Cmd` on macOS).
    pub fn keys_text(&self, is_mac: bool) -> String {
        match self.keys {
            Keys::Key { mods, key } => {
                let m = ModifierNames::NAMES.format(&mods, is_mac);
                if m.is_empty() { key_text(key).to_string() } else { format!("{m}+{}", key_text(key)) }
            }
            Keys::Text(t) if is_mac => t.replace("Ctrl", "Cmd"),
            Keys::Text(t) => t.to_string(),
        }
    }
}

/// Name of a key as printed in the window and in menus.
pub fn key_text(key: Key) -> &'static str {
    match key {
        Key::Comma | Key::Plus | Key::Equals | Key::Period => key.symbol_or_name(),
        Key::Minus => "-",
        k => k.name(),
    }
}

/// The first row for `action`, e.g. for a menu's shortcut text.
pub fn first_for(action: Action) -> Option<&'static Shortcut> {
    SHORTCUTS.iter().find(|s| s.action == action && matches!(s.keys, Keys::Key { .. }))
}

/// `Ctrl+O` (or `Cmd+O`) for `action`; empty when it has no shortcut.
pub fn hint(action: Action, is_mac: bool) -> String {
    first_for(action).map(|s| s.keys_text(is_mac)).unwrap_or_default()
}

/// What the keyboard focus allows right now.
#[derive(Debug, Clone, Copy)]
pub struct Gate {
    /// A text field is being edited.
    pub typing: bool,
    /// No widget holds keyboard focus.
    pub nothing_focused: bool,
    /// The Timeline panel is open and the scene has clips.
    pub timeline_clips: bool,
}

impl Gate {
    fn allows(self, when: When) -> bool {
        match when {
            When::Always => true,
            When::NotTyping => !self.typing,
            When::NothingFocused => !self.typing && self.nothing_focused,
            When::TimelineClips => !self.typing && self.nothing_focused && self.timeline_clips,
        }
    }
}

/// The actions whose keys were pressed this frame, in table order. Command
/// shortcuts are consumed; plain keys that stay available to widgets
/// (`F`, `Delete`) are only checked, as before the table existed.
pub fn poll(i: &mut eframe::egui::InputState, gate: Gate) -> Vec<Action> {
    let mut fired = Vec::new();
    for s in SHORTCUTS {
        let Keys::Key { mods, key } = s.keys else { continue };
        if s.is_viewport_key() || !gate.allows(s.when) {
            continue;
        }
        let hit = if s.when == When::NotTyping { i.key_pressed(key) && !i.modifiers.any() } else { i.consume_key(mods, key) };
        if hit {
            fired.push(s.action);
        }
    }
    fired
}

/// The viewport action of a key press with these modifiers, if any:
/// arrows orbit, `Shift`+arrows pan, `+`/`=` and `-` zoom.
pub fn viewport_action(key: Key, mods: Modifiers) -> Option<Action> {
    SHORTCUTS.iter().filter(|s| s.is_viewport_key()).find_map(|s| match s.keys {
        Keys::Key { mods: m, key: k } if k == key && (s.shift_any() || m.shift == mods.shift) => Some(s.action),
        _ => None,
    })
}
