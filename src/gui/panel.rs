//! One server's tab: controls, status, log with search, command input with
//! history and completions, crash reports, and the side panel with the
//! server.properties editor and mod/plugin toggles.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::net::client::NetworkClient;
use serde_json::{json, Value};

use eframe::egui::{self, Color32, Key, Modifiers, RichText, TextEdit, Ui};

use crate::core::{
    list_mod_entries, read_properties, render_tps_sparkline, CompanionClient, CoreEvent, ModEntry,
    ServerControl, ServerInfo, ServerSpec, TickHistory, Usage, STOP_TIMEOUT,
};

use super::{log, theme, widgets};
use log::LogBuffer;

/// Things a panel can't do by itself and asks the app to do for it.
#[derive(Debug, PartialEq, Eq)]
pub enum PanelEvent {
    ConfirmKill,
    ShowCrash(PathBuf),
    OpenFolder(PathBuf),
    Message { title: String, text: String },
}

pub struct ServerPanel {
    pub spec: ServerSpec,
    color: Color32,
    pub log: LogBuffer,
    pub running: bool,
    pub ready: bool,
    pub pending_exit: Option<i32>,
    pub usage: Option<Usage>,
    // console input
    pub cmd: String,
    history: Vec<String>,
    history_pos: usize,
    // search
    pub search: String,
    last_query: String,
    matches: Vec<usize>,
    match_index: usize,
    pub search_status: String,
    scroll_to: Option<usize>,
    pub crash_report: Option<PathBuf>,
    // companion mod
    companion: Option<CompanionClient>,
    remote_client: Option<Arc<NetworkClient>>,
    remote_features: Option<(bool, bool, bool)>,
    events_tx: Sender<CoreEvent>,
    pub mspt: Option<f64>,
    pub tps: Option<f64>,
    pub players: Option<(Vec<String>, i64, i64)>,
    ticks: TickHistory,
    pub completions: Vec<String>,
    completion_request: u64,
    // side panel
    pub props: Option<Vec<(String, String)>>,
    pub mods: Option<Vec<ModEntry>>,
    pub plugins: Option<Vec<ModEntry>>,
}

impl ServerPanel {
    pub fn new(spec: ServerSpec, tx: Sender<CoreEvent>) -> Self {
        Self::build(spec, tx, true, None)
    }

    pub fn new_remote(spec: ServerSpec, tx: Sender<CoreEvent>, client: Arc<NetworkClient>) -> Self {
        Self::build(spec, tx, false, Some(client))
    }

    fn build(
        spec: ServerSpec,
        tx: Sender<CoreEvent>,
        start_companion: bool,
        remote_client: Option<Arc<NetworkClient>>,
    ) -> Self {
        let companion = if start_companion {
            let companion = CompanionClient::new(&spec.name, PathBuf::from(&spec.cwd), tx.clone());
            companion.start();
            Some(companion)
        } else {
            None
        };
        let color = theme::parse_hex(&spec.color).unwrap_or(Color32::from_rgb(0xDD, 0xDD, 0xDD));
        let mut panel = Self {
            spec,
            color,
            log: LogBuffer::default(),
            running: false,
            ready: false,
            pending_exit: None,
            usage: None,
            cmd: String::new(),
            history: Vec::new(),
            history_pos: 0,
            search: String::new(),
            last_query: String::new(),
            matches: Vec::new(),
            match_index: 0,
            search_status: String::new(),
            scroll_to: None,
            crash_report: None,
            companion,
            remote_client,
            remote_features: None,
            events_tx: tx,
            mspt: None,
            tps: None,
            players: None,
            ticks: TickHistory::default(),
            completions: Vec::new(),
            completion_request: 0,
            props: None,
            mods: None,
            plugins: None,
        };
        panel.refresh_sections();
        panel
    }

    fn refresh_remote_features(&mut self) {
        let Some(client) = &self.remote_client else {
            return;
        };
        if let Ok(value) = client.request(
            "get_server",
            json!({"server": self.spec.name}),
            Duration::from_secs(3),
        ) {
            self.remote_features = Some((
                value
                    .get("has_properties")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                value
                    .get("has_mods")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                value
                    .get("has_plugins")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ));
        }
    }

