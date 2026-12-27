//! Modal dialogs. Each `show_*` draws one and says what the user chose; the
//! app does the acting, so none of this touches servers or the config.

use eframe::egui::{self, Color32, Context, RichText, ScrollArea, TextEdit, Ui};
use egui_file_dialog::FileDialog;

use crate::core::{Config, ServerEntry, ServerType};

use super::theme;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    KillServer(String),
    KillAll,
}

pub enum Dialog {
    Manage {
        selected: Option<usize>,
    },
    Edit(Box<EditDialog>),
    Crash {
        title: String,
        text: String,
    },
    Confirm {
        title: String,
        text: String,
        ok_label: String,
        action: ConfirmAction,
    },
    Message {
        title: String,
        text: String,
    },
    /// The window's close button was pressed while servers are running.
    CloseRunning,
}

pub struct EditDialog {
    /// `None` when adding a new server.
    pub index: Option<usize>,
    pub name: String,
    pub command: String,
    pub cwd: String,
    pub stop: String,
    pub color: String,
    pub server_type: ServerType,
    pub picker: FileDialog,
    pub error: Option<String>,
}

impl EditDialog {
    pub fn add() -> Self {
        Self {
            index: None,
            name: String::new(),
            command: "bash ./run.sh".into(),
            cwd: String::new(),
            stop: "stop".into(),
            color: "#5599FF".into(),
            server_type: ServerType::Auto,
            picker: FileDialog::new(),
            error: None,
        }
    }

