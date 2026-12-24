//! Transient notifications (Textual's `app.notify`).

use std::time::{Duration, Instant};

use ratatui::style::Color;

use super::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn color(self) -> Color {
        match self {
            Severity::Info => theme::PRIMARY,
            Severity::Warning => theme::WARNING,
            Severity::Error => theme::ERROR,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub severity: Severity,
    pub expires: Instant,
}

#[derive(Debug, Default)]
pub struct Toasts {
    pub items: Vec<Toast>,
}

impl Toasts {
    const MAX: usize = 4;

    pub fn push(&mut self, text: impl Into<String>, severity: Severity, seconds: f32) {
        self.items.push(Toast {
            text: text.into(),
            severity,
            expires: Instant::now() + Duration::from_secs_f32(seconds),
        });
        if self.items.len() > Self::MAX {
            self.items.remove(0);
        }
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push(text, Severity::Info, 5.0);
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.push(text, Severity::Warning, 5.0);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push(text, Severity::Error, 8.0);
    }

    /// Drop expired toasts; true if anything changed (so a redraw is due).
    pub fn expire(&mut self) -> bool {
        let before = self.items.len();
        let now = Instant::now();
        self.items.retain(|t| t.expires > now);
        self.items.len() != before
    }
}
