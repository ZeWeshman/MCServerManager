//! Line-based REPL front-end - the original interface this whole project
//! grew out of. No full-screen redraw: it scrolls like a normal terminal,
//! so it's especially at home in a plain tmux pane over SSH. Driven by the
//! same UI-agnostic core as the TUI.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(unix)]
use nix::sys::termios::{tcgetattr, tcsetattr, SetArg, Termios};
use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use serde_json::{json, Value};

use crate::net::client::{NetworkClient, RemoteServerManager};
use rustyline::{Context, Editor, ExternalPrinter, Helper};

use crate::core::{
    find_latest_crash_report, list_mod_entries, notify, read_properties, render_tps_sparkline,
    servers_from_config, CompanionClient, CompletionBroker, Config, CoreEvent, ModEntry,
    PlayitManager, ServerControl, ServerManager, ServerSpec, TickHistory, STOP_ALL_TIMEOUT,
};

fn properties_from_value(value: Value) -> Vec<(String, String)> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let pair = item.as_array()?;
            Some((
                pair.first()?.as_str()?.to_string(),
                pair.get(1)?.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn mod_entries_from_value(value: Value) -> Vec<ModEntry> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(ModEntry {
                name: item.get("name")?.as_str()?.to_string(),
                enabled: item.get("enabled")?.as_bool()?,
            })
        })
        .collect()
}

const COLOR_INFO: &str = "\x1b[33m";
const COLOR_PLAYIT: &str = "\x1b[0;33m";
const COLOR_RESET: &str = "\x1b[0m";

/// `r` prefixes the restart command (`r <server>`), `a` broadcasts to
/// every server (`a <text>`) - a server whose name starts with either just
/// doesn't get a single-letter shortcut of its own; its full name always
/// still works.
pub const RESERVED_LETTERS: [char; 2] = ['r', 'a'];
pub const ALL_KEY: &str = "a";
pub const PLAYIT_ACTIONS: [&str; 7] = [
    "attach", "detach", "open", "restart", "start", "status", "stop",
];
const TOP_LEVEL: [&str; 11] = [
    "help",
    "kill",
    "mods",
    "open-folder",
    "playit",
    "plugins",
    "props",
    "r",
    "start",
    "stats",
    "stop",
];
const SERVER_ARG_COMMANDS: [&str; 9] = [
    "start",
    "stop",
    "kill",
    "r",
    "props",
    "mods",
    "plugins",
    "stats",
    "open-folder",
];

fn info_tag() -> String {
    format!("{COLOR_INFO}[INFO]{COLOR_RESET}")
}

/// `#57C15A` -> a truecolor ANSI foreground escape. Falls back to no colour
/// at all (not a guess) if the config value isn't valid hex.
pub fn hex_to_ansi_fg(hex: &str) -> String {
    let hex = hex.trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return String::new();
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16);
    match (channel(0), channel(2), channel(4)) {
        (Ok(r), Ok(g), Ok(b)) => format!("\x1b[38;2;{r};{g};{b}m"),
        _ => String::new(),
    }
}

// ------------------------------------------------------------------ output
enum Sink {
    Stdout,
    Printer(Box<dyn ExternalPrinter + Send>),
    Capture(Vec<String>),
}

/// Where lines go. While the prompt is up they go through rustyline's
/// external printer, which repaints the prompt underneath (Python's
/// `patch_stdout`); otherwise straight to stdout; or into a buffer for tests.
#[derive(Clone)]
pub struct Output {
    sink: Arc<Mutex<Sink>>,
}

impl Output {
    pub fn stdout() -> Self {
        Self {
            sink: Arc::new(Mutex::new(Sink::Stdout)),
        }
    }

    pub fn capture() -> Self {
        Self {
            sink: Arc::new(Mutex::new(Sink::Capture(Vec::new()))),
        }
    }

    pub fn captured(&self) -> Vec<String> {
        match &*crate::core::util::lock(&self.sink) {
            Sink::Capture(lines) => lines.clone(),
            _ => Vec::new(),
        }
    }

    fn use_printer(&self, printer: Box<dyn ExternalPrinter + Send>) {
        *crate::core::util::lock(&self.sink) = Sink::Printer(printer);
    }

    fn use_stdout(&self) {
        let mut sink = crate::core::util::lock(&self.sink);
        if !matches!(*sink, Sink::Capture(_)) {
            *sink = Sink::Stdout;
        }
    }

    pub fn say(&self, line: impl Into<String>) {
        let line = line.into();
        match &mut *crate::core::util::lock(&self.sink) {
            Sink::Stdout => {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
            Sink::Printer(printer) => {
                let _ = printer.print(line);
            }
            Sink::Capture(lines) => lines.push(line),
        }
    }
}

// ------------------------------------------------------------------ parsing
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// Empty input (the original prints the help for this too).
    Empty,
    StopAll,
    Start(String),
    Stop(String),
    Kill(String),
    Restart(String),
    Playit(String),
    Props(Option<String>),
    Mods(Option<String>),
    Plugins(Option<String>),
    Stats(Option<String>),
    OpenFolder(String),
    Broadcast(String),
    /// Raw text for one server's console.
    Send {
        server: String,
        text: String,
    },
    Unknown,
}

