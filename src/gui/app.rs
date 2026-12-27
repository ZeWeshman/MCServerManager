//! The application window: toolbar, tab per server, status bar, dialogs.

use std::path::PathBuf;
#[cfg(not(target_os = "windows"))]
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Context, FontId, RichText, TextEdit, TextStyle};

use crate::core::{
    find_latest_crash_report, notify, save_config, servers_from_config, Config, CoreEvent,
    PlayitManager, ServerControl, ServerEntry, ServerManager, STOP_ALL_TIMEOUT, STOP_TIMEOUT,
};

use crate::net::client::{NetworkClient, RemoteServerManager};
use serde_json::json;

use super::dialogs::{self, ConfirmAction, Dialog, EditDialog, Outcome};
use super::log::{self, LogBuffer};
use super::panel::{PanelEvent, ServerPanel};
use super::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Playit,
    Server(usize),
}

pub struct GuiApp {
    pub cfg: Config,
    cfg_path: PathBuf,
    pub manager: Arc<dyn ServerControl>,
    remote_manager: Option<Arc<RemoteServerManager>>,
    remote_client: Option<Arc<NetworkClient>>,
    server_paths_local: bool,
    playit: PlayitManager,
    tx: Sender<CoreEvent>,
    rx: Receiver<CoreEvent>,
    pub playit_log: LogBuffer,
    pub panels: Vec<ServerPanel>,
    pub active: Tab,
    pub broadcast: String,
    /// A transient status-bar message (crash notices) and when it expires.
    flash: Option<(String, Instant)>,
    pub dialogs: Vec<Dialog>,
    /// Set once it's fine for the window to actually close.
    allow_close: bool,
    quit_done: Arc<AtomicBool>,
    stopping_for_quit: bool,
    #[cfg(unix)]
    term_flag: Arc<AtomicBool>,
    styled: bool,
}

impl GuiApp {
    pub fn new(ctx: &Context, cfg_path: PathBuf, cfg: Config) -> Self {
        let (tx, rx) = Self::event_channels(ctx);
        let local = Arc::new(ServerManager::new(tx.clone()));
        local.start_resource_poller(Duration::from_secs(2));
        let manager: Arc<dyn ServerControl> = local;
        Self::build(ctx, cfg_path, cfg, manager, tx, rx, None, None, true)
    }

    /// Construct a GUI frontend connected to the shared backend daemon.
    pub fn new_remote_client(
        ctx: &Context,
        cfg_path: PathBuf,
        client: Arc<NetworkClient>,
        server_paths_local: bool,
    ) -> Result<Self, String> {
        let value = client.request("get_config", json!({}), Duration::from_secs(5))?;
        let cfg: Config = serde_json::from_value(value).map_err(|error| error.to_string())?;
        let (tx, rx) = Self::event_channels(ctx);
        let remote = RemoteServerManager::new(client.clone(), cfg.clone(), tx.clone());
        let manager: Arc<dyn ServerControl> = remote.clone();
        Ok(Self::build(
            ctx,
            cfg_path,
            cfg,
            manager,
            tx,
            rx,
            Some(remote),
            Some(client),
            server_paths_local,
        ))
    }

    fn event_channels(ctx: &Context) -> (Sender<CoreEvent>, Receiver<CoreEvent>) {
        // Core events arrive on a background thread; a forwarder wakes the UI
        // so output shows up immediately instead of on the next poll.
        let (tx, core_rx) = channel::<CoreEvent>();
        let (forward_tx, rx) = channel::<CoreEvent>();
        let repaint = ctx.clone();
        thread::Builder::new()
            .name("gui-events".into())
            .spawn(move || {
                for event in core_rx {
                    if forward_tx.send(event).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            })
            .ok();
        (tx, rx)
    }

    fn build(
        _ctx: &Context,
        cfg_path: PathBuf,
        cfg: Config,
        manager: Arc<dyn ServerControl>,
        tx: Sender<CoreEvent>,
        rx: Receiver<CoreEvent>,
        remote_manager: Option<Arc<RemoteServerManager>>,
        remote_client: Option<Arc<NetworkClient>>,
        server_paths_local: bool,
    ) -> Self {
        let playit = PlayitManager::new(tx.clone());
        #[cfg(unix)]
        let term_flag = {
            let flag = Arc::new(AtomicBool::new(false));
            for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
                let _ = signal_hook::flag::register(signal, flag.clone());
            }
            flag
        };
        let mut app = Self {
            cfg,
            cfg_path,
            manager,
            remote_manager,
            remote_client,
            server_paths_local,
            playit,
            tx,
            rx,
            playit_log: LogBuffer::default(),
            panels: Vec::new(),
            active: Tab::Playit,
            broadcast: String::new(),
            flash: None,
            dialogs: Vec::new(),
            allow_close: false,
            quit_done: Arc::new(AtomicBool::new(false)),
            stopping_for_quit: false,
            #[cfg(unix)]
            term_flag,
            styled: false,
        };
        app.rebuild_panels();
        app
    }

