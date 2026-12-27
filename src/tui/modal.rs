//! State for the pop-up screens. Drawing lives in `ui`, key handling in `app`.

use crate::core::ServerEntry;

use super::input::LineInput;

pub enum Modal {
    Help,
    Confirm(ConfirmModal),
    ValueEdit(ValueEditModal),
    ServerEdit(ServerEditModal),
    Manage(ManageModal),
    CrashReport(CrashModal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    KillServer(String),
}

pub struct ConfirmModal {
    pub message: String,
    pub confirm_label: String,
    /// Defaults to "no": the confirm button is the destructive one.
    pub yes_selected: bool,
    pub action: ConfirmAction,
}

pub struct ValueEditModal {
    pub label: String,
    pub input: LineInput,
    pub server: String,
    pub row: usize,
    pub col: usize,
}

pub const SERVER_FIELD_LABELS: [&str; 6] = [
    "Name",
    "Command (space separated)",
    "Directory (relative to base dir)",
    "Stop command",
    "Color (#RRGGBB)",
    "Type (auto/bare/horizon/server/proxy)",
];

pub struct ServerEditModal {
    /// `None` when adding a new server.
    pub index: Option<usize>,
    pub fields: Vec<LineInput>,
    pub focus: usize,
}

impl ServerEditModal {
    pub fn add() -> Self {
        Self {
            index: None,
            fields: vec![
                LineInput::with_value("", ""),
                LineInput::with_value("", "bash ./run.sh"),
                LineInput::with_value("", ""),
                LineInput::with_value("", "stop"),
                LineInput::with_value("", "#5599FF"),
                LineInput::with_value("", "auto"),
            ],
            focus: 0,
        }
    }

    pub fn edit(index: usize, entry: &ServerEntry) -> Self {
        Self {
            index: Some(index),
            fields: vec![
                LineInput::with_value("", &entry.name),
                LineInput::with_value("", &entry.command.join(" ")),
                LineInput::with_value("", &entry.cwd),
                LineInput::with_value("", entry.stop_command.as_deref().unwrap_or("stop")),
                LineInput::with_value("", entry.color.as_deref().unwrap_or("#DDDDDD")),
                LineInput::with_value("", entry.server_type.label()),
            ],
            focus: 0,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.index.is_some() {
            "Edit server"
        } else {
            "Add server"
        }
    }

    pub fn next_field(&mut self) {
        self.focus = (self.focus + 1) % self.fields.len();
    }

    pub fn prev_field(&mut self) {
        self.focus = (self.focus + self.fields.len() - 1) % self.fields.len();
    }
}

pub struct ManageModal {
    pub cursor: usize,
    pub changed: bool,
}

pub struct CrashModal {
    pub title: String,
    pub text: String,
    pub scroll: usize,
    /// Set by the renderer each frame (depends on width and wrapping).
    pub max_scroll: usize,
    pub viewport_h: usize,
}

impl CrashModal {
    pub fn new(title: String, text: String) -> Self {
        Self {
            title,
            text,
            scroll: 0,
            max_scroll: 0,
            viewport_h: 10,
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let next = (self.scroll as isize + delta).clamp(0, self.max_scroll as isize);
        self.scroll = next as usize;
    }
}