    pub fn edit(index: usize, entry: &ServerEntry) -> Self {
        Self {
            index: Some(index),
            name: entry.name.clone(),
            command: entry.command.join(" "),
            cwd: entry.cwd.clone(),
            stop: entry.stop_command.clone().unwrap_or_else(|| "stop".into()),
            color: entry.color.clone().unwrap_or_else(|| "#DDDDDD".into()),
            server_type: entry.server_type,
            picker: FileDialog::new(),
            error: None,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.index.is_some() {
            "Edit server"
        } else {
            "Add server"
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    Confirm(ConfirmAction),
    ManageAdd,
    ManageEdit(usize),
    ManageRemove(usize),
    SaveEdit,
    /// What to do about running servers when closing the window.
    QuitStopping,
    QuitKilling,
}

fn modal(ctx: &Context, id: &str, width: f32, add: impl FnOnce(&mut Ui) -> Outcome) -> Outcome {
    let response = egui::Modal::new(egui::Id::new(id)).show(ctx, |ui| {
        ui.set_width(width);
        add(ui)
    });
    match response.inner {
        Outcome::None if response.should_close() => Outcome::Close,
        other => other,
    }
}

pub fn show_message(ctx: &Context, title: &str, text: &str) -> Outcome {
    modal(ctx, "message", 380.0, |ui| {
        ui.heading(title);
        ui.add_space(6.0);
        ui.label(text);
        ui.add_space(10.0);
        let mut outcome = Outcome::None;
        ui.horizontal(|ui| {
            if ui.button("OK").clicked() {
                outcome = Outcome::Close;
            }
        });
        outcome
    })
}

pub fn show_confirm(
    ctx: &Context,
    title: &str,
    text: &str,
    ok_label: &str,
    action: &ConfirmAction,
) -> Outcome {
    modal(ctx, "confirm", 420.0, |ui| {
        ui.heading(title);
        ui.add_space(6.0);
        ui.label(text);
        ui.add_space(10.0);
        let mut outcome = Outcome::None;
        ui.horizontal(|ui| {
            let ok =
                egui::Button::new(RichText::new(ok_label).color(Color32::WHITE)).fill(theme::ERROR);
            if ui.add(ok).clicked() {
                outcome = Outcome::Confirm(action.clone());
            }
            if ui.button("Cancel").clicked() {
                outcome = Outcome::Close;
            }
        });
        outcome
    })
}

pub fn show_close_running(ctx: &Context) -> Outcome {
    modal(ctx, "close-running", 460.0, |ui| {
        ui.heading("Servers are still running");
        ui.add_space(6.0);
        ui.label("Stop them gracefully before closing?");
        ui.label(
            RichText::new("\"Force kill\" skips saving - unsaved world data may be lost.")
                .color(theme::MUTED),
        );
        ui.add_space(10.0);
        let mut outcome = Outcome::None;
        ui.horizontal(|ui| {
            if ui.button("Stop servers and quit").clicked() {
                outcome = Outcome::QuitStopping;
            }
            let kill =
                egui::Button::new(RichText::new("Force kill and quit").color(Color32::WHITE))
                    .fill(theme::ERROR);
            if ui.add(kill).clicked() {
                outcome = Outcome::QuitKilling;
            }
            if ui.button("Cancel").clicked() {
                outcome = Outcome::Close;
            }
        });
        outcome
    })
}

pub fn show_crash(ctx: &Context, title: &str, text: &str) -> Outcome {
    modal(ctx, "crash", 760.0, |ui| {
        ui.heading(format!("Crash report: {title}"));
        ui.add_space(6.0);
        ScrollArea::both()
            .max_height(460.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // `&str` is a read-only text buffer: selectable, not editable.
                ui.add(
                    TextEdit::multiline(&mut &*text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(8.0);
        let mut outcome = Outcome::None;
        if ui.button("Close").clicked() {
            outcome = Outcome::Close;
        }
        outcome
    })
}

pub fn show_manage(ctx: &Context, cfg: &Config, selected: &mut Option<usize>) -> Outcome {
    modal(ctx, "manage", 560.0, |ui| {
        ui.heading("Manage servers");
        ui.label(
            RichText::new("Changes are saved to the config file right away.").color(theme::MUTED),
        );
        ui.add_space(6.0);
        ScrollArea::vertical()
            .max_height(260.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if cfg.servers.is_empty() {
                    ui.label(RichText::new("No servers yet - press Add.").color(theme::MUTED));
                }
                for (i, entry) in cfg.servers.iter().enumerate() {
                    let color = entry
                        .color
                        .as_deref()
                        .and_then(theme::parse_hex)
                        .unwrap_or(Color32::LIGHT_GRAY);
                    let label =
                        RichText::new(format!("{}   {}", entry.name, entry.cwd)).color(color);
                    if ui.selectable_label(*selected == Some(i), label).clicked() {
                        *selected = Some(i);
                    }
                }
            });
        ui.add_space(8.0);
        let mut outcome = Outcome::None;
        ui.horizontal(|ui| {
            if ui.button("Add").clicked() {
                outcome = Outcome::ManageAdd;
            }
            ui.add_enabled_ui(selected.is_some(), |ui| {
                if ui.button("Edit").clicked() {
                    outcome = Outcome::ManageEdit(selected.unwrap_or(0));
                }
                if ui.button("Remove").clicked() {
                    outcome = Outcome::ManageRemove(selected.unwrap_or(0));
                }
            });
            if ui.button("Close").clicked() {
                outcome = Outcome::Close;
            }
        });
        outcome
    })
}

pub fn show_edit(ctx: &Context, dialog: &mut EditDialog) -> Outcome {
    // The folder picker is an ordinary window, which a modal would block, so
    // while it's open the form steps aside.
    dialog.picker.update(ctx);
    if let Some(path) = dialog.picker.take_picked() {
        dialog.cwd = path.to_string_lossy().into_owned();
    }
    if matches!(dialog.picker.state(), egui_file_dialog::DialogState::Open) {
        return Outcome::None;
    }
    let title = dialog.title();
    modal(ctx, "edit", 520.0, |ui| {
        ui.heading(title);
        ui.add_space(6.0);
        egui::Grid::new("edit-form")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(TextEdit::singleline(&mut dialog.name).desired_width(f32::INFINITY));
                ui.end_row();
                ui.label("Command");
                ui.add(
                    TextEdit::singleline(&mut dialog.command)
                        .hint_text("space separated, e.g. bash ./run.sh")
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();
                ui.label("Directory");
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut dialog.cwd)
                            .hint_text("relative to the base directory, or absolute")
                            .desired_width((ui.available_width() - 90.0).max(100.0)),
                    );
                    if ui.button("Browse...").clicked() {
                        dialog.picker.pick_directory();
                    }
                });
                ui.end_row();
                ui.label("Stop command");
                ui.add(TextEdit::singleline(&mut dialog.stop).desired_width(f32::INFINITY));
                ui.end_row();
                ui.label("Color");
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut dialog.color)
                            .desired_width(100.0)
                            .hint_text("#RRGGBB"),
                    );
                    if let Some(color) = theme::parse_hex(&dialog.color) {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 3.0, color);
                    }
                });
                ui.end_row();
                ui.label("Type");
                egui::ComboBox::from_id_salt("server-type")
                    .selected_text(dialog.server_type.label())
                    .show_ui(ui, |ui| {
                        for kind in ServerType::ALL {
                            ui.selectable_value(&mut dialog.server_type, kind, kind.label());
                        }
                    });
                ui.end_row();
            });
        if let Some(error) = &dialog.error {
            ui.add_space(4.0);
            ui.label(RichText::new(error).color(theme::ERROR));
        }
        ui.add_space(10.0);
        let mut outcome = Outcome::None;
        ui.horizontal(|ui| {
            if ui.button("OK").clicked() {
                outcome = Outcome::SaveEdit;
            }
            if ui.button("Cancel").clicked() {
                outcome = Outcome::Close;
            }
        });
        outcome
    })
}