    /// True once a graceful/forced shutdown has begun (the window will close
    /// by itself when it finishes).
    pub fn is_closing(&self) -> bool {
        self.stopping_for_quit
    }

    /// Test hooks (the real triggers are the window close button and a
    /// terminal signal, neither of which a headless test can press).
    #[doc(hidden)]
    pub fn apply_outcome_for_test(&mut self, outcome: Outcome) {
        self.dialogs.push(Dialog::CloseRunning);
        let top = self.dialogs.len() - 1;
        self.apply_outcome(top, outcome);
    }

    #[doc(hidden)]
    pub fn request_close_for_test(&mut self) {
        #[cfg(unix)]
        self.term_flag.store(true, Ordering::SeqCst);
    }

    /// True once the app has decided the window may really close.
    pub fn close_allowed(&self) -> bool {
        self.allow_close
    }

    // ----------------------------------------------------------- panels
    /// (Re)create the server tabs from the config. Tabs whose server is
    /// unchanged keep their log and state.
    pub fn rebuild_panels(&mut self) {
        let specs = servers_from_config(&self.cfg);
        self.manager.load(specs.clone());
        let mut old = std::mem::take(&mut self.panels);
        let mut next = Vec::with_capacity(specs.len());
        for spec in specs {
            match old
                .iter()
                .position(|p| p.spec.name == spec.name && p.spec.cwd == spec.cwd)
            {
                Some(pos) => {
                    let mut panel = old.remove(pos);
                    panel.spec = spec;
                    next.push(panel);
                }
                None => next.push(if let Some(client) = &self.remote_client {
                    ServerPanel::new_remote(spec, self.tx.clone(), client.clone())
                } else {
                    ServerPanel::new(spec, self.tx.clone())
                }),
            }
        }
        for gone in old {
            gone.shutdown();
        }
        self.panels = next;
        for name in self.manager.names() {
            self.refresh_status(&name);
        }
        if let Tab::Server(i) = self.active {
            if i >= self.panels.len() {
                self.active = Tab::Playit;
            }
        }
    }

    fn panel_index(&self, name: &str) -> Option<usize> {
        self.panels.iter().position(|p| p.spec.name == name)
    }

    fn refresh_status(&mut self, name: &str) {
        let Some(info) = self.manager.info(name) else {
            return;
        };
        if let Some(i) = self.panel_index(name) {
            self.panels[i].set_status(&info);
        }
    }

    /// Status-bar text: transient notices first, then crash warnings.
    pub fn status_line(&self) -> (String, Color32) {
        if let Some((text, until)) = &self.flash {
            if Instant::now() < *until {
                return (text.clone(), theme::WARN);
            }
        }
        let crashed: Vec<String> = self
            .panels
            .iter()
            .filter_map(|p| {
                p.pending_exit
                    .map(|code| format!("{}({code})", p.spec.name))
            })
            .collect();
        if crashed.is_empty() {
            ("Ready.".to_string(), theme::MUTED)
        } else {
            (
                format!("ATTENTION: {} crashed", crashed.join(", ")),
                theme::ERROR,
            )
        }
    }

