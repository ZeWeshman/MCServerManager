//! Per-tab state and behaviour for the server panes and the playit pane.
//! (Drawing is in `ui`; anything that needs threads or modals returns an
//! outcome for the app to carry out.)

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use crate::net::client::NetworkClient;
use serde_json::{json, Value};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::core::{
    list_mod_entries, read_properties, render_sparkline, toggle_mod_entry, write_properties,
    CompanionClient, CoreEvent, ModEntry, ServerControl, ServerInfo, ServerSpec, TickHistory,
    Usage,
};

use super::action::Section;
use super::input::LineInput;
use super::log::LogView;
use super::modal::{Modal, ValueEditModal};
use super::toast::Toasts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneFocus {
    Console,
    Search,
    Section(Section),
}

pub struct PropsSection {
    pub expanded: bool,
    pub rows: Vec<(String, String)>,
    pub row: usize,
    pub col: usize,
    pub scroll: usize,
    /// `Some` while a number is being nudged with the arrow keys.
    pub numeric: Option<NumericEdit>,
}

pub struct NumericEdit {
    pub row: usize,
    pub col: usize,
    pub original: String,
}

pub struct ModsSection {
    pub expanded: bool,
    pub entries: Vec<ModEntry>,
    pub cursor: usize,
    pub scroll: usize,
}

impl ModsSection {
    fn load(cwd: &Path, kind: &str) -> Self {
        Self {
            expanded: false,
            entries: list_mod_entries(cwd, kind),
            cursor: 0,
            scroll: 0,
        }
    }
}

/// What a key press asks the app to do beyond updating the pane itself.
pub enum PaneOutcome {
    None,
    Modal(Modal),
}

pub struct PaneCtx<'a> {
    pub manager: &'a dyn ServerControl,
    pub toasts: &'a mut Toasts,
}

pub struct ServerPane {
    pub spec: ServerSpec,
    pub log: LogView,
    pub running: bool,
    pub ready: bool,
    pub pending_exit: Option<i32>,
    pub usage: Option<Usage>,
    pub focus: PaneFocus,
    pub cmd: LineInput,
    pub search: LineInput,
    pub search_matches: Vec<usize>,
    pub search_index: usize,
    pub search_status: String,
    last_search_query: String,
    pub crash_report: Option<PathBuf>,
    pub props: Option<PropsSection>,
    pub mods: Option<ModsSection>,
    pub plugins: Option<ModsSection>,
    // companion mod
    companion: Option<CompanionClient>,
    remote_client: Option<Arc<NetworkClient>>,
    remote_features: Option<(bool, bool, bool)>,
    remote_companion_connected: bool,
    events_tx: Sender<CoreEvent>,
    pub crash_report_content: Option<String>,
    pub mspt: Option<f64>,
    pub tps: Option<f64>,
    pub players: Option<(Vec<String>, i64, i64)>,
    pub history: TickHistory,
    completion_candidates: Vec<String>,
    completion_request: u64,
}

impl ServerPane {
    pub fn new(spec: ServerSpec, tx: Sender<CoreEvent>) -> Self {
        Self::build(spec, tx, true, None)
    }

    /// Construct a pane for a remote backend. Companion connections are
    /// owned by the backend process, not duplicated in this frontend.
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
        let mut pane = Self {
            spec,
            log: LogView::default(),
            running: false,
            ready: false,
            pending_exit: None,
            usage: None,
            focus: PaneFocus::Console,
            cmd: LineInput::new("Console command, Enter to send, Tab to complete..."),
            search: LineInput::new("Search log... Enter for next match"),
            search_matches: Vec::new(),
            search_index: 0,
            search_status: String::new(),
            last_search_query: String::new(),
            crash_report: None,
            crash_report_content: None,
            props: None,
            mods: None,
            plugins: None,
            companion,
            remote_client,
            remote_features: None,
            remote_companion_connected: false,
            events_tx: tx,
            mspt: None,
            tps: None,
            players: None,
            history: TickHistory::default(),
            completion_candidates: Vec::new(),
            completion_request: 0,
        };
        pane.refresh_sections();
        pane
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

    pub fn cwd(&self) -> &Path {
        Path::new(&self.spec.cwd)
    }

    /// Stop background work (the companion client) before dropping the pane.
    pub fn shutdown(&self) {
        if let Some(companion) = &self.companion {
            companion.stop();
        }
    }