    pub fn name(&self) -> &str {
        &self.spec.name
    }

    pub fn color(&self) -> Color32 {
        self.color
    }

    fn cwd(&self) -> &Path {
        Path::new(&self.spec.cwd)
    }

    /// Stop background work (the companion client) before dropping the panel.
    pub fn shutdown(&self) {
        if let Some(companion) = &self.companion {
            companion.stop();
        }
    }

    /// Show/hide the properties/mods/plugins boxes to match what exists on
    /// disk right now (a fresh server only gets its `server.properties`
    /// after its first start).
    pub fn refresh_sections(&mut self) {
        self.refresh_remote_features();
        let (has_properties, has_mods, has_plugins) = self.remote_features.unwrap_or_else(|| {
            (
                self.spec.has_server_properties(),
                self.spec.has_mods(),
                self.spec.has_plugins(),
            )
        });
        if has_properties {
            if self.props.is_none() {
                self.reload_properties();
            }
        } else {
            self.props = None;
        }
        if has_mods {
            if self.mods.is_none() {
                self.mods = Some(list_mod_entries(self.cwd(), "mods"));
                self.reload_mod_list("mods");
            }
        } else {
            self.mods = None;
        }
        if has_plugins {
            if self.plugins.is_none() {
                self.plugins = Some(list_mod_entries(self.cwd(), "plugins"));
                self.reload_mod_list("plugins");
            }
        } else {
            self.plugins = None;
        }
    }

    pub fn has_side_panel(&self) -> bool {
        self.props.is_some() || self.mods.is_some() || self.plugins.is_some()
    }

    // ----------------------------------------------------------- state in
    pub fn append_log(&mut self, line: &str) {
        let dropped = self.log.push(line);
        if dropped > 0 {
            self.matches = self
                .matches
                .iter()
                .filter_map(|&i| i.checked_sub(dropped))
                .collect();
            self.match_index = self.match_index.min(self.matches.len().saturating_sub(1));
        }
    }

    pub fn set_status(&mut self, info: &ServerInfo) {
        self.running = info.running;
        self.ready = info.ready;
        self.pending_exit = if info.running {
            None
        } else {
            info.pending_exit_code
        };
        if info.running {
            self.crash_report = None;
        } else {
            self.usage = None;
        }
        if info.ready || self.remote_client.is_none() {
            self.refresh_sections();
        }
    }

    /// "CRASHED (code N)" / "running" / "starting..." / "stopped", with its colour.
    pub fn status_text(&self) -> (String, Color32) {
        if let Some(code) = self.pending_exit {
            (format!("CRASHED (code {code})"), theme::ERROR)
        } else if self.running && self.ready {
            ("running".to_string(), theme::OK)
        } else if self.running {
            ("starting...".to_string(), theme::WARN)
        } else {
            ("stopped".to_string(), theme::MUTED)
        }
    }

    pub fn resources_text(&self) -> String {
        match self.usage {
            None => String::new(),
            Some(Usage::Unavailable) => "resource monitoring unavailable here".to_string(),
            Some(Usage::Sample {
                cpu_percent,
                mem_mb,
            }) => format!("CPU {cpu_percent:5.1}%  RAM {mem_mb:7.0} MB"),
        }
    }

    pub fn set_tick(&mut self, mspt: f64, tps: f64) {
        self.mspt = Some(mspt);
        self.tps = Some(tps);
        self.ticks.record(mspt, tps);
    }

    pub fn set_players(&mut self, online: Vec<String>, count: i64, max: i64) {
        self.players = Some((online, count, max));
    }

    pub fn companion_disconnected(&mut self) {
        self.mspt = None;
        self.tps = None;
        self.players = None;
        self.ticks.clear();
    }

    pub fn companion_text(&self) -> String {
        let (Some(mspt), Some(tps)) = (self.mspt, self.tps) else {
            return String::new();
        };
        let mut text = format!("MSPT {mspt:5.1}  TPS {tps:4.1}");
        if let Some((online, count, max)) = &self.players {
            let names = if online.is_empty() {
                "none".to_string()
            } else {
                online.join(", ")
            };
            text.push_str(&format!("  Players {count}/{max}: {names}"));
        }
        text
    }

