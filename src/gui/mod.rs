//! The graphical front-end (egui/eframe): one window with a tab per server,
//! the same controls and information as the terminal UI, plus properties and
//! mod editors and a server-management dialog. Build with `--features gui`.

pub mod app;
pub mod dialogs;
pub mod log;
pub mod panel;
pub mod theme;
pub mod widgets;

pub use app::{run, run_error, run_remote, run_shared, GuiApp};
