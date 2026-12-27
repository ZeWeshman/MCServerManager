//! Things the user can do. Keyboard shortcuts and mouse clicks both turn
//! into one of these, so there's exactly one code path per behaviour.

use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Props,
    Mods,
    Plugins,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Props => "server.properties",
            Section::Mods => "mods",
            Section::Plugins => "plugins",
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Section::Props => "server.properties",
            Section::Mods => "mods",
            Section::Plugins => "plugins",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    SelectTab(usize),
    // server pane
    Start,
    Stop,
    Restart,
    McReload,
    Kill,
    ShowCrashReport,
    OpenFolder,
    FocusSearch,
    FocusConsole,
    SearchPrev,
    SearchNext,
    ToggleSection(Section),
    CycleSections,
    PropsReload,
    PropsSave,
    PropsCell { row: usize, col: usize },
    ModsReload(Section),
    ModRow(Section, usize),
    // playit pane
    PlayitStart,
    PlayitStop,
    PlayitRestart,
    PlayitStatus,
    PlayitAttach,
    PlayitDetach,
    // app
    FocusBroadcast,
    Quit,
    Help,
    Manage,
    // modals
    ModalButton(usize),
    ModalRow(usize),
    ModalField(usize),
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub rect: Rect,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelTarget {
    Log,
    Props(usize),
    Mods(Section, usize),
    CrashText,
    ModalList,
}

pub fn contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
}