    pub fn tps_trend(&self) -> String {
        render_tps_sparkline(&self.ticks.tps())
    }

    pub fn apply_completion(&mut self, request_id: u64, suggestions: Vec<String>) {
        if request_id == self.completion_request {
            self.completions = suggestions;
        }
    }

    fn request_completion(&mut self) {
        if self.cmd.is_empty() {
            self.completions.clear();
            return;
        }
        self.completion_request += 1;
        if let Some(companion) = &self.companion {
            companion.request_completions(&self.cmd, self.completion_request);
        } else if let Some(client) = &self.remote_client {
            let request_id = self.completion_request;
            let server = self.spec.name.clone();
            let text = self.cmd.clone();
            let events = self.events_tx.clone();
            if let Ok(response) =
                client.request_async("complete", json!({"server": server, "text": text}))
            {
                thread::spawn(move || {
                    let suggestions = response
                        .recv_timeout(Duration::from_secs(6))
                        .ok()
                        .and_then(Result::ok)
                        .and_then(|value| value.as_array().cloned())
                        .map(|items| {
                            items
                                .into_iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = events.send(CoreEvent::Completions {
                        server,
                        request_id,
                        suggestions,
                    });
                });
            }
        }
    }

    // ------------------------------------------------------------- search
    pub fn search_submit(&mut self) {
        if self.search != self.last_query || self.matches.is_empty() {
            self.last_query = self.search.clone();
            self.run_search();
        } else {
            self.search_step(1);
        }
    }

    fn run_search(&mut self) {
        self.matches = if self.search.is_empty() {
            Vec::new()
        } else {
            self.log.find_all(&self.search)
        };
        self.match_index = 0;
        if self.search.is_empty() {
            self.search_status.clear();
        } else {
            self.jump_to_match();
        }
    }

    fn jump_to_match(&mut self) {
        match self.matches.get(self.match_index) {
            Some(&line) => {
                self.scroll_to = Some(line);
                self.search_status = format!("{} of {}", self.match_index + 1, self.matches.len());
            }
            None => self.search_status = "no matches".to_string(),
        }
    }

    pub fn search_step(&mut self, delta: isize) {
        if self.search != self.last_query {
            self.search_submit();
            return;
        }
        let n = self.matches.len() as isize;
        if n == 0 {
            if !self.search.is_empty() {
                self.search_status = "no matches".to_string();
            }
            return;
        }
        self.match_index = (self.match_index as isize + delta).rem_euclid(n) as usize;
        self.jump_to_match();
    }

    // ------------------------------------------------------- properties
    pub fn reload_properties(&mut self) {
        let rows = if let Some(client) = &self.remote_client {
            client
                .request(
                    "get_properties",
                    json!({"server": self.spec.name}),
                    Duration::from_secs(4),
                )
                .ok()
                .and_then(|value| value.as_array().cloned())
                .map(|items| {
                    items
                        .into_iter()
                        .filter_map(|item| {
                            let pair = item.as_array()?;
                            Some((
                                pair.first()?.as_str()?.to_string(),
                                pair.get(1)?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            read_properties(&self.cwd().join("server.properties"))
        };
        self.props = Some(rows);
    }

    pub fn save_properties(&self, manager: &dyn ServerControl) -> PanelEvent {
        let rows = self.props.clone().unwrap_or_default();
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "save_properties",
                    json!({"server": self.spec.name, "properties": rows}),
                    Duration::from_secs(5),
                )
                .map(|value| {
                    value
                        .get("scheduled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .map_err(std::io::Error::other)
        } else {
            manager.save_properties(&self.spec.name, &rows)
        };
        match result {
            Ok(scheduled) => PanelEvent::Message {
                title: if scheduled {
                    "Scheduled".into()
                } else {
                    "Saved".into()
                },
                text: if scheduled {
                    "server.properties changes will be applied when the server stops.".into()
                } else {
                    "server.properties updated.".into()
                },
            },
            Err(err) => PanelEvent::Message {
                title: "Couldn't save".into(),
                text: format!("Couldn't write server.properties: {err}"),
            },
        }
    }

    // ---------------------------------------------------------- mods/plugins
    pub fn reload_mod_list(&mut self, kind: &str) {
        let entries = if let Some(client) = &self.remote_client {
            client
                .request(
                    "list_mods",
                    json!({"server": self.spec.name, "kind": kind}),
                    Duration::from_secs(4),
                )
                .ok()
                .and_then(|value| value.as_array().cloned())
                .map(|items| {
                    items
                        .into_iter()
                        .filter_map(|item| {
                            Some(ModEntry {
                                name: item.get("name")?.as_str()?.to_string(),
                                enabled: item.get("enabled")?.as_bool()?,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            list_mod_entries(self.cwd(), kind)
        };
        match kind {
            "mods" if self.mods.is_some() => self.mods = Some(entries),
            "plugins" if self.plugins.is_some() => self.plugins = Some(entries),
            _ => {}
        }
    }

    /// Toggle one entry immediately or schedule it for the server’s next stop.
    pub fn toggle_mod(
        &mut self,
        kind: &str,
        name: &str,
        enable: bool,
        manager: &dyn ServerControl,
    ) -> Option<PanelEvent> {
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "toggle_mod",
                    json!({"server": self.spec.name, "kind": kind, "mod": name, "enabled": enable}),
                    Duration::from_secs(5),
                )
                .map(|value| {
                    value
                        .get("scheduled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .map_err(std::io::Error::other)
        } else {
            manager.toggle_mod(&self.spec.name, kind, name, enable)
        };
        let scheduled = matches!(result, Ok(true));
        let event = match result {
            Ok(scheduled) if scheduled => Some(PanelEvent::Message {
                title: "Scheduled".into(),
                text: format!(
                    "{name} will be {} when the server stops.",
                    if enable { "enabled" } else { "disabled" }
                ),
            }),
            Ok(_) => None,
            Err(err) => Some(PanelEvent::Message {
                title: "Couldn't toggle".into(),
                text: format!("Couldn't toggle {name}: {err}"),
            }),
        };
        self.reload_mod_list(kind);
        if scheduled {
            let entries = match kind {
                "mods" => self.mods.as_mut(),
                "plugins" => self.plugins.as_mut(),
                _ => None,
            };
            if let Some(entry) =
                entries.and_then(|items| items.iter_mut().find(|entry| entry.name == name))
            {
                entry.enabled = enable;
            }
        }
        event
    }

    // ----------------------------------------------------------- commands
    pub fn send_command(&mut self, manager: &dyn ServerControl) {
        if self.cmd.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.cmd);
        self.history.push(text.clone());
        self.history_pos = self.history.len();
        self.append_log(&format!("> {text}"));
        self.completions.clear();
        manager.send(&self.spec.name, &text);
    }

    fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = self.history_pos.saturating_sub(1);
        self.cmd = self.history[self.history_pos].clone();
    }

    fn history_next(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = (self.history_pos + 1).min(self.history.len());
        self.cmd = self
            .history
            .get(self.history_pos)
            .cloned()
            .unwrap_or_default();
    }

    // ------------------------------------------------------------- drawing
    pub fn ui(&mut self, ui: &mut Ui, manager: &dyn ServerControl) -> Vec<PanelEvent> {
        let mut events = Vec::new();
        let name = self.spec.name.clone();
        if self.has_side_panel() {
            egui::SidePanel::right(egui::Id::new(("side", &name)))
                .resizable(true)
                .default_width(360.0)
                .min_width(240.0)
                .show_inside(ui, |ui| self.side_ui(ui, manager, &mut events));
        }
        egui::TopBottomPanel::top(egui::Id::new(("controls", &name)))
            .show_inside(ui, |ui| self.controls_ui(ui, manager, &mut events));
        egui::TopBottomPanel::bottom(egui::Id::new(("console", &name)))
            .show_inside(ui, |ui| self.console_ui(ui, manager));
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let highlight = if self.search.is_empty() {
                None
            } else {
                self.matches.get(self.match_index).copied()
            };
            let scroll_to = self.scroll_to.take();
            log::show(
                ui,
                egui::Id::new(("log", &name)),
                &self.log,
                self.color,
                highlight,
                scroll_to,
            );
        });
        events
    }

    fn controls_ui(
        &mut self,
        ui: &mut Ui,
        manager: &dyn ServerControl,
        events: &mut Vec<PanelEvent>,
    ) {
        let name = self.spec.name.clone();
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Start").clicked() {
                manager.start(&name);
            }
            if ui.button("Stop").clicked() {
                manager.stop_background(&name, STOP_TIMEOUT);
            }
            if ui.button("Restart").clicked() {
                manager.restart_background(&name);
            }
            if ui.button("Reload").clicked() {
                manager.send_background(&name, "/reload");
            }
            if ui.button("Force kill").clicked() {
                events.push(PanelEvent::ConfirmKill);
            }
            if ui.button("Open server folder").clicked() {
                events.push(PanelEvent::OpenFolder(self.cwd().to_path_buf()));
            }
            ui.add_space(8.0);
            ui.label("Status:");
            let (text, color) = self.status_text();
            ui.label(RichText::new(text).strong().color(color));
            let resources = self.resources_text();
            if !resources.is_empty() {
                ui.label(RichText::new(resources).color(theme::MUTED));
            }
            let companion = self.companion_text();
            if !companion.is_empty() {
                ui.label(RichText::new(companion).color(theme::MUTED));
            }
            let tps = self.ticks.tps();
            if tps.len() > 1 {
                widgets::tps_graph(ui, &tps);
            }
        });

        if let Some(path) = self.crash_report.clone() {
            let button =
                egui::Button::new(RichText::new("View crash report").color(Color32::WHITE))
                    .fill(theme::ERROR);
            if ui.add(button).clicked() {
                events.push(PanelEvent::ShowCrash(path));
            }
        }

        ui.horizontal(|ui| {
            let search = TextEdit::singleline(&mut self.search)
                .hint_text("Search log... Enter for next match")
                .desired_width((ui.available_width() - 190.0).max(120.0));
            let response = ui.add(search);
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.search_submit();
                response.request_focus();
            }
            if ui.button("Prev").clicked() {
                self.search_step(-1);
            }
            if ui.button("Next").clicked() {
                self.search_step(1);
            }
            ui.label(&self.search_status);
        });
        ui.add_space(2.0);
    }

    fn console_ui(&mut self, ui: &mut Ui, manager: &dyn ServerControl) {
        ui.add_space(2.0);
        let id = egui::Id::new(("cmd", &self.spec.name));
        let had_focus = ui.memory(|m| m.has_focus(id));
        // Keys the text box would otherwise swallow (Tab moves focus away).
        if had_focus {
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                self.history_prev();
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                self.history_next();
            }
            if !self.completions.is_empty()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab))
            {
                self.cmd = self.completions[0].clone();
                self.completions.clear();
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.completions.clear();
            }
        }
        if !self.completions.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Tab:").color(theme::MUTED));
                let mut picked = None;
                for suggestion in self.completions.iter().take(10) {
                    if ui.small_button(suggestion).clicked() {
                        picked = Some(suggestion.clone());
                    }
                }
                if let Some(text) = picked {
                    self.cmd = text;
                    self.completions.clear();
                }
            });
        }
        let edit = TextEdit::singleline(&mut self.cmd)
            .id(id)
            .hint_text("Type a console command and hit Enter...")
            .desired_width(f32::INFINITY);
        let response = ui.add(edit);
        if response.changed() {
            self.request_completion();
        }
        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.send_command(manager);
            response.request_focus();
        }
        ui.add_space(2.0);
    }

    fn side_ui(&mut self, ui: &mut Ui, manager: &dyn ServerControl, events: &mut Vec<PanelEvent>) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.props.is_some() {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.heading("server.properties");
                        ui.horizontal(|ui| {
                            if ui.button("Reload server.properties").clicked() {
                                self.reload_properties();
                            }
                            if ui.button("Save server.properties").clicked() {
                                events.push(self.save_properties(manager));
                            }
                        });
                        if let Some(rows) = &mut self.props {
                            egui::ScrollArea::vertical()
                                .max_height(240.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    egui::Grid::new(("props", &self.spec.name))
                                        .num_columns(2)
                                        .striped(true)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new("Key").strong());
                                            ui.label(RichText::new("Value").strong());
                                            ui.end_row();
                                            for (key, value) in rows.iter_mut() {
                                                ui.label(key.as_str());
                                                ui.add(
                                                    TextEdit::singleline(value)
                                                        .desired_width(f32::INFINITY),
                                                );
                                                ui.end_row();
                                            }
                                        });
                                });
                        }
                    });
                }
                for kind in ["mods", "plugins"] {
                    self.mod_group_ui(ui, kind, manager, events);
                }
            });
    }

    fn mod_group_ui(
        &mut self,
        ui: &mut Ui,
        kind: &str,
        manager: &dyn ServerControl,
        events: &mut Vec<PanelEvent>,
    ) {
        let entries = match kind {
            "mods" => self.mods.clone(),
            _ => self.plugins.clone(),
        };
        let Some(entries) = entries else { return };
        let mut toggled: Option<(String, bool)> = None;
        let mut reload = false;
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.heading(kind);
            ui.label("Changes apply now when stopped, or on the next stop when running.");
            egui::ScrollArea::vertical()
                .max_height(200.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for entry in &entries {
                        let mut enabled = entry.enabled;
                        if ui.checkbox(&mut enabled, &entry.name).changed() {
                            toggled = Some((entry.name.clone(), enabled));
                        }
                    }
                });
            if ui.button("Reload").clicked() {
                reload = true;
            }
        });
        if let Some((name, enable)) = toggled {
            events.extend(self.toggle_mod(kind, &name, enable, manager));
        }
        if reload {
            self.reload_mod_list(kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ServerManager;
    use std::fs;
    use std::sync::mpsc::channel;

    fn panel_in(dir: &Path) -> ServerPanel {
        let (tx, _rx) = channel();
        ServerPanel::new(
            ServerSpec::new("T", &["bash", "./run.sh"], dir.to_str().unwrap()),
            tx,
        )
    }

    fn info(running: bool, ready: bool, pending: Option<i32>) -> ServerInfo {
        ServerInfo {
            running,
            ready,
            pending_exit_code: pending,
            started_at: 0.0,
        }
    }

    #[test]
    fn status_wording_and_colours_match_the_python_gui() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        assert_eq!(p.status_text(), ("stopped".into(), theme::MUTED));
        p.set_status(&info(true, false, None));
        assert_eq!(p.status_text(), ("starting...".into(), theme::WARN));
        p.set_status(&info(true, true, None));
        assert_eq!(p.status_text(), ("running".into(), theme::OK));
        p.set_status(&info(false, true, Some(137)));
        assert_eq!(p.status_text(), ("CRASHED (code 137)".into(), theme::ERROR));
    }

    #[test]
    fn resources_and_companion_lines_format_like_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        assert_eq!(p.resources_text(), "");
        p.usage = Some(Usage::Sample {
            cpu_percent: 12.34,
            mem_mb: 2048.4,
        });
        assert_eq!(p.resources_text(), "CPU  12.3%  RAM    2048 MB");
        p.usage = Some(Usage::Unavailable);
        assert_eq!(p.resources_text(), "resource monitoring unavailable here");
        assert_eq!(p.companion_text(), "");
        p.set_tick(12.34, 19.96);
        p.set_players(vec!["Steve".into(), "Alex".into()], 2, 20);
        assert_eq!(
            p.companion_text(),
            "MSPT  12.3  TPS 20.0  Players 2/20: Steve, Alex"
        );
        p.companion_disconnected();
        assert_eq!(p.companion_text(), "");
    }

    #[test]
    fn search_runs_steps_wraps_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        for i in 0..35 {
            p.append_log(&format!(
                "line {i} {}",
                if i % 10 == 0 { "NEEDLE" } else { "hay" }
            ));
        }
        p.search = "needle".into();
        p.search_submit();
        assert_eq!(p.search_status, "1 of 4");
        assert_eq!(p.scroll_to.take(), Some(0));
        p.search_submit();
        assert_eq!(p.search_status, "2 of 4");
        assert_eq!(p.scroll_to.take(), Some(10));
        p.search_step(-1);
        p.search_step(-1);
        assert_eq!(p.search_status, "4 of 4", "wraps backwards past the first");
        p.search = "zzz".into();
        p.search_submit();
        assert_eq!(p.search_status, "no matches");
        p.search.clear();
        p.search_submit();
        assert_eq!(p.search_status, "");
    }

    #[test]
    fn command_history_walks_back_and_forward_and_echoes_into_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        let (tx, _rx) = channel();
        let manager = ServerManager::new(tx);
        p.cmd = "list".into();
        p.send_command(&manager);
        p.cmd = "say hi".into();
        p.send_command(&manager);
        assert_eq!(p.cmd, "");
        assert_eq!(p.log.get(1).unwrap().plain, "> say hi");
        p.history_prev();
        assert_eq!(p.cmd, "say hi");
        p.history_prev();
        p.history_prev();
        assert_eq!(p.cmd, "list", "stops at the oldest entry");
        p.history_next();
        p.history_next();
        assert_eq!(p.cmd, "", "past the newest is a blank line");
    }

    #[test]
    fn stale_completion_answers_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        p.cmd = "/gam".into();
        p.request_completion(); // id 1 (no companion connected: answer never comes)
        p.apply_completion(0, vec!["/stale".into()]);
        assert!(p.completions.is_empty());
        p.apply_completion(1, vec!["/gamemode".into(), "/gamerule".into()]);
        assert_eq!(p.completions, ["/gamemode", "/gamerule"]);
        p.cmd.clear();
        p.request_completion();
        assert!(
            p.completions.is_empty(),
            "clearing the box clears the suggestions"
        );
    }

    #[test]
    fn properties_save_uses_the_shared_manager() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("server.properties"),
            "# c\npvp=true\nmotd=Hi\n",
        )
        .unwrap();
        let mut p = panel_in(dir.path());
        assert_eq!(p.props.as_ref().unwrap().len(), 2);
        p.props.as_mut().unwrap()[0].1 = "false".into();

        let manager = ServerManager::new(std::sync::mpsc::channel().0);
        manager.load(vec![p.spec.clone()]);
        p.running = true;
        assert!(
            matches!(p.save_properties(&manager), PanelEvent::Message { ref title, .. } if title == "Saved")
        );
        assert!(fs::read_to_string(dir.path().join("server.properties"))
            .unwrap()
            .contains("pvp=false"));

        p.running = false;
        assert!(
            matches!(p.save_properties(&manager), PanelEvent::Message { ref title, .. } if title == "Saved")
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("server.properties")).unwrap(),
            "# c\npvp=false\nmotd=Hi\n"
        );
    }

    #[test]
    fn mods_toggle_uses_the_shared_manager_and_tracks_disk() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("mods")).unwrap();
        fs::write(dir.path().join("mods/a.jar"), "x").unwrap();
        let mut p = panel_in(dir.path());

        let manager = ServerManager::new(std::sync::mpsc::channel().0);
        manager.load(vec![p.spec.clone()]);
        p.running = true;
        assert!(p.toggle_mod("mods", "a.jar", false, &manager).is_none());
        assert!(dir.path().join("mods/a.jar.disabled").is_file());

        p.running = false;
        assert!(p.toggle_mod("mods", "a.jar", false, &manager).is_none());
        assert!(dir.path().join("mods/a.jar.disabled").is_file());
        assert!(!p.mods.as_ref().unwrap()[0].enabled);
    }

    #[test]
    fn side_panel_sections_follow_the_files_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = panel_in(dir.path());
        assert!(!p.has_side_panel());
        fs::write(dir.path().join("server.properties"), "a=1\n").unwrap();
        fs::create_dir(dir.path().join("plugins")).unwrap();
        p.refresh_sections();
        assert!(p.props.is_some() && p.plugins.is_some() && p.mods.is_none());
        assert!(p.has_side_panel());
    }
}