/// Python's `str.split(maxsplit=1)`: first word, then the rest with its
/// leading whitespace dropped.
fn split_first_word(text: &str) -> (&str, Option<&str>) {
    let text = text.trim_start();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, Some(rest.trim_start())),
        None => (text, None),
    }
}

#[derive(Default)]
struct CompanionState {
    mspt: Option<f64>,
    tps: Option<f64>,
    players: Option<(Vec<String>, i64, i64)>,
    history: TickHistory,
    connected: bool,
}

pub struct CliApp {
    pub manager: Arc<dyn ServerControl>,
    pub playit: PlayitManager,
    pub out: Output,
    colors: HashMap<String, String>,
    pub by_fullname: HashMap<String, String>,
    pub by_shortcut: HashMap<String, String>,
    companions: HashMap<String, CompanionClient>,
    state: Mutex<HashMap<String, CompanionState>>,
    broker: CompletionBroker,
    remote_client: Option<Arc<NetworkClient>>,
    shutting_down: AtomicBool,
}

impl CliApp {
    /// Builds the app and the receiver its events arrive on. Pass the
    /// receiver to [`spawn_router`](Self::spawn_router) (tests can call
    /// [`handle_event`](Self::handle_event) directly instead).
    pub fn new(cfg: &Config, out: Output) -> (Arc<Self>, Receiver<CoreEvent>) {
        let (tx, rx) = channel();
        let local = Arc::new(ServerManager::new(tx.clone()));
        let specs = servers_from_config(cfg);
        local.load(specs);
        let manager: Arc<dyn ServerControl> = local;
        Self::build(cfg, out, manager, tx, rx, None)
    }

    /// Build a CLI frontend connected to the shared backend.
    pub fn new_remote_client(
        client: Arc<NetworkClient>,
        out: Output,
    ) -> Result<(Arc<Self>, Receiver<CoreEvent>), String> {
        let value = client.request("get_config", json!({}), Duration::from_secs(5))?;
        let cfg: Config = serde_json::from_value(value).map_err(|error| error.to_string())?;
        let (tx, rx) = channel();
        let remote = RemoteServerManager::new(client.clone(), cfg.clone(), tx.clone());
        let manager: Arc<dyn ServerControl> = remote;
        Ok(Self::build(&cfg, out, manager, tx, rx, Some(client)))
    }

    fn build(
        cfg: &Config,
        out: Output,
        manager: Arc<dyn ServerControl>,
        tx: std::sync::mpsc::Sender<CoreEvent>,
        rx: Receiver<CoreEvent>,
        remote_client: Option<Arc<NetworkClient>>,
    ) -> (Arc<Self>, Receiver<CoreEvent>) {
        let specs = servers_from_config(cfg);
        let colors = cfg
            .servers
            .iter()
            .map(|entry| {
                (
                    entry.name.clone(),
                    hex_to_ansi_fg(entry.color.as_deref().unwrap_or("")),
                )
            })
            .collect();
        let (by_fullname, by_shortcut) = build_shortcuts(&specs, &out);
        let mut companions = HashMap::new();
        if remote_client.is_none() {
            for spec in &specs {
                let client = CompanionClient::new(
                    &spec.name,
                    std::path::PathBuf::from(&spec.cwd),
                    tx.clone(),
                );
                client.start();
                companions.insert(spec.name.clone(), client);
            }
        }
        let state = specs
            .iter()
            .map(|spec| (spec.name.clone(), CompanionState::default()))
            .collect();
        let app = Arc::new(Self {
            manager,
            playit: PlayitManager::new(tx),
            out,
            colors,
            by_fullname,
            by_shortcut,
            companions,
            state: Mutex::new(state),
            broker: CompletionBroker::new(),
            remote_client,
            shutting_down: AtomicBool::new(false),
        });
        (app, rx)
    }

    pub fn spawn_router(self: &Arc<Self>, rx: Receiver<CoreEvent>) {
        let app = self.clone();
        let _ = thread::Builder::new()
            .name("cli-router".into())
            .spawn(move || {
                for event in rx {
                    app.handle_event(event);
                }
            });
    }

    pub fn stop_companions(&self) {
        for client in self.companions.values() {
            client.stop();
        }
    }

