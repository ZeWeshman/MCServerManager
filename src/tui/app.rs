//! Application state and behaviour: routes core events, key presses and
//! mouse clicks to the right pane/modal. No drawing happens here.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use crate::net::client::{NetworkClient, RemoteServerManager};
use serde_json::json;

use crate::core::{
    find_latest_crash_report, notify, save_config, servers_from_config, Config, CoreEvent,
    PlayitManager, ServerControl, ServerEntry, ServerManager, ServerType, STOP_ALL_TIMEOUT,
    STOP_TIMEOUT,
};

use super::action::{contains, Action, Hit, Section, WheelTarget};
use super::input::LineInput;
use super::modal::{
    ConfirmAction, ConfirmModal, CrashModal, ManageModal, Modal, ServerEditModal, ValueEditModal,
};
use super::pane::{PaneCtx, PaneFocus, PaneOutcome, PlayitPane, ServerPane};
use super::toast::{Severity, Toasts};

const DOUBLE_CLICK: Duration = Duration::from_millis(450);

pub struct App {
    pub cfg: Config,
    pub cfg_path: PathBuf,
    pub manager: Arc<dyn ServerControl>,
    remote_manager: Option<Arc<RemoteServerManager>>,
    remote_client: Option<Arc<NetworkClient>>,
    pub playit: PlayitManager,
    pub tx: Sender<CoreEvent>,
    rx: Receiver<CoreEvent>,
    pub playit_pane: PlayitPane,
    pub panes: Vec<ServerPane>,
    /// 0 is the playit tab; server panes follow.
    pub active: usize,
    pub broadcast: LineInput,
    pub broadcast_focus: bool,
    pub modals: Vec<Modal>,
    pub toasts: Toasts,
    pub subtitle: String,
    pub should_quit: bool,
    pub quitting: bool,
    quit_done: Arc<AtomicBool>,
    pub term_flag: Arc<AtomicBool>,
    pub dirty: bool,
    /// The terminal hung up; stop drawing, shut servers down, exit.
    pub terminal_gone: bool,
    // filled in by the renderer
    pub hits: Vec<Hit>,
    pub wheel: Vec<(Rect, WheelTarget)>,
    pub cursor: Option<Position>,
    /// Current pointer position, used by the renderer for hover feedback.
    pub hover: Option<Position>,
    pub modal_hit_start: usize,
    last_click: Option<(Instant, u16, u16)>,
}

enum ModalOutcome {
    None,
    Close,
    Confirm(ConfirmAction),
    SaveValue {
        server: String,
        row: usize,
        col: usize,
        value: String,
    },
    SaveServer,
    ManageAdd,
    ManageEdit,
    ManageRemove,
}

impl App {
    pub fn new(cfg_path: PathBuf, cfg: Config) -> Self {
        let (tx, rx) = channel();
        let local = Arc::new(ServerManager::new(tx.clone()));
        local.load(servers_from_config(&cfg));
        let manager: Arc<dyn ServerControl> = local;
        Self::build(cfg_path, cfg, manager, tx, rx, None, None)
    }

    /// Connect this TUI to an already-running shared backend. Initial
    /// connection and config fetch happen before the terminal UI starts.
    pub fn new_remote(cfg_path: PathBuf, url: &str, token: Option<&str>) -> Result<Self, String> {
        let client = Arc::new(NetworkClient::connect(url, token)?);
        Self::new_remote_client(cfg_path, client)
    }

    pub fn new_remote_client(
        cfg_path: PathBuf,
        client: Arc<NetworkClient>,
    ) -> Result<Self, String> {
        let value = client.request("get_config", json!({}), Duration::from_secs(5))?;
        let cfg: Config = serde_json::from_value(value).map_err(|error| error.to_string())?;
        let (tx, rx) = channel();
        let remote = RemoteServerManager::new(client.clone(), cfg.clone(), tx.clone());
        let manager: Arc<dyn ServerControl> = remote.clone();
        Ok(Self::build(
            cfg_path,
            cfg,
            manager,
            tx,
            rx,
            Some(remote),
            Some(client),
        ))
    }