    // ----------------------------------------------------------- events
    pub fn drain_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.on_core_event(event);
        }
    }

    pub fn on_core_event(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Log { server, line } => {
                if let Some(i) = self.panel_index(&server) {
                    self.panels[i].append_log(&line);
                }
            }
            CoreEvent::Status { server } => self.refresh_status(&server),
            CoreEvent::Crash { server, code } => self.on_crash(&server, code),
            CoreEvent::PlayitLog(line) => {
                self.playit_log.push(&line);
            }
            CoreEvent::CompanionConnected { .. } => {}
            CoreEvent::CompanionDisconnected { server } => {
                if let Some(i) = self.panel_index(&server) {
                    self.panels[i].companion_disconnected();
                }
            }
            CoreEvent::Tick { server, mspt, tps } => {
                if let Some(i) = self.panel_index(&server) {
                    self.panels[i].set_tick(mspt, tps);
                }
            }
            CoreEvent::Players {
                server,
                online,
                count,
                max,
            } => {
                if let Some(i) = self.panel_index(&server) {
                    self.panels[i].set_players(online, count, max);
                }
            }
            CoreEvent::Completions {
                server,
                request_id,
                suggestions,
            } => {
                if let Some(i) = self.panel_index(&server) {
                    self.panels[i].apply_completion(request_id, suggestions);
                }
            }
            CoreEvent::ConfigChanged => {
                if let Some(remote) = &self.remote_manager {
                    self.cfg = remote.config();
                    self.rebuild_panels();
                }
            }
            CoreEvent::Resources { server, usage } => {
                if let Some(i) = self.panel_index(&server) {
                    if self.panels[i].running {
                        self.panels[i].usage = usage;
                    }
                }
            }
        }
    }

    fn on_crash(&mut self, server: &str, code: i32) {
        self.refresh_status(server);
        let started_at = self.manager.info(server).map_or(0.0, |i| i.started_at);
        if let Some(client) = &self.remote_client {
            let report = client
                .request(
                    "get_crash_report",
                    json!({"server": server}),
                    Duration::from_secs(4),
                )
                .ok();
            if let Some(i) = self.panel_index(server) {
                self.panels[i].crash_report = report.as_ref().and_then(|value| {
                    value
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .map(PathBuf::from)
                });
            }
        } else if let Some(i) = self.panel_index(server) {
            self.panels[i].crash_report = find_latest_crash_report(
                std::path::Path::new(&self.panels[i].spec.cwd),
                started_at,
            );
        }
        let text = format!("{server} exited with code {code} - see its tab.");
        self.flash = Some((text.clone(), Instant::now() + Duration::from_secs(10)));
        notify("Minecraft server crashed", &text);
    }

    fn handle_panel_events(&mut self, name: &str, events: Vec<PanelEvent>) {
        for event in events {
            match event {
                PanelEvent::ConfirmKill => self.dialogs.push(Dialog::Confirm {
                    title: "Force kill".into(),
                    text: format!("Force-kill {name} without a graceful stop?\nUnsaved world data may be lost."),
                    ok_label: "Force kill".into(),
                    action: ConfirmAction::KillServer(name.to_string()),
                }),
                PanelEvent::OpenFolder(path) => {
                    if !self.server_paths_local {
                        match crate::core::open_or_copy_server_folder(&path, false) {
                            Ok(crate::core::FolderAction::CopiedPath) => self.dialogs.push(Dialog::Message {
                                title: "Remote server path copied".into(),
                                text: format!("The path exists on the remote backend, not this computer:\n{}", path.display()),
                            }),
                            Ok(crate::core::FolderAction::OpenedTmuxPane) => unreachable!("remote paths are never opened in local tmux"),
                            Err(error) => self.dialogs.push(Dialog::Message {
                                title: "Couldn't copy remote server path".into(),
                                text: format!("{error}\n\nRemote path: {}", path.display()),
                            }),
                        }
                    } else if let Err(error) = open_server_folder(&path) {
                        self.dialogs.push(Dialog::Message {
                            title: "Couldn't open server folder".into(),
                            text: error,
                        });
                    }
                }
                PanelEvent::ShowCrash(path) => {
                    let content = if let Some(client) = &self.remote_client {
                        client.request("get_crash_report", json!({"server": name}), Duration::from_secs(4))
                            .ok().and_then(|value| value.get("content").and_then(serde_json::Value::as_str).map(str::to_string))
                            .ok_or_else(|| "couldn't retrieve the remote crash report".to_string())
                    } else {
                        std::fs::read(&path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).map_err(|error| error.to_string())
                    };
                    match content {
                        Ok(text) => {
                            let title = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                            self.dialogs.push(Dialog::Crash { title, text });
                        }
                        Err(err) => self.dialogs.push(Dialog::Message {
                            title: "Couldn't read crash report".into(),
                            text: err,
                        }),
                    }
                }
                PanelEvent::Message { title, text } => self.dialogs.push(Dialog::Message { title, text }),
            }
        }
    }

    // ------------------------------------------------------ whole-app actions
    fn start_all(&self) {
        for name in self.manager.names() {
            self.manager.start(&name);
        }
    }

    fn stop_all_gracefully(&self) {
        for name in self.manager.names() {
            if self.manager.info(&name).is_some_and(|i| i.running) {
                let manager = self.manager.clone();
                thread::spawn(move || manager.stop(&name, STOP_TIMEOUT));
            }
        }
    }

    fn broadcast_submit(&mut self) {
        let text = std::mem::take(&mut self.broadcast);
        if text.is_empty() {
            return;
        }
        for name in self.manager.names() {
            if self.manager.info(&name).is_some_and(|i| i.running) {
                self.manager.send(&name, &text);
            }
        }
    }

    // ------------------------------------------------------------ closing
    fn handle_close_request(&mut self, ctx: &Context) {
        #[cfg(unix)]
        let signalled = self.term_flag.swap(false, Ordering::SeqCst);
        #[cfg(not(unix))]
        let signalled = false;
        let requested = ctx.input(|i| i.viewport().close_requested());

        if (requested || signalled) && !self.allow_close {
            if requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if self.stopping_for_quit {
                return;
            }
            if self.remote_client.is_some() {
                self.finish_quit(ctx);
                return;
            }
            if self.manager.any_running() {
                if !self
                    .dialogs
                    .iter()
                    .any(|d| matches!(d, Dialog::CloseRunning))
                {
                    self.dialogs.push(Dialog::CloseRunning);
                }
            } else {
                self.finish_quit(ctx);
            }
        }
        if self.stopping_for_quit && self.quit_done.load(Ordering::SeqCst) {
            self.finish_quit(ctx);
        }
    }

    fn finish_quit(&mut self, ctx: &Context) {
        self.allow_close = true;
        for panel in &self.panels {
            panel.shutdown();
        }
        self.manager.stop_resource_poller();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn begin_quit(&mut self, kill: bool) {
        self.stopping_for_quit = true;
        let manager = self.manager.clone();
        let done = self.quit_done.clone();
        thread::spawn(move || {
            if kill {
                manager.force_kill_all();
            } else {
                manager.stop_all(STOP_ALL_TIMEOUT);
            }
            done.store(true, Ordering::SeqCst);
        });
    }

    // ------------------------------------------------------------ drawing
    fn apply_style_once(&mut self, ctx: &Context) {
        if self.styled {
            return;
        }
        self.styled = true;
        ctx.set_visuals(egui::Visuals::dark());
        ctx.style_mut(|style| {
            style
                .text_styles
                .insert(TextStyle::Monospace, FontId::monospace(13.0));
        });
    }

    /// What a tab shows: its title, title colour, and a status dot
    /// (colour, filled) - `None` for the playit tab, which has no status.
    fn tab_look(&self, tab: Tab) -> (String, Color32, Option<(Color32, bool)>) {
        match tab {
            Tab::Playit => (
                "playit".to_string(),
                Color32::from_rgb(0xE8, 0xC2, 0x4A),
                None,
            ),
            Tab::Server(i) => {
                let panel = &self.panels[i];
                let dot = if panel.pending_exit.is_some() {
                    (theme::ERROR, true)
                } else if panel.running && panel.ready {
                    (theme::OK, true)
                } else if panel.running {
                    (theme::WARN, true)
                } else {
                    (theme::MUTED, false)
                };
                (panel.name().to_string(), panel.color(), Some(dot))
            }
        }
    }

    /// A tab button. Drawn by hand: the status dot is a real circle rather
    /// than a font glyph, which egui's bundled fonts may not have.
    fn tab_button(&self, ui: &mut egui::Ui, tab: Tab) -> bool {
        let (title, title_color, dot) = self.tab_look(tab);
        let selected = self.active == tab;
        let galley =
            ui.painter()
                .layout_no_wrap(title.clone(), FontId::proportional(14.0), title_color);
        let dot_space = if dot.is_some() { 16.0 } else { 0.0 };
        let padding = egui::vec2(8.0, 4.0);
        let size = egui::vec2(
            galley.size().x + dot_space + padding.x * 2.0,
            galley.size().y + padding.y * 2.0,
        );
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                ui.is_enabled(),
                selected,
                title.clone(),
            )
        });
        if ui.is_rect_visible(rect) {
            let visuals = ui.style().interact_selectable(&response, selected);
            let painter = ui.painter();
            painter.rect_filled(rect, 4.0, visuals.bg_fill);
            painter.rect_stroke(rect, 4.0, visuals.bg_stroke, egui::StrokeKind::Inside);
            if let Some((color, filled)) = dot {
                let center = egui::pos2(rect.left() + padding.x + 5.0, rect.center().y);
                if filled {
                    painter.circle_filled(center, 4.5, color);
                } else {
                    painter.circle_stroke(center, 4.0, egui::Stroke::new(1.5_f32, color));
                }
            }
            let text_pos = egui::pos2(
                rect.left() + padding.x + dot_space,
                rect.center().y - galley.size().y / 2.0,
            );
            painter.galley(text_pos, galley, title_color);
        }
        response.clicked()
    }

    fn toolbar_ui(&mut self, ctx: &Context) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Manage servers...").clicked() {
                    self.dialogs.push(Dialog::Manage { selected: None });
                }
                ui.separator();
                if ui.button("Start all").clicked() {
                    self.start_all();
                }
                if ui.button("Stop all").clicked() {
                    self.stop_all_gracefully();
                }
                let kill = egui::Button::new(RichText::new("Force kill all").color(Color32::WHITE)).fill(theme::ERROR);
                if ui.add(kill).clicked() {
                    self.dialogs.push(Dialog::Confirm {
                        title: "Force kill all".into(),
                        text: "Force-kill every running server without a graceful stop?\nUnsaved world data may be lost."
                            .into(),
                        ok_label: "Force kill all".into(),
                        action: ConfirmAction::KillAll,
                    });
                }
                ui.separator();
                ui.label("Broadcast:");
                let response = ui.add(
                    TextEdit::singleline(&mut self.broadcast)
                        .hint_text("send to every running server")
                        .desired_width(260.0),
                );
                let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Send").clicked() || enter {
                    self.broadcast_submit();
                    if enter {
                        response.request_focus();
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                let tabs: Vec<Tab> =
                    std::iter::once(Tab::Playit).chain((0..self.panels.len()).map(Tab::Server)).collect();
                for tab in tabs {
                    if self.tab_button(ui, tab) {
                        self.active = tab;
                    }
                }
            });
            ui.add_space(2.0);
        });
    }

    fn playit_ui(&mut self, ui: &mut egui::Ui) {
        egui::TopBottomPanel::top("playit-controls").show_inside(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Start").clicked() {
                    self.playit_action("playit_start");
                }
                if ui.button("Stop").clicked() {
                    self.playit_action("playit_stop");
                }
                if ui.button("Restart").clicked() {
                    self.playit_action("playit_restart");
                }
                if ui.button("Status").clicked() {
                    self.playit_action("playit_status");
                }
                if ui.button("Attach (live)").clicked() {
                    self.playit_action("playit_attach");
                }
                if ui.button("Detach").clicked() {
                    self.playit_action("playit_detach");
                }
                if ui.button("Open in terminal").clicked() {
                    self.playit_action("playit_open");
                }
            });
            ui.add_space(2.0);
        });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            log::show(
                ui,
                egui::Id::new("playit-log"),
                &self.playit_log,
                Color32::from_rgb(0xE8, 0xC2, 0x4A),
                None,
                None,
            );
        });
    }

    fn show_dialogs(&mut self, ctx: &Context) {
        let Some(top) = self.dialogs.len().checked_sub(1) else {
            return;
        };
        let outcome = match &mut self.dialogs[top] {
            Dialog::Manage { selected } => dialogs::show_manage(ctx, &self.cfg, selected),
            Dialog::Edit(edit) => dialogs::show_edit(ctx, edit),
            Dialog::Crash { title, text } => dialogs::show_crash(ctx, title, text),
            Dialog::Confirm {
                title,
                text,
                ok_label,
                action,
            } => dialogs::show_confirm(ctx, title, text, ok_label, action),
            Dialog::Message { title, text } => dialogs::show_message(ctx, title, text),
            Dialog::CloseRunning => dialogs::show_close_running(ctx),
        };
        self.apply_outcome(top, outcome);
    }

    pub fn apply_outcome(&mut self, top: usize, outcome: Outcome) {
        match outcome {
            Outcome::None => {}
            Outcome::Close => {
                self.dialogs.remove(top);
            }
            Outcome::Confirm(action) => {
                self.dialogs.remove(top);
                let manager = self.manager.clone();
                match action {
                    ConfirmAction::KillServer(name) => {
                        thread::spawn(move || manager.kill(&name));
                    }
                    ConfirmAction::KillAll => {
                        thread::spawn(move || manager.force_kill_all());
                    }
                }
            }
            Outcome::QuitStopping => {
                self.dialogs.remove(top);
                self.begin_quit(false);
            }
            Outcome::QuitKilling => {
                self.dialogs.remove(top);
                self.begin_quit(true);
            }
            Outcome::ManageAdd => self.dialogs.push(Dialog::Edit(Box::new(EditDialog::add()))),
            Outcome::ManageEdit(index) => {
                if let Some(entry) = self.cfg.servers.get(index) {
                    self.dialogs
                        .push(Dialog::Edit(Box::new(EditDialog::edit(index, entry))));
                }
            }
            Outcome::ManageRemove(index) => {
                if index < self.cfg.servers.len() {
                    self.cfg.servers.remove(index);
                    self.persist_and_rebuild();
                    if let Some(Dialog::Manage { selected }) = self.dialogs.get_mut(top) {
                        *selected = None;
                    }
                }
            }
            Outcome::SaveEdit => self.accept_edit(top),
        }
    }

    fn persist_and_rebuild(&mut self) {
        let result = if let Some(remote) = &self.remote_manager {
            remote.save_config(&self.cfg)
        } else {
            save_config(&self.cfg_path, &self.cfg).map_err(|error| error.to_string())
        };
        if let Err(err) = result {
            self.dialogs.push(Dialog::Message {
                title: "Couldn't save config".into(),
                text: err,
            });
        }
        self.rebuild_panels();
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
                "playit_open" => self.playit.open_terminal(),
                _ => {}
            }
        }
    }

    fn accept_edit(&mut self, top: usize) {
        let Some(Dialog::Edit(edit)) = self.dialogs.get_mut(top) else {
            return;
        };
        let name = edit.name.trim().to_uppercase();
        let command: Vec<String> = edit
            .command
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let cwd = edit.cwd.trim().to_string();
        let non_empty = |text: &str, fallback: &str| {
            let text = text.trim();
            if text.is_empty() {
                fallback.to_string()
            } else {
                text.to_string()
            }
        };
        let (stop, color) = (
            non_empty(&edit.stop, "stop"),
            non_empty(&edit.color, "#DDDDDD"),
        );
        let index = edit.index;

        if name.is_empty() || command.is_empty() || cwd.is_empty() {
            edit.error = Some("Name, command and directory are required.".into());
            return;
        }
        if self
            .cfg
            .servers
            .iter()
            .enumerate()
            .any(|(i, e)| e.name == name && Some(i) != index)
        {
            edit.error = Some(format!("{name} already exists."));
            return;
        }
        match index {
            Some(i) => {
                let entry = &mut self.cfg.servers[i];
                entry.name = name;
                entry.command = command;
                entry.cwd = cwd;
                entry.stop_command = Some(stop);
                entry.color = Some(color);
                entry.server_type = edit.server_type;
            }
            None => self.cfg.servers.push(ServerEntry {
                name,
                command,
                cwd,
                color: Some(color),
                stop_command: Some(stop),
                ready_pattern: None,
                server_type: edit.server_type,
                extra: serde_json::Map::new(),
            }),
        }
        self.dialogs.remove(top);
        self.persist_and_rebuild();
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.apply_style_once(ctx);
        self.drain_events();
        self.handle_close_request(ctx);

        self.toolbar_ui(ctx);
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            let (text, color) = if self.stopping_for_quit {
                ("Stopping servers before exit...".to_string(), theme::WARN)
            } else {
                self.status_line()
            };
            ui.add_space(2.0);
            ui.label(RichText::new(text).color(color));
            ui.add_space(2.0);
        });

        let modal_open = !self.dialogs.is_empty();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_enabled_ui(!modal_open, |ui| match self.active {
                Tab::Playit => self.playit_ui(ui),
                Tab::Server(i) => {
                    if i < self.panels.len() {
                        let manager = self.manager.as_ref();
                        let events = self.panels[i].ui(ui, manager);
                        let name = self.panels[i].name().to_string();
                        self.handle_panel_events(&name, events);
                    }
                }
            });
        });
        self.show_dialogs(ctx);

        // Clock-like things (resource readouts, status expiry, signals).
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