    // ------------------------------------------------------ core events
    pub fn handle_event(&self, event: CoreEvent) {
        match event {
            CoreEvent::Log { server, line } => {
                let color = self.colors.get(&server).map(String::as_str).unwrap_or("");
                let tag = if color.is_empty() {
                    format!("[{server}]")
                } else {
                    format!("{color}[{server}]{COLOR_RESET}")
                };
                self.out.say(format!("{tag} {line}"));
            }
            CoreEvent::Crash { server, code } => self.on_crash(&server, code),
            CoreEvent::PlayitLog(line) => self
                .out
                .say(format!("{COLOR_PLAYIT}[PLAYIT]{COLOR_RESET} {line}")),
            CoreEvent::CompanionConnected { server } => {
                if let Some(state) = crate::core::util::lock(&self.state).get_mut(&server) {
                    state.connected = true;
                }
            }
            CoreEvent::CompanionDisconnected { server } => {
                if let Some(state) = crate::core::util::lock(&self.state).get_mut(&server) {
                    *state = CompanionState::default();
                }
            }
            CoreEvent::Tick { server, mspt, tps } => {
                if let Some(state) = crate::core::util::lock(&self.state).get_mut(&server) {
                    state.mspt = Some(mspt);
                    state.tps = Some(tps);
                    state.history.record(mspt, tps);
                }
            }
            CoreEvent::Players {
                server,
                online,
                count,
                max,
            } => {
                if let Some(state) = crate::core::util::lock(&self.state).get_mut(&server) {
                    state.players = Some((online, count, max));
                }
            }
            CoreEvent::Completions {
                request_id,
                suggestions,
                ..
            } => self.broker.resolve(request_id, suggestions),
            // The prompt reads pending exit codes live; nothing to push for these.
            CoreEvent::Status { .. } | CoreEvent::Resources { .. } => {}
            CoreEvent::ConfigChanged => {
                let names: std::collections::HashSet<String> =
                    self.manager.names().into_iter().collect();
                crate::core::util::lock(&self.state).retain(|name, _| names.contains(name));
                for name in names {
                    crate::core::util::lock(&self.state)
                        .entry(name)
                        .or_default();
                }
            }
        }
    }