    fn build(
        cfg_path: PathBuf,
        cfg: Config,
        manager: Arc<dyn ServerControl>,
        tx: Sender<CoreEvent>,
        rx: Receiver<CoreEvent>,
        remote_manager: Option<Arc<RemoteServerManager>>,
        remote_client: Option<Arc<NetworkClient>>,
    ) -> Self {
        let mut app = Self {
            manager,
            remote_manager,
            remote_client,
            playit: PlayitManager::new(tx.clone()),
            tx,
            rx,
            cfg,
            cfg_path,
            playit_pane: PlayitPane::new(),
            panes: Vec::new(),
            active: 0,
            broadcast: LineInput::new("Broadcast a command to every running server..."),
            broadcast_focus: false,
            modals: Vec::new(),
            toasts: Toasts::default(),
            subtitle: "Ready".to_string(),
            should_quit: false,
            quitting: false,
            quit_done: Arc::new(AtomicBool::new(false)),
            term_flag: Arc::new(AtomicBool::new(false)),
            dirty: true,
            terminal_gone: false,
            hits: Vec::new(),
            wheel: Vec::new(),
            cursor: None,
            hover: None,
            modal_hit_start: 0,
            last_click: None,
        };
        app.rebuild_panes();
        app
    }

    // ------------------------------------------------------------ panes
    /// (Re)create the server tabs from the config. Tabs whose server is
    /// unchanged keep their log and state.
    pub fn rebuild_panes(&mut self) {
        let specs = servers_from_config(&self.cfg);
        self.manager.load(specs.clone());
        let mut old = std::mem::take(&mut self.panes);
        let mut next = Vec::with_capacity(specs.len());
        for spec in specs {
            match old
                .iter()
                .position(|p| p.spec.name == spec.name && p.spec.cwd == spec.cwd)
            {
                Some(pos) => {
                    let mut pane = old.remove(pos);
                    pane.spec = spec;
                    next.push(pane);
                }
                None => next.push(if self.remote_manager.is_some() {
                    ServerPane::new_remote(
                        spec,
                        self.tx.clone(),
                        self.remote_client
                            .as_ref()
                            .expect("remote client exists")
                            .clone(),
                    )
                } else {
                    ServerPane::new(spec, self.tx.clone())
                }),
            }
        }
        for gone in old {
            gone.shutdown();
        }
        self.panes = next;
        for name in self.manager.names() {
            self.refresh_status(&name);
        }
        self.active = self.active.min(self.panes.len());
        self.refresh_subtitle();
        self.dirty = true;
    }

    fn pane_index(&self, name: &str) -> Option<usize> {
        self.panes.iter().position(|p| p.spec.name == name)
    }

    fn active_pane(&mut self) -> Option<&mut ServerPane> {
        match self.active {
            0 => None,
            i => self.panes.get_mut(i - 1),
        }
    }

    fn active_name(&self) -> Option<String> {
        match self.active {
            0 => None,
            i => self.panes.get(i - 1).map(|p| p.spec.name.clone()),
        }
    }

    fn refresh_status(&mut self, name: &str) {
        let Some(info) = self.manager.info(name) else {
            return;
        };
        if let Some(i) = self.pane_index(name) {
            self.panes[i].set_status(&info);
        }
        self.refresh_subtitle();
    }

    fn refresh_subtitle(&mut self) {
        let crashed: Vec<String> = self
            .panes
            .iter()
            .filter_map(|p| {
                p.pending_exit
                    .map(|code| format!("{} (code {code})", p.spec.name))
            })
            .collect();
        self.subtitle = if crashed.is_empty() {
            "Ready".to_string()
        } else {
            format!("ATTENTION: {}", crashed.join(", "))
        };
    }