/// Open a server directory using the operating system's default file manager.
fn open_server_folder(path: &std::path::Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err(format!("{} is not an existing directory.", path.display()));
    }
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show_command: i32,
            ) -> *mut c_void;
        }

        let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // A null verb asks the Windows Shell to use the folder's registered default
        // action, allowing third-party file managers registered by the user to handle it.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                wide_path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if (result as isize) <= 32 {
            return Err(format!(
                "Windows Shell failed to open the folder (code {}).",
                result as isize
            ));
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };
    #[cfg(not(target_os = "windows"))]
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Run the window until the user closes it. Blocks.
pub fn run(cfg_path: PathBuf, cfg: Config) -> eframe::Result<()> {
    run_with_app_creator(Box::new(move |cc| {
        Ok(Box::new(GuiApp::new(&cc.egui_ctx, cfg_path, cfg)))
    }))
}

/// Connect the GUI to an explicitly supplied backend URL.
pub fn run_remote(cfg_path: PathBuf, url: &str, token: Option<&str>) -> eframe::Result<()> {
    let client = match NetworkClient::connect(url, token) {
        Ok(client) => Arc::new(client),
        Err(error) => return run_error(error),
    };
    run_with_app_creator(Box::new(move |cc| {
        GuiApp::new_remote_client(&cc.egui_ctx, cfg_path, client, false)
            .map(|app| Box::new(app) as Box<dyn eframe::App>)
            .map_err(|error| {
                Box::<dyn std::error::Error + Send + Sync>::from(std::io::Error::other(error))
            })
    }))
}