    fn on_crash(&self, name: &str, code: i32) {
        self.out.say(format!(
            "\n{} {name} exited with code {code}!\nType 'stop' to stop all servers or 'r {name}' to restart it.",
            info_tag()
        ));
        if let (Some(spec), Some(info)) = (self.manager.spec(name), self.manager.info(name)) {
            let report = if let Some(client) = &self.remote_client {
                client
                    .request(
                        "get_crash_report",
                        json!({"server": name}),
                        Duration::from_secs(4),
                    )
                    .ok()
                    .and_then(|value| {
                        value
                            .get("path")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .map(std::path::PathBuf::from)
            } else {
                find_latest_crash_report(std::path::Path::new(&spec.cwd), info.started_at)
            };
            if let Some(report) = report {
                self.out
                    .say(format!("{} Crash report: {}", info_tag(), report.display()));
            }
        }
        notify(
            &format!("{name} crashed"),
            &format!("{name} exited with code {code}"),
        );
    }

    fn say(&self, text: impl AsRef<str>) {
        self.out.say(format!("{} {}", info_tag(), text.as_ref()));
    }

    // ------------------------------------------------------------ prompt
    pub fn prompt(&self) -> String {
        let pending: Vec<String> = self
            .manager
            .names()
            .into_iter()
            .filter_map(|name| {
                let code = self.manager.info(&name)?.pending_exit_code?;
                Some(format!("{name}({code})"))
            })
            .collect();
        if pending.is_empty() {
            "> ".to_string()
        } else {
            format!("[ATTENTION: {}] > ", pending.join(", "))
        }
    }

    // ------------------------------------------------------------ parsing
    pub fn parse_command(&self, cmd: &str) -> Cmd {
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return Cmd::Empty;
        }
        if cmd == "stop" {
            return Cmd::StopAll;
        }
        if let Some(rest) = cmd.strip_prefix("start ") {
            return Cmd::Start(rest.trim().to_string());
        }
        if let Some(rest) = cmd.strip_prefix("stop ") {
            return Cmd::Stop(rest.trim().to_string());
        }
        if let Some(rest) = cmd.strip_prefix("kill ") {
            return Cmd::Kill(rest.trim().to_string());
        }
        if let Some(rest) = cmd
            .strip_prefix("open-folder ")
            .or_else(|| cmd.strip_prefix("openfolder "))
        {
            return Cmd::OpenFolder(rest.trim().to_string());
        }
        if let Some(rest) = cmd.strip_prefix("playit ") {
            let action = rest.trim();
            return if PLAYIT_ACTIONS.contains(&action) {
                Cmd::Playit(action.to_string())
            } else {
                Cmd::Unknown
            };
        }
        if let Some(rest) = cmd.strip_prefix("r ") {
            return Cmd::Restart(rest.trim().to_string());
        }
        let optional = |name: &str| -> Option<Option<String>> {
            if cmd == name {
                Some(None)
            } else {
                cmd.strip_prefix(&format!("{name} "))
                    .map(|rest| Some(rest.trim().to_string()))
            }
        };
        if let Some(payload) = optional("props") {
            return Cmd::Props(payload);
        }
        if let Some(payload) = optional("mods") {
            return Cmd::Mods(payload);
        }
        if let Some(payload) = optional("plugins") {
            return Cmd::Plugins(payload);
        }
        if let Some(payload) = optional("stats") {
            return Cmd::Stats(payload);
        }
        if let Some(rest) = cmd.strip_prefix(&format!("{ALL_KEY} ")) {
            return Cmd::Broadcast(rest.trim().to_string());
        }
        // "<letter-or-full-name> <raw text>" sends raw text straight to that
        // server's console. The full name always works; the single letter
        // only if it wasn't reserved or ambiguous.
        if let Some((token, rest)) = cmd.split_once(' ') {
            let token = token.to_lowercase();
            let server = self
                .by_fullname
                .get(&token)
                .or_else(|| self.by_shortcut.get(&token))
                .cloned()
                .or_else(|| {
                    self.manager
                        .names()
                        .into_iter()
                        .find(|name| name.to_lowercase() == token)
                });
            if let Some(server) = server {
                return Cmd::Send {
                    server,
                    text: rest.trim().to_string(),
                };
            }
        }
        Cmd::Unknown
    }

    pub fn print_help(&self) {
        let mut cmds: Vec<String> = Vec::new();
        let mut shortcuts: Vec<(&String, &String)> = self.by_shortcut.iter().collect();
        shortcuts.sort();
        for (letter, name) in &shortcuts {
            cmds.push(format!("{letter}/{} <cmd> -> {name}", name.to_lowercase()));
        }
        let with_shortcut: Vec<String> = self
            .by_shortcut
            .values()
            .map(|n| n.to_lowercase())
            .collect();
        for name in self.manager.names() {
            if !with_shortcut.contains(&name.to_lowercase()) {
                cmds.push(format!(
                    "{} <cmd> -> {name} (no free single-letter shortcut)",
                    name.to_lowercase()
                ));
            }
        }
        cmds.push(format!("{ALL_KEY} <cmd> -> broadcast to all servers"));
        cmds.push("start <server|playit>".into());
        cmds.push("r <server|playit> -> restart".into());
        cmds.push("props <server> [key] [value]".into());
        cmds.push("mods <server> [name] [on|off]".into());
        cmds.push("plugins <server> [name] [on|off]".into());
        cmds.push("stats <server> -> live MSPT/TPS/players (needs the companion mod)".into());
        cmds.push("open-folder <server> -> open in tmux or copy path".into());
        cmds.push(format!("playit <{}>", PLAYIT_ACTIONS.join("|")));
        cmds.push("stop -> stop everything and exit".into());
        cmds.push("stop <server|playit>".into());
        cmds.push("kill <server|playit>".into());
        self.say(format!("Commands: {}", cmds.join(", ")));
    }

    // ----------------------------------------------------------- running
    /// Carry out one parsed command. `Some(code)` means "exit the program".
    pub fn execute(&self, cmd: Cmd) -> Option<i32> {
        match cmd {
            Cmd::StopAll => {
                if let Some(client) = &self.remote_client {
                    let _ = client.request(
                        "stop_all",
                        json!({"timeout": STOP_ALL_TIMEOUT.as_secs_f64()}),
                        STOP_ALL_TIMEOUT + Duration::from_secs(5),
                    );
                } else {
                    self.manager.stop_all(STOP_ALL_TIMEOUT);
                }
                return Some(0);
            }
            Cmd::Start(name) => self.start_stop("start", &name, |m, n| m.start(n), |p| p.start()),
            Cmd::Stop(name) => self.start_stop(
                "stop",
                &name,
                |m, n| m.stop(n, crate::core::STOP_TIMEOUT),
                |p| p.stop(),
            ),
            Cmd::Kill(name) => self.start_stop("kill", &name, |m, n| m.kill(n), |p| p.stop()),
            Cmd::Restart(name) => self.start_stop("r", &name, |m, n| m.restart(n), |p| p.restart()),
            Cmd::Playit(action) => self.playit_command(&action),
            Cmd::Props(payload) => self.props_command(payload.as_deref()),
            Cmd::Mods(payload) => self.mods_command("mods", payload.as_deref()),
            Cmd::Plugins(payload) => self.mods_command("plugins", payload.as_deref()),
            Cmd::Stats(payload) => self.stats_command(payload.as_deref()),
            Cmd::OpenFolder(name) => {
                if let Some(spec) = self.manager.spec(&name) {
                    let local = self
                        .remote_client
                        .as_ref()
                        .is_none_or(|client| client.is_local_backend());
                    match crate::core::open_or_copy_server_folder(
                        std::path::Path::new(&spec.cwd),
                        local,
                    ) {
                        Ok(crate::core::FolderAction::OpenedTmuxPane) => {
                            self.say(format!("Opened {} in a new tmux pane", spec.cwd))
                        }
                        Ok(crate::core::FolderAction::CopiedPath) => {
                            self.say(format!("Copied server path: {}", spec.cwd))
                        }
                        Err(error) => self.say(error),
                    }
                } else {
                    self.say(format!("Unknown server: {name:?}"));
                }
            }
            Cmd::Broadcast(text) => {
                for name in self.manager.names() {
                    self.manager.send(&name, &text);
                }
            }
            Cmd::Send { server, text } => self.manager.send(&server, &text),
            Cmd::Empty | Cmd::Unknown => self.print_help(),
        }
        None
    }

    /// start/stop/kill/restart share their shape: `<server|playit>`, with
    /// the server call run off the prompt's thread (stop can block for ages).
    fn start_stop(
        &self,
        verb: &str,
        name: &str,
        server_call: impl FnOnce(&dyn ServerControl, &str) + Send + 'static,
        playit_call: impl FnOnce(&PlayitManager),
    ) {
        if name.is_empty() {
            self.say(format!("Usage: {verb} <server|playit>"));
            return;
        }
        let name = name.to_uppercase();
        if name == "PLAYIT" {
            if let Some(client) = &self.remote_client {
                let method = match verb {
                    "start" => "playit_start",
                    "stop" | "kill" => "playit_stop",
                    "r" => "playit_restart",
                    _ => return,
                };
                if let Ok(response) = client.request_async(method, json!({})) {
                    thread::spawn(move || {
                        let _ = response.recv_timeout(Duration::from_secs(10));
                    });
                }
            } else {
                playit_call(&self.playit);
            }
            return;
        }
        if !self.manager.names().contains(&name) {
            self.say(format!("Unknown server: {name:?}"));
            return;
        }
        let manager = self.manager.clone();
        thread::spawn(move || server_call(manager.as_ref(), &name));
    }

    fn playit_command(&self, action: &str) {
        if let Some(client) = &self.remote_client {
            let method = match action {
                "start" => "playit_start",
                "stop" => "playit_stop",
                "status" => "playit_status",
                "restart" => "playit_restart",
                "attach" => "playit_attach",
                "detach" => "playit_detach",
                "open" => "playit_open",
                other => {
                    self.say(format!("Unknown playit action: {other:?}"));
                    return;
                }
            };
            if let Ok(response) = client.request_async(method, json!({})) {
                thread::spawn(move || {
                    let _ = response.recv_timeout(Duration::from_secs(10));
                });
            }
            return;
        }
        match action {
            "start" => self.playit.start(),
            "stop" => self.playit.stop(),
            "status" => self.playit.status(),
            "restart" => self.playit.restart(),
            "attach" => self.playit.attach(),
            "detach" => self.playit.detach(),
            "open" => self.playit.open_terminal(),
            other => self.say(format!("Unknown playit action: {other:?}")),
        }
    }

    fn props_command(&self, payload: Option<&str>) {
        let Some(payload) = payload.filter(|p| !p.is_empty()) else {
            self.say("Usage: props <server> [key] [value]");
            return;
        };
        let (first, rest) = split_first_word(payload);
        let name = first.to_uppercase();
        let Some(spec) = self.manager.spec(&name) else {
            self.say(format!("Unknown server: {name:?}"));
            return;
        };
        let has_properties = if let Some(client) = &self.remote_client {
            client
                .request(
                    "get_server",
                    json!({"server": name}),
                    Duration::from_secs(3),
                )
                .ok()
                .and_then(|value| value.get("has_properties").and_then(Value::as_bool))
                .unwrap_or(false)
        } else {
            spec.has_server_properties()
        };
        if !has_properties {
            self.say(format!("{name} has no server.properties file"));
            return;
        }
        let path = std::path::Path::new(&spec.cwd).join("server.properties");
        let properties = if let Some(client) = &self.remote_client {
            client
                .request(
                    "get_properties",
                    json!({"server": name}),
                    Duration::from_secs(4),
                )
                .ok()
                .map(properties_from_value)
                .unwrap_or_default()
        } else {
            read_properties(&path)
        };

        let Some(rest) = rest else {
            if properties.is_empty() {
                self.say(format!("{name} has no properties"));
            }
            for (key, value) in properties {
                self.say(format!("{name} {key}={value}"));
            }
            return;
        };
        let (key, value) = split_first_word(rest);
        let Some(value) = value else {
            match properties.into_iter().find(|(k, _)| k == key) {
                Some((_, current)) => self.say(format!("{name} {key}={current}")),
                None => self.say(format!("{name} {key} is not set")),
            }
            return;
        };
        let update = vec![(key.to_string(), value.to_string())];
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "save_properties",
                    json!({"server": name, "properties": update}),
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
            self.manager.save_properties(&name, &update)
        };
        match result {
            Ok(true) => self.say(format!("{name} scheduled {key}={value} for next stop")),
            Ok(false) => self.say(format!("{name} set {key}={value}")),
            Err(err) => self.say(format!("{name}: couldn't write server.properties: {err}")),
        }
    }