    /// Show/hide the properties/mods/plugins sections to match what exists
    /// on disk right now (a fresh server only gets its `server.properties`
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
                let props = PropsSection {
                    expanded: false,
                    rows: Vec::new(),
                    row: 0,
                    col: 0,
                    scroll: 0,
                    numeric: None,
                };
                self.props = Some(props);
                self.reload_properties();
            }
        } else {
            self.props = None;
        }
        let cwd = PathBuf::from(&self.spec.cwd);
        if has_mods {
            if self.mods.is_none() {
                self.mods = Some(ModsSection::load(&cwd, "mods"));
                self.reload_mod_list(Section::Mods);
            }
        } else {
            self.mods = None;
        }
        if has_plugins {
            if self.plugins.is_none() {
                self.plugins = Some(ModsSection::load(&cwd, "plugins"));
                self.reload_mod_list(Section::Plugins);
            }
        } else {
            self.plugins = None;
        }
        if let PaneFocus::Section(section) = self.focus {
            if !self.has_section(section) {
                self.focus = PaneFocus::Console;
            }
        }
    }

    pub fn has_section(&self, section: Section) -> bool {
        match section {
            Section::Props => self.props.is_some(),
            Section::Mods => self.mods.is_some(),
            Section::Plugins => self.plugins.is_some(),
        }
    }

    pub fn is_expanded(&self, section: Section) -> bool {
        match section {
            Section::Props => self.props.as_ref().is_some_and(|s| s.expanded),
            Section::Mods => self.mods.as_ref().is_some_and(|s| s.expanded),
            Section::Plugins => self.plugins.as_ref().is_some_and(|s| s.expanded),
        }
    }

    fn set_expanded(&mut self, section: Section, expanded: bool) {
        match section {
            Section::Props => self.props.iter_mut().for_each(|s| s.expanded = expanded),
            Section::Mods => self.mods.iter_mut().for_each(|s| s.expanded = expanded),
            Section::Plugins => self.plugins.iter_mut().for_each(|s| s.expanded = expanded),
        }
    }

    /// Expand/collapse one section (mouse click or keyboard).
    pub fn toggle_section(&mut self, section: Section) {
        if !self.has_section(section) {
            return;
        }
        let expand = !self.is_expanded(section);
        self.set_expanded(section, expand);
        if expand {
            self.focus = PaneFocus::Section(section);
        } else if self.focus == PaneFocus::Section(section) {
            self.focus = PaneFocus::Console;
        }
    }

    /// F4: step through the available sections (expanding each in turn,
    /// collapsing the previous one), then back to the console.
    pub fn cycle_sections(&mut self) {
        let order: Vec<Section> = [Section::Props, Section::Mods, Section::Plugins]
            .into_iter()
            .filter(|s| self.has_section(*s))
            .collect();
        let next = match self.focus {
            PaneFocus::Section(current) => order
                .iter()
                .position(|s| *s == current)
                .and_then(|i| order.get(i + 1))
                .copied(),
            _ => order.first().copied(),
        };
        for section in &order {
            self.set_expanded(*section, false);
        }
        match next {
            Some(section) => {
                self.set_expanded(section, true);
                self.focus = PaneFocus::Section(section);
            }
            None => self.focus = PaneFocus::Console,
        }
    }

    // --------------------------------------------------------- status
    pub fn append_log(&mut self, line: &str) {
        let dropped = self.log.push(line);
        if dropped > 0 {
            self.search_matches = self
                .search_matches
                .iter()
                .filter_map(|&i| i.checked_sub(dropped))
                .collect();
            self.search_index = self
                .search_index
                .min(self.search_matches.len().saturating_sub(1));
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
            self.crash_report_content = None;
        } else {
            self.usage = None;
        }
        if info.ready || self.remote_client.is_none() {
            self.refresh_sections();
        }
    }

    /// "CRASHED (code N)" / "running" / "starting..." / "stopped".
    pub fn status_text(&self) -> (String, StatusKind) {
        if let Some(code) = self.pending_exit {
            (format!("CRASHED (code {code})"), StatusKind::Crashed)
        } else if self.running && self.ready {
            ("running".to_string(), StatusKind::Running)
        } else if self.running {
            ("starting...".to_string(), StatusKind::Starting)
        } else {
            ("stopped".to_string(), StatusKind::Stopped)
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

    // ------------------------------------------------------ companion
    pub fn companion_connected(&self) -> bool {
        self.remote_companion_connected
            || self
                .companion
                .as_ref()
                .is_some_and(CompanionClient::connected)
    }

    pub fn set_tick(&mut self, mspt: f64, tps: f64) {
        self.mspt = Some(mspt);
        self.tps = Some(tps);
        self.history.record(mspt, tps);
    }

    pub fn set_players(&mut self, online: Vec<String>, count: i64, max: i64) {
        self.players = Some((online, count, max));
    }

    pub fn companion_connected_event(&mut self) {
        self.remote_companion_connected = true;
    }

    pub fn companion_disconnected(&mut self) {
        self.remote_companion_connected = false;
        self.mspt = None;
        self.tps = None;
        self.players = None;
        self.history.clear();
    }

    pub fn companion_text(&self) -> String {
        let (Some(mspt), Some(tps)) = (self.mspt, self.tps) else {
            return String::new();
        };
        let mut text = format!("MSPT {mspt:5.1}  TPS {tps:4.1}");
        if !self.history.is_empty() {
            text.push_str(&format!(
                "  {}",
                render_sparkline(&self.history.tps(), 0.0, 20.0)
            ));
        }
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

    fn request_completion(&mut self) {
        let text = self.cmd.value();
        if text.is_empty() {
            return;
        }
        // Repeated Tab with the text unchanged (it's exactly one of the
        // candidates already filled in) cycles to the next candidate
        // instead of asking again - shell-style completion.
        if let Some(pos) = self.completion_candidates.iter().position(|c| *c == text) {
            let next = (pos + 1) % self.completion_candidates.len();
            let value = self.completion_candidates[next].clone();
            self.cmd.set_value(&value);
            return;
        }
        self.completion_request += 1;
        if let Some(companion) = &self.companion {
            companion.request_completions(&text, self.completion_request);
        } else if let Some(client) = &self.remote_client {
            let request_id = self.completion_request;
            let server = self.spec.name.clone();
            let events = self.events_tx.clone();
            if let Ok(response) =
                client.request_async("complete", json!({"server": server, "text": text}))
            {
                std::thread::spawn(move || {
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

    pub fn apply_completion(&mut self, request_id: u64, suggestions: Vec<String>) {
        if request_id != self.completion_request {
            return; // a newer Tab press superseded this answer
        }
        if let Some(first) = suggestions.first() {
            let value = first.clone();
            self.cmd.set_value(&value);
        }
        self.completion_candidates = suggestions;
    }

    // --------------------------------------------------------- search
    pub fn search_submit(&mut self) {
        let query = self.search.value();
        if query != self.last_search_query || self.search_matches.is_empty() {
            self.last_search_query = query.clone();
            self.run_search(&query);
        } else {
            self.search_step(1);
        }
    }

    fn run_search(&mut self, query: &str) {
        if query.is_empty() {
            self.search_matches.clear();
            self.search_index = 0;
            self.search_status.clear();
            return;
        }
        let needle = query.to_lowercase();
        self.search_matches = self
            .log
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.plain.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        self.search_index = 0;
        self.jump_to_match();
    }

    fn jump_to_match(&mut self) {
        let Some(&index) = self.search_matches.get(self.search_index) else {
            self.search_status = "no matches".to_string();
            return;
        };
        self.log.jump_to_line(index);
        self.search_status = format!("{}/{}", self.search_index + 1, self.search_matches.len());
    }

    pub fn search_step(&mut self, delta: isize) {
        let n = self.search_matches.len() as isize;
        if n == 0 {
            return;
        }
        self.search_index = (self.search_index as isize + delta).rem_euclid(n) as usize;
        self.jump_to_match();
    }

    /// The line to highlight as the current search hit, if any.
    pub fn current_match(&self) -> Option<usize> {
        self.search_matches.get(self.search_index).copied()
    }

    // ------------------------------------------------------ properties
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
        if let Some(props) = &mut self.props {
            props.row = props.row.min(rows.len().saturating_sub(1));
            props.rows = rows;
            props.numeric = None;
        }
    }

    pub fn save_properties(&mut self, toasts: &mut Toasts) {
        if self.running {
            toasts.warn(format!(
                "{} is running; stop it before editing properties.",
                self.spec.name
            ));
            return;
        }
        let Some(props) = &self.props else { return };
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "save_properties",
                    json!({"server": self.spec.name, "properties": props.rows}),
                    Duration::from_secs(5),
                )
                .map(|_| ())
                .map_err(std::io::Error::other)
        } else {
            write_properties(&self.cwd().join("server.properties"), &props.rows)
        };
        match result {
            Ok(()) => toasts.info(format!("{} server.properties saved.", self.spec.name)),
            Err(err) => toasts.error(format!("Couldn't save server.properties: {err}")),
        }
    }

    /// Enter / double-click on the selected properties cell: toggle booleans,
    /// start numeric nudging, or open the text editor.
    pub fn activate_props_cell(&mut self, toasts: &mut Toasts) -> PaneOutcome {
        let Some(props) = &mut self.props else {
            return PaneOutcome::None;
        };
        let (row, col) = (props.row, props.col);
        let Some(pair) = props.rows.get_mut(row) else {
            return PaneOutcome::None;
        };
        let current = if col == 0 {
            pair.0.clone()
        } else {
            pair.1.clone()
        };
        let lowered = current.to_lowercase();
        if lowered == "true" || lowered == "false" {
            let flipped = if lowered == "true" { "false" } else { "true" }.to_string();
            if col == 0 {
                pair.0 = flipped
            } else {
                pair.1 = flipped
            }
            return PaneOutcome::None;
        }
        if is_integer(&current) {
            props.numeric = Some(NumericEdit {
                row,
                col,
                original: current,
            });
            toasts.push(
                "Up/Down to adjust, Enter to confirm, Esc to cancel.",
                super::toast::Severity::Info,
                3.0,
            );
            return PaneOutcome::None;
        }
        PaneOutcome::Modal(Modal::ValueEdit(ValueEditModal {
            label: format!("Edit {}", pair.0),
            input: LineInput::with_value("", &current),
            server: self.spec.name.clone(),
            row,
            col,
        }))
    }

    pub fn set_props_cell(&mut self, row: usize, col: usize, value: String) {
        if let Some(pair) = self.props.as_mut().and_then(|p| p.rows.get_mut(row)) {
            if col == 0 {
                pair.0 = value
            } else {
                pair.1 = value
            }
        }
    }

    fn nudge_number(&mut self, delta: i128) {
        let Some(props) = &mut self.props else { return };
        let Some(edit) = &props.numeric else { return };
        let Some(pair) = props.rows.get_mut(edit.row) else {
            return;
        };
        let cell = if edit.col == 0 {
            &mut pair.0
        } else {
            &mut pair.1
        };
        if let Ok(value) = cell.parse::<i128>() {
            *cell = (value + delta).max(0).to_string();
        }
    }

    // ------------------------------------------------------- mods/plugins
    fn mods_section(&mut self, section: Section) -> Option<&mut ModsSection> {
        match section {
            Section::Mods => self.mods.as_mut(),
            Section::Plugins => self.plugins.as_mut(),
            Section::Props => None,
        }
    }

    pub fn reload_mod_list(&mut self, section: Section) {
        let cwd = PathBuf::from(&self.spec.cwd);
        let entries = if let Some(client) = &self.remote_client {
            client
                .request(
                    "list_mods",
                    json!({"server": self.spec.name, "kind": section.kind()}),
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
            list_mod_entries(&cwd, section.kind())
        };
        if let Some(list) = self.mods_section(section) {
            list.entries = entries;
            list.cursor = list.cursor.min(list.entries.len().saturating_sub(1));
        }
    }

    pub fn toggle_mod(&mut self, section: Section, index: usize, toasts: &mut Toasts) {
        let running = self.running;
        let server = self.spec.name.clone();
        let cwd = PathBuf::from(&self.spec.cwd);
        let Some((name, enable)) = self.mods_section(section).and_then(|list| {
            list.entries
                .get(index)
                .map(|entry| (entry.name.clone(), !entry.enabled))
        }) else {
            return;
        };
        if running {
            toasts.warn(format!(
                "{server} is running; stop it before toggling {}.",
                section.kind()
            ));
            return;
        }
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "toggle_mod",
                    json!({
                        "server": server, "kind": section.kind(), "mod": name, "enabled": enable
                    }),
                    Duration::from_secs(5),
                )
                .map(|_| ())
                .map_err(std::io::Error::other)
        } else {
            toggle_mod_entry(&cwd, section.kind(), &name, enable)
        };
        match result {
            Ok(()) => {
                if let Some(list) = self.mods_section(section) {
                    if let Some(entry) = list.entries.get_mut(index) {
                        entry.enabled = enable;
                    }
                }
                toasts.info(format!(
                    "{name} {}.",
                    if enable { "enabled" } else { "disabled" }
                ));
            }
            Err(err) => toasts.error(format!("Couldn't toggle {name}: {err}")),
        }
    }

    // ------------------------------------------------------------- keys
    pub fn submit_console(&mut self, manager: &dyn ServerControl) {
        let text = self.cmd.value();
        if text.is_empty() {
            return;
        }
        self.cmd.remember(&text);
        self.append_log(&format!("> {text}"));
        self.log.to_bottom();
        manager.send(&self.spec.name, &text);
        self.cmd.clear();
    }

    pub fn handle_key(&mut self, key: KeyEvent, ctx: &mut PaneCtx<'_>) -> PaneOutcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // Log scrolling works from anywhere in the pane.
        match key.code {
            KeyCode::PageUp => {
                self.log.scroll_up(self.log.page());
                return PaneOutcome::None;
            }
            KeyCode::PageDown => {
                self.log.scroll_down(self.log.page());
                return PaneOutcome::None;
            }
            KeyCode::End if ctrl => {
                self.log.to_bottom();
                return PaneOutcome::None;
            }
            KeyCode::Home if ctrl => {
                self.log.to_top();
                return PaneOutcome::None;
            }
            KeyCode::Left if shift => {
                self.log.scroll_left(8);
                return PaneOutcome::None;
            }
            KeyCode::Right if shift => {
                self.log.scroll_right(8);
                return PaneOutcome::None;
            }
            _ => {}
        }

        match self.focus {
            PaneFocus::Console => match key.code {
                KeyCode::Enter => self.submit_console(ctx.manager),
                KeyCode::Tab => self.request_completion(),
                KeyCode::Up => self.cmd.history_prev(),
                KeyCode::Down => self.cmd.history_next(),
                _ => {
                    self.cmd.edit(&key);
                }
            },
            PaneFocus::Search => match key.code {
                KeyCode::Enter => self.search_submit(),
                KeyCode::Up => self.search_step(-1),
                KeyCode::Down => self.search_step(1),
                KeyCode::Esc => self.focus = PaneFocus::Console,
                _ => {
                    self.search.edit(&key);
                }
            },
            PaneFocus::Section(Section::Props) => return self.props_key(key, ctx),
            PaneFocus::Section(section) => self.mods_key(section, key, ctx),
        }
        PaneOutcome::None
    }

    fn collapse_focused(&mut self) {
        if let PaneFocus::Section(section) = self.focus {
            self.set_expanded(section, false);
        }
        self.focus = PaneFocus::Console;
    }

    fn props_key(&mut self, key: KeyEvent, ctx: &mut PaneCtx<'_>) -> PaneOutcome {
        let numeric = self.props.as_ref().is_some_and(|p| p.numeric.is_some());
        if numeric {
            match key.code {
                KeyCode::Up => self.nudge_number(1),
                KeyCode::Down => self.nudge_number(-1),
                KeyCode::Enter => {
                    if let Some(p) = &mut self.props {
                        p.numeric = None;
                    }
                }
                KeyCode::Esc => {
                    let edit = self.props.as_mut().and_then(|p| p.numeric.take());
                    if let Some(edit) = edit {
                        self.set_props_cell(edit.row, edit.col, edit.original);
                    }
                }
                _ => {}
            }
            return PaneOutcome::None;
        }
        let Some(props) = &mut self.props else {
            return PaneOutcome::None;
        };
        match key.code {
            KeyCode::Up => props.row = props.row.saturating_sub(1),
            KeyCode::Down => props.row = (props.row + 1).min(props.rows.len().saturating_sub(1)),
            KeyCode::Left => props.col = 0,
            KeyCode::Right => props.col = 1,
            KeyCode::Enter => return self.activate_props_cell(ctx.toasts),
            KeyCode::Char('r') => self.reload_properties(),
            KeyCode::Char('s') => self.save_properties(ctx.toasts),
            KeyCode::Esc => self.collapse_focused(),
            _ => {}
        }
        PaneOutcome::None
    }

    fn mods_key(&mut self, section: Section, key: KeyEvent, ctx: &mut PaneCtx<'_>) {
        let Some(list) = self.mods_section(section) else {
            return;
        };
        let last = list.entries.len().saturating_sub(1);
        match key.code {
            KeyCode::Up => list.cursor = list.cursor.saturating_sub(1),
            KeyCode::Down => list.cursor = (list.cursor + 1).min(last),
            KeyCode::Char(' ') | KeyCode::Enter => {
                let index = list.cursor;
                self.toggle_mod(section, index, ctx.toasts);
            }
            KeyCode::Char('r') => self.reload_mod_list(section),
            KeyCode::Esc => self.collapse_focused(),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Crashed,
    Running,
    Starting,
    Stopped,
}

fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// The playit tab: just a log and its buttons.
pub struct PlayitPane {
    pub log: LogView,
}

impl PlayitPane {
    pub fn new() -> Self {
        Self {
            log: LogView::default(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::PageUp | KeyCode::Up => self.log.scroll_up(if key.code == KeyCode::Up {
                1
            } else {
                self.log.page()
            }),
            KeyCode::PageDown | KeyCode::Down => {
                self.log.scroll_down(if key.code == KeyCode::Down {
                    1
                } else {
                    self.log.page()
                })
            }
            KeyCode::End => self.log.to_bottom(),
            KeyCode::Home => self.log.to_top(),
            KeyCode::Left if shift || ctrl => self.log.scroll_left(8),
            KeyCode::Right if shift || ctrl => self.log.scroll_right(8),
            _ => {}
        }
    }
}

impl Default for PlayitPane {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn pane_in(dir: &Path) -> ServerPane {
        let (tx, _rx) = channel();
        ServerPane::new(
            ServerSpec::new("T", &["bash", "./run.sh"], dir.to_str().unwrap()),
            tx,
        )
    }

    fn lines(pane: &mut ServerPane, n: usize) {
        for i in 0..n {
            pane.append_log(&format!(
                "line {i} {}",
                if i % 10 == 0 { "NEEDLE" } else { "hay" }
            ));
        }
    }

    #[test]
    fn search_runs_then_steps_and_wraps() {
        let dir = tempfile::tempdir().unwrap();
        let mut pane = pane_in(dir.path());
        lines(&mut pane, 35);
        pane.search.set_value("needle");
        pane.search_submit();
        assert_eq!(pane.search_status, "1/4");
        assert_eq!(pane.current_match(), Some(0));
        pane.search_submit();
        assert_eq!(pane.search_status, "2/4");
        pane.search_step(-1);
        pane.search_step(-1);
        assert_eq!(
            pane.search_status, "4/4",
            "wraps backwards past the first match"
        );
        pane.search.set_value("zzz");
        pane.search_submit();
        assert_eq!(pane.search_status, "no matches");
        pane.search.set_value("");
        pane.search_submit();
        assert_eq!(pane.search_status, "");
    }

    #[test]
    fn status_text_matches_the_python_wording() {
        let dir = tempfile::tempdir().unwrap();
        let mut pane = pane_in(dir.path());
        let info = |running, ready, pending| ServerInfo {
            running,
            ready,
            pending_exit_code: pending,
            started_at: 0.0,
        };
        assert_eq!(pane.status_text().0, "stopped");
        pane.set_status(&info(true, false, None));
        assert_eq!(pane.status_text().0, "starting...");
        pane.set_status(&info(true, true, None));
        assert_eq!(pane.status_text().0, "running");
        pane.set_status(&info(false, true, Some(137)));
        assert_eq!(pane.status_text().0, "CRASHED (code 137)");
    }

    #[test]
    fn companion_line_formats_like_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let mut pane = pane_in(dir.path());
        assert_eq!(pane.companion_text(), "");
        pane.set_tick(12.34, 19.96);
        pane.set_players(vec!["Steve".into(), "Alex".into()], 2, 20);
        assert_eq!(
            pane.companion_text(),
            "MSPT  12.3  TPS 20.0  Players 2/20: Steve, Alex"
        );
        pane.set_players(vec![], 0, 20);
        assert!(pane.companion_text().ends_with("Players 0/20: none"));
        pane.companion_disconnected();
        assert_eq!(pane.companion_text(), "");
    }

    #[test]
    fn properties_toggle_numbers_and_save_rules() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("server.properties"),
            "pvp=true\nmax-players=20\nmotd=Hi\n",
        )
        .unwrap();
        let mut pane = pane_in(dir.path());
        let mut toasts = Toasts::default();
        pane.props.as_mut().unwrap().col = 1;

        // boolean flips in place
        assert!(matches!(
            pane.activate_props_cell(&mut toasts),
            PaneOutcome::None
        ));
        assert_eq!(pane.props.as_ref().unwrap().rows[0].1, "false");

        // numbers enter nudge mode; Esc restores the original
        pane.props.as_mut().unwrap().row = 1;
        assert!(matches!(
            pane.activate_props_cell(&mut toasts),
            PaneOutcome::None
        ));
        pane.nudge_number(1);
        pane.nudge_number(1);
        assert_eq!(pane.props.as_ref().unwrap().rows[1].1, "22");
        pane.nudge_number(-100);
        assert_eq!(
            pane.props.as_ref().unwrap().rows[1].1,
            "0",
            "never goes negative"
        );
        let edit = pane.props.as_mut().unwrap().numeric.take().unwrap();
        pane.set_props_cell(edit.row, edit.col, edit.original);
        assert_eq!(pane.props.as_ref().unwrap().rows[1].1, "20");

        // text opens the editor modal
        pane.props.as_mut().unwrap().row = 2;
        assert!(matches!(
            pane.activate_props_cell(&mut toasts),
            PaneOutcome::Modal(Modal::ValueEdit(_))
        ));

        // saving refuses while running, works when stopped
        pane.running = true;
        pane.save_properties(&mut toasts);
        assert!(
            std::fs::read_to_string(dir.path().join("server.properties"))
                .unwrap()
                .contains("pvp=true")
        );
        pane.running = false;
        pane.save_properties(&mut toasts);
        assert!(
            std::fs::read_to_string(dir.path().join("server.properties"))
                .unwrap()
                .contains("pvp=false")
        );
    }

    #[test]
    fn mods_toggle_only_while_stopped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("mods")).unwrap();
        std::fs::write(dir.path().join("mods/a.jar"), b"x").unwrap();
        let mut pane = pane_in(dir.path());
        let mut toasts = Toasts::default();
        pane.running = true;
        pane.toggle_mod(Section::Mods, 0, &mut toasts);
        assert!(dir.path().join("mods/a.jar").is_file());
        pane.running = false;
        pane.toggle_mod(Section::Mods, 0, &mut toasts);
        assert!(dir.path().join("mods/a.jar.disabled").is_file());
        assert!(!pane.mods.as_ref().unwrap().entries[0].enabled);
    }

    #[test]
    fn f4_cycles_through_existing_sections_then_back_to_console() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.properties"), "a=1\n").unwrap();
        std::fs::create_dir(dir.path().join("plugins")).unwrap();
        let mut pane = pane_in(dir.path());
        pane.cycle_sections();
        assert_eq!(pane.focus, PaneFocus::Section(Section::Props));
        pane.cycle_sections();
        assert_eq!(pane.focus, PaneFocus::Section(Section::Plugins));
        assert!(!pane.is_expanded(Section::Props) && pane.is_expanded(Section::Plugins));
        pane.cycle_sections();
        assert_eq!(pane.focus, PaneFocus::Console);
        assert!(!pane.is_expanded(Section::Plugins));
    }

    #[test]
    fn stale_completion_answers_are_ignored_and_tab_cycles_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let mut pane = pane_in(dir.path());
        pane.cmd.set_value("/gam");
        pane.request_completion(); // no companion: answer is requested (id 1)
        pane.apply_completion(0, vec!["/stale".into()]);
        assert_eq!(pane.cmd.value(), "/gam");
        pane.apply_completion(1, vec!["/gamemode".into(), "/gamerule".into()]);
        assert_eq!(pane.cmd.value(), "/gamemode");
        pane.request_completion();
        assert_eq!(pane.cmd.value(), "/gamerule");
        pane.request_completion();
        assert_eq!(pane.cmd.value(), "/gamemode");
    }
}