    // ------------------------------------------------------ core events
    /// Drain background events and timers. Call once per loop iteration.
    pub fn pump(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.on_core_event(event);
            self.dirty = true;
        }
        if self.term_flag.swap(false, Ordering::SeqCst) {
            self.dispatch(Action::Quit);
        }
        if self.quitting && self.quit_done.load(Ordering::SeqCst) {
            self.should_quit = true;
        }
        if self.toasts.expire() {
            self.dirty = true;
        }
    }

    pub fn on_core_event(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Log { server, line } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].append_log(&line);
                }
            }
            CoreEvent::Status { server } => self.refresh_status(&server),
            CoreEvent::Crash { server, code } => self.on_crash(&server, code),
            CoreEvent::PlayitLog(line) => {
                self.playit_pane.log.push(&line);
            }
            CoreEvent::CompanionConnected { server } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].companion_connected_event();
                }
            }
            CoreEvent::CompanionDisconnected { server } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].companion_disconnected();
                }
            }
            CoreEvent::Tick { server, mspt, tps } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].set_tick(mspt, tps);
                }
            }
            CoreEvent::Players {
                server,
                online,
                count,
                max,
            } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].set_players(online, count, max);
                }
            }
            CoreEvent::Completions {
                server,
                request_id,
                suggestions,
            } => {
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].apply_completion(request_id, suggestions);
                }
            }
            CoreEvent::ConfigChanged => {
                if let Some(remote) = &self.remote_manager {
                    self.cfg = remote.config();
                    self.rebuild_panes();
                }
            }
            CoreEvent::Resources { server, usage } => {
                if let Some(i) = self.pane_index(&server) {
                    if self.panes[i].running {
                        self.panes[i].usage = usage;
                    }
                }
            }
        }
    }

    fn on_crash(&mut self, server: &str, code: i32) {
        self.refresh_status(server);
        self.toasts.push(
            format!("{server} exited with code {code} - see its tab."),
            Severity::Error,
            10.0,
        );
        notify(
            "Minecraft server crashed",
            &format!("{server} exited with code {code}"),
        );
        let started_at = self.manager.info(server).map_or(0.0, |i| i.started_at);
        if let Some(client) = &self.remote_client {
            let report = client
                .request(
                    "get_crash_report",
                    json!({"server": server}),
                    Duration::from_secs(4),
                )
                .ok();
            if let Some(i) = self.pane_index(server) {
                self.panes[i].crash_report = report.as_ref().and_then(|value| {
                    value
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .map(PathBuf::from)
                });
                self.panes[i].crash_report_content = report.and_then(|value| {
                    value
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
            }
        } else if let Some(i) = self.pane_index(server) {
            self.panes[i].crash_report = find_latest_crash_report(self.panes[i].cwd(), started_at);
            self.panes[i].crash_report_content = None;
        }
    }

    // ------------------------------------------------------------- input
    pub fn on_paste(&mut self, text: &str) {
        self.dirty = true;
        if let Some(modal) = self.modals.last_mut() {
            match modal {
                Modal::ValueEdit(v) => v.input.insert_str(text),
                Modal::ServerEdit(s) => {
                    let focus = s.focus;
                    s.fields[focus].insert_str(text);
                }
                _ => {}
            }
        } else if self.broadcast_focus {
            self.broadcast.insert_str(text);
        } else if let Some(pane) = self.active_pane() {
            match pane.focus {
                PaneFocus::Console => pane.cmd.insert_str(text),
                PaneFocus::Search => pane.search.insert_str(text),
                PaneFocus::Section(_) => {}
            }
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.dirty = true;
        if !self.modals.is_empty() {
            self.modal_key(key);
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        match key.code {
            KeyCode::Char('q') if ctrl => return self.dispatch(Action::Quit),
            KeyCode::Char('c') if ctrl => return self.toasts.info("Press Ctrl+Q to quit."),
            KeyCode::F(1) => return self.dispatch(Action::Help),
            KeyCode::F(2) => return self.dispatch(Action::Manage),
            KeyCode::Char('m') if ctrl => return self.dispatch(Action::Manage),
            KeyCode::Char('n') if ctrl => return self.step_tab(1),
            KeyCode::Char('p') if ctrl => return self.step_tab(-1),
            KeyCode::Right if alt => return self.step_tab(1),
            KeyCode::Left if alt => return self.step_tab(-1),
            KeyCode::Char('t') if ctrl => return self.dispatch(Action::FocusBroadcast),
            _ => {}
        }

        if self.broadcast_focus {
            match key.code {
                KeyCode::Enter => self.broadcast_submit(),
                KeyCode::Esc => self.broadcast_focus = false,
                _ => {
                    self.broadcast.edit(&key);
                }
            }
            return;
        }

        if self.active == 0 {
            let action = match key.code {
                KeyCode::F(5) => Some(Action::PlayitStart),
                KeyCode::F(6) => Some(Action::PlayitStop),
                KeyCode::F(7) => Some(Action::PlayitRestart),
                KeyCode::F(8) => Some(Action::PlayitStatus),
                KeyCode::F(9) => Some(Action::PlayitAttach),
                KeyCode::F(10) => Some(Action::PlayitDetach),
                _ => None,
            };
            match action {
                Some(action) => self.dispatch(action),
                None => self.playit_pane.handle_key(key),
            }
            return;
        }

        let action = match key.code {
            KeyCode::F(5) => Some(Action::Start),
            KeyCode::F(6) => Some(Action::Stop),
            KeyCode::F(7) => Some(Action::Restart),
            KeyCode::F(8) => Some(Action::McReload),
            KeyCode::F(9) => Some(Action::Kill),
            KeyCode::Char('o') if ctrl => Some(Action::OpenFolder),
            KeyCode::F(3) => Some(Action::FocusSearch),
            KeyCode::Char('f') if ctrl => Some(Action::FocusSearch),
            KeyCode::Char('e') if ctrl => Some(Action::ShowCrashReport),
            KeyCode::F(4) => Some(Action::CycleSections),
            _ => None,
        };
        if let Some(action) = action {
            return self.dispatch(action);
        }

        let Some(index) = self.active.checked_sub(1) else {
            return;
        };
        let outcome = {
            let mut ctx = PaneCtx {
                manager: self.manager.as_ref(),
                toasts: &mut self.toasts,
            };
            match self.panes.get_mut(index) {
                Some(pane) => pane.handle_key(key, &mut ctx),
                None => PaneOutcome::None,
            }
        };
        if let PaneOutcome::Modal(modal) = outcome {
            self.modals.push(modal);
        }
    }

    fn step_tab(&mut self, delta: isize) {
        let count = self.panes.len() + 1;
        self.active = (self.active as isize + delta).rem_euclid(count as isize) as usize;
        self.broadcast_focus = false;
    }

    fn broadcast_submit(&mut self) {
        let text = self.broadcast.value();
        if text.is_empty() {
            return;
        }
        let mut sent = 0;
        for name in self.manager.names() {
            if self.manager.info(&name).is_some_and(|i| i.running) {
                self.manager.send(&name, &text);
                sent += 1;
            }
        }
        self.broadcast.clear();
        if sent == 0 {
            self.toasts.warn("No servers are running.");
        } else {
            self.toasts.info(format!(
                "Sent to {sent} server{}.",
                if sent == 1 { "" } else { "s" }
            ));
        }
    }

    // ------------------------------------------------------------ mouse
    pub fn on_mouse(&mut self, event: MouseEvent) {
        self.dirty = true;
        match event.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => {
                let position = Position::new(event.column, event.row);
                if self.hover != Some(position) {
                    self.hover = Some(position);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let first = if self.modals.is_empty() {
                    0
                } else {
                    self.modal_hit_start
                };
                let hit = self
                    .hits
                    .iter()
                    .skip(first)
                    .rev()
                    .find(|h| contains(h.rect, event.column, event.row))
                    .cloned();
                let Some(hit) = hit else { return };
                let now = Instant::now();
                let double = self.last_click.is_some_and(|(t, x, y)| {
                    now.duration_since(t) < DOUBLE_CLICK && x == event.column && y == event.row
                });
                self.last_click = Some((now, event.column, event.row));
                let is_cell = matches!(hit.action, Action::PropsCell { .. });
                self.dispatch(hit.action);
                if double && is_cell {
                    self.activate_props_cell();
                }
            }
            MouseEventKind::ScrollUp => self.wheel_scroll(event, 3),
            MouseEventKind::ScrollDown => self.wheel_scroll(event, -3),
            _ => {}
        }
    }

    fn wheel_scroll(&mut self, event: MouseEvent, delta: isize) {
        let target = self
            .wheel
            .iter()
            .rev()
            .find(|(rect, _)| contains(*rect, event.column, event.row))
            .map(|(_, t)| *t);
        match target {
            Some(WheelTarget::Log) => {
                let step = delta.unsigned_abs();
                let log = match self.active {
                    0 => Some(&mut self.playit_pane.log),
                    i => self.panes.get_mut(i - 1).map(|p| &mut p.log),
                };
                if let Some(log) = log {
                    if delta > 0 {
                        log.scroll_up(step)
                    } else {
                        log.scroll_down(step)
                    }
                }
            }
            Some(WheelTarget::Props(visible)) => {
                if let Some(pane) = self
                    .active
                    .checked_sub(1)
                    .and_then(|i| self.panes.get_mut(i))
                {
                    if let Some(props) = pane.props.as_mut() {
                        let max_scroll = props.rows.len().saturating_sub(visible);
                        props.scroll = if delta > 0 {
                            props.scroll.saturating_sub(delta as usize)
                        } else {
                            (props.scroll + delta.unsigned_abs()).min(max_scroll)
                        };
                        props.row = props.scroll.min(props.rows.len().saturating_sub(1));
                    }
                }
            }
            Some(WheelTarget::Mods(section, visible)) => {
                if let Some(pane) = self
                    .active
                    .checked_sub(1)
                    .and_then(|i| self.panes.get_mut(i))
                {
                    let list = match section {
                        Section::Mods => pane.mods.as_mut(),
                        Section::Plugins => pane.plugins.as_mut(),
                        Section::Props => None,
                    };
                    if let Some(list) = list {
                        let max_scroll = list.entries.len().saturating_sub(visible);
                        list.scroll = if delta > 0 {
                            list.scroll.saturating_sub(delta as usize)
                        } else {
                            (list.scroll + delta.unsigned_abs()).min(max_scroll)
                        };
                        list.cursor = list.scroll.min(list.entries.len().saturating_sub(1));
                    }
                }
            }
            Some(WheelTarget::CrashText) => {
                if let Some(Modal::CrashReport(c)) = self.modals.last_mut() {
                    c.scroll_by(-delta);
                }
            }
            _ => {}
        }
    }

    fn activate_props_cell(&mut self) {
        let index = match self.active.checked_sub(1) {
            Some(i) => i,
            None => return,
        };
        let outcome = match self.panes.get_mut(index) {
            Some(pane) => pane.activate_props_cell(&mut self.toasts),
            None => PaneOutcome::None,
        };
        if let PaneOutcome::Modal(modal) = outcome {
            self.modals.push(modal);
        }
    }

    /// The terminal went away (SSH dropped, window closed). Treat it like a
    /// quit request: stop servers gracefully rather than orphan them.
    pub fn terminal_lost(&mut self) {
        if self.terminal_gone {
            return;
        }
        self.terminal_gone = true;
        self.quit();
    }

    // --------------------------------------------------------- actions
    fn in_background(&self, job: impl FnOnce(Arc<dyn ServerControl>, String) + Send + 'static) {
        if let Some(name) = self.active_name() {
            let manager = self.manager.clone();
            thread::spawn(move || job(manager, name));
        }
    }

    pub fn dispatch(&mut self, action: Action) {
        self.dirty = true;
        if matches!(
            action,
            Action::ModalButton(_) | Action::ModalRow(_) | Action::ModalField(_)
        ) {
            return self.modal_click(action);
        }
        match action {
            Action::SelectTab(i) => {
                self.active = i.min(self.panes.len());
                self.broadcast_focus = false;
            }
            Action::Start => self.in_background(|m, n| m.start(&n)),
            Action::Stop => self.in_background(|m, n| m.stop(&n, STOP_TIMEOUT)),
            Action::Restart => self.in_background(|m, n| m.restart(&n)),
            Action::McReload => self.in_background(|m, n| m.send(&n, "/reload")),
            Action::Kill => {
                if let Some(name) = self.active_name() {
                    self.modals.push(Modal::Confirm(ConfirmModal {
                        message: format!("Force-kill {name} without a graceful stop?\nUnsaved world data may be lost."),
                        confirm_label: "Force kill".to_string(),
                        yes_selected: false,
                        action: ConfirmAction::KillServer(name),
                    }));
                }
            }
            Action::ShowCrashReport => self.show_crash_report(),
            Action::OpenFolder => {
                let local = self
                    .remote_client
                    .as_ref()
                    .is_none_or(|client| client.is_local_backend());
                if let Some(pane) = self.active_pane() {
                    match crate::core::open_or_copy_server_folder(pane.cwd(), local) {
                        Ok(crate::core::FolderAction::OpenedTmuxPane) => {
                            self.toasts.info("Opened server folder in a new tmux pane")
                        }
                        Ok(crate::core::FolderAction::CopiedPath) => {
                            self.toasts.info("Server folder path copied to clipboard")
                        }
                        Err(error) => self.toasts.error(error),
                    }
                }
            }
            Action::FocusSearch => {
                self.broadcast_focus = false;
                if let Some(pane) = self.active_pane() {
                    pane.focus = PaneFocus::Search;
                }
            }
            Action::FocusConsole => {
                self.broadcast_focus = false;
                if let Some(pane) = self.active_pane() {
                    pane.focus = PaneFocus::Console;
                }
            }
            Action::SearchPrev => {
                if let Some(pane) = self.active_pane() {
                    pane.search_step(-1);
                }
            }
            Action::SearchNext => {
                if let Some(pane) = self.active_pane() {
                    pane.search_step(1);
                }
            }
            Action::CycleSections => {
                self.broadcast_focus = false;
                if let Some(pane) = self.active_pane() {
                    pane.cycle_sections();
                }
            }
            Action::ToggleSection(section) => {
                self.broadcast_focus = false;
                if let Some(pane) = self.active_pane() {
                    pane.toggle_section(section);
                }
            }
            Action::PropsReload => {
                if let Some(pane) = self.active_pane() {
                    pane.reload_properties();
                }
            }
            Action::PropsSave => {
                let index = self.active.checked_sub(1);
                if let Some(pane) = index.and_then(|i| self.panes.get_mut(i)) {
                    pane.save_properties(self.manager.as_ref(), &mut self.toasts);
                }
            }
            Action::PropsCell { row, col } => {
                self.broadcast_focus = false;
                if let Some(pane) = self.active_pane() {
                    pane.focus = PaneFocus::Section(Section::Props);
                    if let Some(props) = &mut pane.props {
                        props.row = row;
                        props.col = col;
                    }
                }
            }
            Action::ModsReload(section) => {
                if let Some(pane) = self.active_pane() {
                    pane.reload_mod_list(section);
                }
            }
            Action::ModRow(section, index) => {
                self.broadcast_focus = false;
                let slot = self.active.checked_sub(1);
                if let Some(pane) = slot.and_then(|i| self.panes.get_mut(i)) {
                    pane.focus = PaneFocus::Section(section);
                    let list = if section == Section::Mods {
                        pane.mods.as_mut()
                    } else {
                        pane.plugins.as_mut()
                    };
                    if let Some(list) = list {
                        list.cursor = index;
                    }
                    pane.toggle_mod(section, index, self.manager.as_ref(), &mut self.toasts);
                }
            }
            Action::PlayitStart => self.playit_action("playit_start"),
            Action::PlayitStop => self.playit_action("playit_stop"),
            Action::PlayitRestart => self.playit_action("playit_restart"),
            Action::PlayitStatus => self.playit_action("playit_status"),
            Action::PlayitAttach => self.playit_action("playit_attach"),
            Action::PlayitDetach => self.playit_action("playit_detach"),
            Action::FocusBroadcast => self.broadcast_focus = true,
            Action::Quit => self.quit(),
            Action::Help => self.modals.push(Modal::Help),
            Action::Manage => self.modals.push(Modal::Manage(ManageModal {
                cursor: 0,
                changed: false,
            })),
            Action::ModalButton(_) | Action::ModalRow(_) | Action::ModalField(_) => {}
        }
    }

    fn show_crash_report(&mut self) {
        let Some(pane) = self.active_pane() else {
            return;
        };
        let Some(path) = pane.crash_report.clone() else {
            return;
        };
        if let Some(content) = pane.crash_report_content.clone() {
            let title = path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            self.modals
                .push(Modal::CrashReport(CrashModal::new(title, content)));
            return;
        }
        match std::fs::read(&path) {
            Ok(bytes) => {
                let title = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                self.modals.push(Modal::CrashReport(CrashModal::new(
                    title,
                    String::from_utf8_lossy(&bytes).into_owned(),
                )));
            }
            Err(err) => self
                .toasts
                .error(format!("Couldn't read crash report: {err}")),
        }
    }

    /// Ctrl+Q: stop every server gracefully, then exit. A second press
    /// while that is in progress force-kills whatever is left.
    fn quit(&mut self) {
        // A remote frontend does not own the shared server processes.
        if self.remote_client.is_some() {
            self.should_quit = true;
            return;
        }
        if self.quitting {
            let manager = self.manager.clone();
            thread::spawn(move || manager.force_kill_all());
            self.toasts.warn("Force-killing remaining servers...");
            return;
        }
        if !self.manager.any_running() {
            self.should_quit = true;
            return;
        }
        self.quitting = true;
        self.toasts
            .push("Stopping all servers before exit...", Severity::Info, 8.0);
        let manager = self.manager.clone();
        let done = self.quit_done.clone();
        thread::spawn(move || {
            manager.stop_all(STOP_ALL_TIMEOUT);
            done.store(true, Ordering::SeqCst);
        });
    }

    // ----------------------------------------------------------- modals
    fn value_outcome(v: &ValueEditModal) -> ModalOutcome {
        ModalOutcome::SaveValue {
            server: v.server.clone(),
            row: v.row,
            col: v.col,
            value: v.input.value(),
        }
    }

    fn modal_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let server_count = self.cfg.servers.len();
        let outcome = match self.modals.last_mut() {
            None => return,
            Some(Modal::Help) => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::F(1) | KeyCode::Char('q') => {
                    ModalOutcome::Close
                }
                _ => ModalOutcome::None,
            },
            Some(Modal::Confirm(c)) => match key.code {
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h' | 'l') => {
                    c.yes_selected = !c.yes_selected;
                    ModalOutcome::None
                }
                KeyCode::Char('y') => ModalOutcome::Confirm(c.action.clone()),
                KeyCode::Char('n') | KeyCode::Esc => ModalOutcome::Close,
                KeyCode::Enter if c.yes_selected => ModalOutcome::Confirm(c.action.clone()),
                KeyCode::Enter => ModalOutcome::Close,
                _ => ModalOutcome::None,
            },
            Some(Modal::ValueEdit(v)) => match key.code {
                KeyCode::Enter => Self::value_outcome(v),
                KeyCode::Esc => ModalOutcome::Close,
                _ => {
                    v.input.edit(&key);
                    ModalOutcome::None
                }
            },
            Some(Modal::ServerEdit(s)) => match key.code {
                KeyCode::Esc => ModalOutcome::Close,
                KeyCode::Char('s') if ctrl => ModalOutcome::SaveServer,
                KeyCode::Tab | KeyCode::Down => {
                    s.next_field();
                    ModalOutcome::None
                }
                KeyCode::BackTab | KeyCode::Up => {
                    s.prev_field();
                    ModalOutcome::None
                }
                KeyCode::Enter if s.focus + 1 == s.fields.len() => ModalOutcome::SaveServer,
                KeyCode::Enter => {
                    s.next_field();
                    ModalOutcome::None
                }
                _ => {
                    let focus = s.focus;
                    s.fields[focus].edit(&key);
                    ModalOutcome::None
                }
            },
            Some(Modal::Manage(m)) => match key.code {
                KeyCode::Up => {
                    m.cursor = m.cursor.saturating_sub(1);
                    ModalOutcome::None
                }
                KeyCode::Down => {
                    m.cursor = (m.cursor + 1).min(server_count.saturating_sub(1));
                    ModalOutcome::None
                }
                KeyCode::Char('a') => ModalOutcome::ManageAdd,
                KeyCode::Char('e') | KeyCode::Enter => ModalOutcome::ManageEdit,
                KeyCode::Char('d') | KeyCode::Delete => ModalOutcome::ManageRemove,
                KeyCode::Esc | KeyCode::Char('q') => ModalOutcome::Close,
                _ => ModalOutcome::None,
            },
            Some(Modal::CrashReport(c)) => {
                let page = c.viewport_h.saturating_sub(1).max(1) as isize;
                match key.code {
                    KeyCode::Up => c.scroll_by(-1),
                    KeyCode::Down => c.scroll_by(1),
                    KeyCode::PageUp => c.scroll_by(-page),
                    KeyCode::PageDown => c.scroll_by(page),
                    KeyCode::Home => c.scroll = 0,
                    KeyCode::End => c.scroll = c.max_scroll,
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        return self.apply_modal(ModalOutcome::Close)
                    }
                    _ => {}
                }
                ModalOutcome::None
            }
        };
        self.apply_modal(outcome);
    }

    fn modal_click(&mut self, action: Action) {
        let outcome = match (self.modals.last_mut(), action) {
            (Some(Modal::Confirm(c)), Action::ModalButton(0)) => {
                ModalOutcome::Confirm(c.action.clone())
            }
            (Some(Modal::ValueEdit(v)), Action::ModalButton(0)) => Self::value_outcome(v),
            (Some(Modal::ServerEdit(_)), Action::ModalButton(0)) => ModalOutcome::SaveServer,
            (Some(Modal::ServerEdit(s)), Action::ModalField(i)) => {
                s.focus = i.min(s.fields.len() - 1);
                ModalOutcome::None
            }
            (Some(Modal::Manage(_)), Action::ModalButton(0)) => ModalOutcome::ManageAdd,
            (Some(Modal::Manage(_)), Action::ModalButton(1)) => ModalOutcome::ManageEdit,
            (Some(Modal::Manage(_)), Action::ModalButton(2)) => ModalOutcome::ManageRemove,
            (Some(Modal::Manage(m)), Action::ModalRow(i)) => {
                m.cursor = i;
                ModalOutcome::None
            }
            (
                Some(
                    Modal::ValueEdit(_)
                    | Modal::Help
                    | Modal::Confirm(_)
                    | Modal::ServerEdit(_)
                    | Modal::Manage(_)
                    | Modal::CrashReport(_),
                ),
                Action::ModalButton(_),
            ) => ModalOutcome::Close,
            _ => ModalOutcome::None,
        };
        self.apply_modal(outcome);
    }

    fn apply_modal(&mut self, outcome: ModalOutcome) {
        match outcome {
            ModalOutcome::None => {}
            ModalOutcome::Close => self.close_top_modal(),
            ModalOutcome::Confirm(ConfirmAction::KillServer(name)) => {
                self.modals.pop();
                let manager = self.manager.clone();
                thread::spawn(move || manager.kill(&name));
            }
            ModalOutcome::SaveValue {
                server,
                row,
                col,
                value,
            } => {
                self.modals.pop();
                if let Some(i) = self.pane_index(&server) {
                    self.panes[i].set_props_cell(row, col, value);
                }
            }
            ModalOutcome::SaveServer => self.accept_server_edit(),
            ModalOutcome::ManageAdd => self.modals.push(Modal::ServerEdit(ServerEditModal::add())),
            ModalOutcome::ManageEdit => {
                let cursor = match self.modals.last() {
                    Some(Modal::Manage(m)) => m.cursor,
                    _ => return,
                };
                if let Some(entry) = self.cfg.servers.get(cursor) {
                    self.modals
                        .push(Modal::ServerEdit(ServerEditModal::edit(cursor, entry)));
                }
            }
            ModalOutcome::ManageRemove => {
                let remaining = self.cfg.servers.len();
                if let Some(Modal::Manage(m)) = self.modals.last_mut() {
                    if m.cursor < remaining {
                        self.cfg.servers.remove(m.cursor);
                        m.changed = true;
                        m.cursor = m.cursor.min(self.cfg.servers.len().saturating_sub(1));
                    }
                }
            }
        }
    }

    fn close_top_modal(&mut self) {
        if let Some(Modal::Manage(m)) = self.modals.pop() {
            if m.changed {
                self.persist_and_rebuild();
            }
        }
    }

    fn persist_and_rebuild(&mut self) {
        let result = if let Some(remote) = &self.remote_manager {
            remote.save_config(&self.cfg)
        } else {
            save_config(&self.cfg_path, &self.cfg).map_err(|error| error.to_string())
        };
        if let Err(err) = result {
            self.toasts.error(format!("Couldn't save config: {err}"));
        }
        self.rebuild_panes();
    }

    fn playit_action(&self, method: &str) {
        if let Some(client) = &self.remote_client {
            if let Ok(response) = client.request_async(method, json!({})) {
                thread::spawn(move || {
                    let _ = response.recv_timeout(Duration::from_secs(10));
                });
            }
        } else {
            match method {
                "playit_start" => self.playit.start(),
                "playit_stop" => self.playit.stop(),
                "playit_restart" => self.playit.restart(),
                "playit_status" => self.playit.status(),
                "playit_attach" => self.playit.attach(),
                "playit_detach" => self.playit.detach(),
                _ => {}
            }
        }
    }

    fn accept_server_edit(&mut self) {
        let Some(Modal::ServerEdit(s)) = self.modals.last() else {
            return;
        };
        let name = s.fields[0].value().trim().to_uppercase();
        let command: Vec<String> = s.fields[1]
            .value()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let cwd = s.fields[2].value().trim().to_string();
        let stop = Some(s.fields[3].value().trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "stop".into());
        let color = Some(s.fields[4].value().trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "#DDDDDD".into());
        let server_type = ServerType::parse_label(&s.fields[5].value());
        let index = s.index;

        if server_type.is_none() {
            self.toasts
                .error("Type must be auto, bare, horizon, server or proxy.");
            return;
        }
        let server_type = server_type.unwrap();

        if name.is_empty() || command.is_empty() || cwd.is_empty() {
            self.toasts
                .error("Name, command and directory are required.");
            return;
        }
        if self
            .cfg
            .servers
            .iter()
            .enumerate()
            .any(|(i, e)| e.name == name && Some(i) != index)
        {
            self.toasts.error(format!("{name} already exists."));
            return;
        }

        let target = match index {
            Some(i) => {
                let entry = &mut self.cfg.servers[i];
                entry.name = name;
                entry.command = command;
                entry.cwd = cwd;
                entry.stop_command = Some(stop);
                entry.color = Some(color);
                entry.server_type = server_type;
                i
            }
            None => {
                self.cfg.servers.push(ServerEntry {
                    name,
                    command,
                    cwd,
                    color: Some(color),
                    stop_command: Some(stop),
                    ready_pattern: None,
                    server_type,
                    extra: serde_json::Map::new(),
                });
                self.cfg.servers.len() - 1
            }
        };
        self.modals.pop();
        for modal in self.modals.iter_mut().rev() {
            if let Modal::Manage(m) = modal {
                m.changed = true;
                m.cursor = target;
                break;
            }
        }
    }
}