    /// `kind` is `mods` or `plugins` - same mechanism, different folder.
    fn mods_command(&self, kind: &str, payload: Option<&str>) {
        let Some(payload) = payload.filter(|p| !p.is_empty()) else {
            self.say(format!("Usage: {kind} <server> [name] [on|off]"));
            return;
        };
        let (first, rest) = split_first_word(payload);
        let name = first.to_uppercase();
        let Some(spec) = self.manager.spec(&name) else {
            self.say(format!("Unknown server: {name:?}"));
            return;
        };
        let has = if let Some(client) = &self.remote_client {
            let field = if kind == "mods" {
                "has_mods"
            } else {
                "has_plugins"
            };
            client
                .request(
                    "get_server",
                    json!({"server": name}),
                    Duration::from_secs(3),
                )
                .ok()
                .and_then(|value| value.get(field).and_then(Value::as_bool))
                .unwrap_or(false)
        } else if kind == "mods" {
            spec.has_mods()
        } else {
            spec.has_plugins()
        };
        if !has {
            self.say(format!("{name} has no {kind} folder"));
            return;
        }
        let cwd = std::path::Path::new(&spec.cwd);
        let state = |enabled: bool| if enabled { "enabled" } else { "disabled" };
        let entries = if let Some(client) = &self.remote_client {
            client
                .request(
                    "list_mods",
                    json!({"server": name, "kind": kind}),
                    Duration::from_secs(4),
                )
                .ok()
                .map(mod_entries_from_value)
                .unwrap_or_default()
        } else {
            list_mod_entries(cwd, kind)
        };

        let Some(rest) = rest else {
            if entries.is_empty() {
                self.say(format!("{name} has no {kind}"));
            }
            for entry in entries {
                self.say(format!("{name} {} [{}]", entry.name, state(entry.enabled)));
            }
            return;
        };
        let (mod_word, action) = split_first_word(rest);
        let mod_name = if mod_word.ends_with(".jar") {
            mod_word.to_string()
        } else {
            format!("{mod_word}.jar")
        };
        let Some(action) = action else {
            match entries.into_iter().find(|entry| entry.name == mod_name) {
                Some(entry) => self.say(format!("{name} {mod_name} [{}]", state(entry.enabled))),
                None => self.say(format!("{name} has no {kind} entry named {mod_name:?}")),
            }
            return;
        };
        let action = action.trim().to_lowercase();
        if action != "on" && action != "off" {
            self.say(format!("Usage: {kind} <server> <n> on|off"));
            return;
        }
        let enable = action == "on";
        let result = if let Some(client) = &self.remote_client {
            client
                .request(
                    "toggle_mod",
                    json!({"server": name, "kind": kind, "mod": mod_name, "enabled": enable}),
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
            self.manager.toggle_mod(&name, kind, &mod_name, enable)
        };
        match result {
            Ok(true) => self.say(format!(
                "{name} {mod_name} {} scheduled for next stop",
                state(enable)
            )),
            Ok(false) => self.say(format!("{name} {mod_name} {}", state(enable))),
            Err(err) => self.say(format!("{name}: couldn't toggle {mod_name}: {err}")),
        }
    }

    fn stats_command(&self, name: Option<&str>) {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            self.say("Usage: stats <server>");
            return;
        };
        let name = name.to_uppercase();
        if !self.manager.names().contains(&name) {
            self.say(format!("Unknown server: {name:?}"));
            return;
        }
        let state = crate::core::util::lock(&self.state);
        let connected = if self.remote_client.is_some() {
            state.get(&name).is_some_and(|state| state.connected)
        } else {
            self.companions
                .get(&name)
                .is_some_and(|client| client.connected())
        };
        let Some(state) = state
            .get(&name)
            .filter(|s| connected && (s.mspt.is_some() || s.players.is_some()))
        else {
            self.say(format!(
                "No live stats for {name} (companion mod not connected)"
            ));
            return;
        };
        let mut parts: Vec<String> = Vec::new();
        if let (Some(mspt), Some(tps)) = (state.mspt, state.tps) {
            parts.push(format!("MSPT {mspt:.1}  TPS {tps:.1}"));
        }
        if state.history.len() > 1 {
            parts.push(format!(
                "TPS trend {}",
                render_tps_sparkline(&state.history.tps())
            ));
        }
        if let Some((online, count, max)) = &state.players {
            let names = if online.is_empty() {
                "none".to_string()
            } else {
                online.join(", ")
            };
            parts.push(format!("Players {count}/{max}: {names}"));
        }
        let text = if parts.is_empty() {
            "no data yet".to_string()
        } else {
            parts.join("  ")
        };
        self.say(format!("{name}: {text}"));
    }