/// Start or attach to the shared backend before opening the GUI window.
pub fn run_shared(cfg_path: PathBuf, cfg: Config) -> eframe::Result<()> {
    let client = match NetworkClient::connect_or_start(&cfg_path, &cfg) {
        Ok(client) => client,
        Err(error) => return run_error(error),
    };
    run_with_app_creator(Box::new(move |ctx| {
        GuiApp::new_remote_client(&ctx.egui_ctx, cfg_path, client, true)
            .map(|app| Box::new(app) as Box<dyn eframe::App>)
            .map_err(|error| {
                Box::<dyn std::error::Error + Send + Sync>::from(std::io::Error::other(error))
            })
    }))
}

fn run_with_app_creator(
    creator: Box<
        dyn FnOnce(
            &eframe::CreationContext<'_>,
        )
            -> Result<Box<dyn eframe::App>, Box<dyn std::error::Error + Send + Sync>>,
    >,
) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Minecraft Server Manager")
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([640.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native("Minecraft Server Manager", options, creator)
}

struct ErrorApp {
    message: String,
}

impl eframe::App for ErrorApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Minecraft Server Manager can't start");
            ui.add_space(8.0);
            ui.label(&self.message);
            ui.add_space(12.0);
            if ui.button("Quit").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}

/// A small window explaining why the app couldn't start (a bad config file,
/// say) - double-clicked GUI apps have no terminal to print errors to.
pub fn run_error(message: String) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Minecraft Server Manager")
            .with_inner_size([560.0, 220.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Minecraft Server Manager",
        options,
        Box::new(move |_cc| Ok(Box::new(ErrorApp { message }))),
    )
}