    // -------------------------------------------------------- completion
    /// Candidates for the text before the cursor: `(start_index, options)`.
    /// The leading command/server token completes like a nested menu; once
    /// `<server> ` has been typed the rest is delegated to that server's
    /// companion mod (real in-game command completion), if connected.
    pub fn complete_line(&self, before: &str) -> (usize, Vec<String>) {
        let prefix_matches = |options: &[String], prefix: &str| -> Vec<String> {
            options
                .iter()
                .filter(|o| o.starts_with(prefix))
                .cloned()
                .collect()
        };
        let Some((token, rest)) = before.split_once(' ') else {
            let top: Vec<String> = TOP_LEVEL.iter().map(|s| s.to_string()).collect();
            return (0, prefix_matches(&top, before));
        };
        let start = token.len() + 1;
        let token_lower = token.to_lowercase();
        let server = self
            .by_fullname
            .get(&token_lower)
            .or_else(|| self.by_shortcut.get(&token_lower));
        if let Some(server) = server {
            if rest.is_empty() {
                return (start, vec![]);
            }
            if let Some(remote) = &self.remote_client {
                let suggestions = remote
                    .request(
                        "complete",
                        json!({"server": server, "text": rest}),
                        Duration::from_millis(600),
                    )
                    .ok()
                    .and_then(|value| value.as_array().cloned())
                    .map(|items| {
                        items
                            .into_iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                return (start, suggestions);
            }
            let Some(client) = self
                .companions
                .get(server)
                .filter(|client| client.connected())
            else {
                return (start, vec![]);
            };
            return (
                start,
                self.broker
                    .complete(client, rest, Duration::from_millis(500)),
            );
        }
        if rest.contains(' ') {
            return (start, vec![]);
        }
        let options: Vec<String> = if token == "playit" {
            PLAYIT_ACTIONS.iter().map(|s| s.to_string()).collect()
        } else if SERVER_ARG_COMMANDS.contains(&token) {
            self.manager
                .names()
                .into_iter()
                .map(|n| n.to_lowercase())
                .collect()
        } else {
            vec![]
        };
        (start, prefix_matches(&options, rest))
    }

    // ----------------------------------------------------------------- run
    /// The prompt loop. Returns the process exit code.
    pub fn run(self: &Arc<Self>) -> i32 {
        self.print_help();
        let interactive = std::io::stdin().is_terminal();
        #[cfg(unix)]
        let saved_termios = tcgetattr(std::io::stdin()).ok();
        #[cfg(not(unix))]
        let saved_termios = ();
        install_signal_watcher(self.clone(), saved_termios);

        let mut editor: Editor<CliHelper, DefaultHistory> = match Editor::new() {
            Ok(editor) => editor,
            Err(err) => {
                eprintln!("[INFO] couldn't start the line editor: {err}");
                self.shutting_down.store(true, Ordering::SeqCst);
                self.stop_companions();
                if let Some(client) = &self.remote_client {
                    client.close();
                }
                return 1;
            }
        };
        editor.set_helper(Some(CliHelper { app: self.clone() }));
        if let Ok(printer) = editor.create_external_printer() {
            self.out.use_printer(Box::new(printer));
        }

        let code = loop {
            match editor.readline(&self.prompt()) {
                Ok(line) => {
                    let cmd = line.trim();
                    if !cmd.is_empty() {
                        let _ = editor.add_history_entry(cmd);
                    }
                    if let Some(code) = self.execute(self.parse_command(cmd)) {
                        break code;
                    }
                }
                Err(ReadlineError::Interrupted) => {
                    // Rustyline consumes Ctrl+C as an input event while its
                    // Windows console (and Unix tty) is in raw mode. Mark the
                    // graceful shutdown here so a second Ctrl+C can force-kill.
                    self.shutting_down.store(true, Ordering::SeqCst);
                    self.out.use_stdout();
                    if self.remote_client.is_none() {
                        self.manager.stop_all(STOP_ALL_TIMEOUT);
                    } else if let Some(client) = &self.remote_client {
                        client.close();
                    }
                    break 1;
                }
                Err(ReadlineError::Eof) if interactive => println!(),
                // No terminal and no more input (a pipe, systemd...): there's
                // nobody left to type `stop`, so do the orderly thing.
                Err(ReadlineError::Eof) => {
                    self.out.use_stdout();
                    if self.remote_client.is_none() {
                        self.manager.stop_all(STOP_ALL_TIMEOUT);
                    } else if let Some(client) = &self.remote_client {
                        client.close();
                    }
                    break 0;
                }
                Err(err) => {
                    self.out.use_stdout();
                    eprintln!("[INFO] input error: {err}");
                    if self.remote_client.is_none() {
                        self.manager.stop_all(STOP_ALL_TIMEOUT);
                    } else if let Some(client) = &self.remote_client {
                        client.close();
                    }
                    break 1;
                }
            }
        };
        self.shutting_down.store(true, Ordering::SeqCst);
        self.out.use_stdout();
        self.stop_companions();
        if let Some(client) = &self.remote_client {
            client.close();
        }
        code
    }
}

/// Platform-specific terminal state captured before installing the shutdown watcher.
#[cfg(unix)]
type SavedTerminal = Option<Termios>;
#[cfg(not(unix))]
type SavedTerminal = ();

/// Ctrl+C (and, on Unix, SIGTERM/SIGHUP) gracefully stops a standalone
/// backend. A second Ctrl+C force-kills remaining children. Shared frontends
/// only disconnect; the daemon continues owning the servers.
fn install_signal_watcher(app: Arc<CliApp>, saved: SavedTerminal) {
    let flag = Arc::new(AtomicBool::new(false));
    let int_flag = Arc::new(AtomicBool::new(false));

    #[cfg(unix)]
    {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        for signal in [SIGTERM, SIGHUP] {
            let _ = signal_hook::flag::register(signal, flag.clone());
        }
        let _ = signal_hook::flag::register(SIGINT, int_flag.clone());
    }

    #[cfg(not(unix))]
    {
        let interrupt = int_flag.clone();
        if let Err(err) = ctrlc::set_handler(move || {
            interrupt.store(true, Ordering::SeqCst);
        }) {
            eprintln!("[INFO] couldn't install Ctrl+C handler: {err}");
        }
    }

    let _ = thread::Builder::new()
        .name("signals".into())
        .spawn(move || loop {
            thread::sleep(Duration::from_millis(100));
            let graceful = flag.swap(false, Ordering::SeqCst);
            let interrupt = int_flag.swap(false, Ordering::SeqCst);
            if app.shutting_down.load(Ordering::SeqCst) && !graceful && !interrupt {
                break;
            }
            if app.shutting_down.load(Ordering::SeqCst) && (interrupt || graceful) {
                if app.remote_client.is_none() {
                    app.manager.force_kill_all();
                }
                restore_and_exit(&saved, 1);
            }
            if graceful || interrupt {
                app.shutting_down.store(true, Ordering::SeqCst);
                app.out.use_stdout();
                if app.remote_client.is_none() {
                    app.manager.stop_all(STOP_ALL_TIMEOUT);
                } else if let Some(client) = &app.remote_client {
                    client.close();
                }
                restore_and_exit(&saved, 0);
            }
        });
}

fn restore_and_exit(saved: &SavedTerminal, code: i32) -> ! {
    #[cfg(unix)]
    if let Some(termios) = saved {
        let _ = tcsetattr(std::io::stdin(), SetArg::TCSANOW, termios);
    }
    #[cfg(not(unix))]
    let _ = saved;
    std::process::exit(code)
}

fn build_shortcuts(
    specs: &[ServerSpec],
    out: &Output,
) -> (HashMap<String, String>, HashMap<String, String>) {
    // Every server can always be addressed by its full name; it also gets
    // its name's first letter as a shortcut, unless that letter is reserved
    // (r/a) or another server claimed it first - then only full names work.
    let mut by_fullname = HashMap::new();
    let mut claimed: HashMap<char, Option<String>> = HashMap::new();
    for spec in specs {
        let full = spec.name.to_lowercase();
        by_fullname.insert(full.clone(), spec.name.clone());
        let Some(letter) = full.chars().next() else {
            continue;
        };
        if RESERVED_LETTERS.contains(&letter) {
            continue;
        }
        match claimed.get(&letter) {
            None => {
                claimed.insert(letter, Some(spec.name.clone()));
            }
            Some(Some(first)) => {
                out.say(format!(
                    "{} '{letter}' is ambiguous between {first} and {} - use the full name for both.",
                    info_tag(),
                    spec.name
                ));
                claimed.insert(letter, None);
            }
            Some(None) => {}
        }
    }
    let by_shortcut = claimed
        .into_iter()
        .filter_map(|(l, n)| n.map(|n| (l.to_string(), n)))
        .collect();
    (by_fullname, by_shortcut)
}

struct CliHelper {
    app: Arc<CliApp>,
}

impl Completer for CliHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let (start, options) = self.app.complete_line(&line[..pos]);
        let pairs = options
            .into_iter()
            .map(|o| Pair {
                display: o.clone(),
                replacement: o,
            })
            .collect();
        Ok((start, pairs))
    }
}

impl Hinter for CliHelper {
    type Hint = String;
}
impl Highlighter for CliHelper {}
impl Validator for CliHelper {}
impl Helper for CliHelper {}

#[cfg(test)]
mod folder_command_tests {
    use super::{CliApp, Cmd, Output};
    use crate::core::Config;

    #[test]
    fn parses_open_folder_with_server_names_containing_spaces() {
        let (app, _events) = CliApp::new(&Config::default(), Output::capture());
        assert_eq!(
            app.parse_command("open-folder Survival Server"),
            Cmd::OpenFolder("Survival Server".into())
        );
    }
}
