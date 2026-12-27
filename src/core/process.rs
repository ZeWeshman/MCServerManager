//! Process lifecycle: starting/stopping/killing servers.
//!
//! On Unix each server gets a real pty (colours, JLine terminal detection)
//! and its own session, so the whole tree can be killed with one `killpg`.
//! Elsewhere (Windows) it gets plain pipes - stdout and stderr merged into
//! one stream - and `taskkill /T` takes the tree down. Output,
//! status changes and unexpected exits are reported as [`CoreEvent`]s on an
//! `mpsc` channel - nothing here knows a UI exists.

use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::fcntl::{fcntl, FcntlArg, FdFlag};
#[cfg(unix)]
use nix::pty::{openpty, Winsize};
#[cfg(unix)]
use nix::sys::signal::{kill, killpg, Signal};
#[cfg(unix)]
use nix::unistd::{setsid, Pid};
use regex::Regex;

use super::config::ServerType;
use super::events::CoreEvent;
#[cfg(unix)]
use super::resources::descendant_pids;
use super::resources::{ResourceMonitor, Usage};
use super::util::{lock, unix_now};
use super::{mods::toggle_entry, properties::write_properties};

/// Vanilla/Forge/NeoForge/Fabric (and Velocity, which mimics the same
/// phrasing) all print this once startup actually finishes. Overridable per
/// server via `ready_pattern` in the config.
pub const DEFAULT_READY_PATTERN: &str = r"Done \(\d";
pub const STOP_TIMEOUT: Duration = Duration::from_secs(120);
pub const STOP_ALL_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
const KILL_WAIT: Duration = Duration::from_secs(30);
const READER_JOIN_WAIT: Duration = Duration::from_secs(2);
const AUTO_BARE_SILENCE: Duration = Duration::from_secs(60);

/// Everything the config says about one server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub color: String,
    pub stop_command: String,
    pub ready_pattern: String,
    pub server_type: ServerType,
    /// Windows-only opt-in: use a ConPTY instead of plain pipes.
    pub use_conpty: bool,
}

fn has_bungee_proxy_config(cwd: &Path) -> bool {
    ["config.yml", "config.yaml"].iter().any(|name| {
        let Ok(text) = std::fs::read_to_string(cwd.join(name)) else {
            return false;
        };
        let mut in_listeners = false;
        let mut in_servers = false;
        let mut listener_item = false;
        let mut server_entry = false;
        for line in text.lines() {
            let clean = line.split('#').next().unwrap_or("").trim_end();
            if clean.trim().is_empty() {
                continue;
            }
            let indent = clean.len() - clean.trim_start().len();
            let value = clean.trim();
            if indent == 0 && value.ends_with(':') && !value.starts_with('-') {
                in_listeners = value == "listeners:";
                in_servers = value == "servers:";
            } else if in_listeners && value.starts_with('-') {
                listener_item = true;
            } else if in_servers && indent > 0 && value.ends_with(':') {
                server_entry = true;
            }
        }
        listener_item && server_entry
    })
}

pub fn detect_server_type(spec: &ServerSpec) -> ServerType {
    if spec.server_type != ServerType::Auto {
        return spec.server_type;
    }
    let cwd = Path::new(&spec.cwd);
    if spec.command.first().is_some_and(|program| {
        Path::new(program)
            .file_name()
            .is_some_and(|name| name == "horizon-server")
    }) || cwd.join(".horizon").is_dir()
    {
        ServerType::Horizon
    } else if cwd.join("velocity.toml").is_file() || has_bungee_proxy_config(cwd) {
        ServerType::Proxy
    } else {
        ServerType::Auto
    }
}

impl ServerSpec {
    pub fn new(name: &str, command: &[&str], cwd: &str) -> Self {
        Self {
            name: name.to_string(),
            command: command.iter().map(|s| s.to_string()).collect(),
            cwd: cwd.to_string(),
            color: "#DDDDDD".to_string(),
            stop_command: "stop".to_string(),
            ready_pattern: DEFAULT_READY_PATTERN.to_string(),
            server_type: ServerType::Auto,
            use_conpty: false,
        }
    }

    pub fn has_server_properties(&self) -> bool {
        Path::new(&self.cwd).join("server.properties").is_file()
    }

    pub fn has_mods(&self) -> bool {
        Path::new(&self.cwd).join("mods").is_dir()
    }

    pub fn has_plugins(&self) -> bool {
        Path::new(&self.cwd).join("plugins").is_dir()
    }
}

/// A snapshot of one server's live state, for front-ends to render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerInfo {
    pub running: bool,
    pub ready: bool,
    pub pending_exit_code: Option<i32>,
    pub started_at: f64,
}

/// One process lifetime. A restart gets a brand-new `Run`, so a late-
/// finishing reader thread from the previous run can never touch the new
/// run's state.
enum ManagedChild {
    Std(Child),
    #[cfg(windows)]
    Pty(Box<dyn portable_pty::Child + Send>),
}

impl ManagedChild {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        match self {
            Self::Std(child) => child.try_wait().map(|status| status.map(exit_code_of)),
            #[cfg(windows)]
            Self::Pty(child) => child
                .try_wait()
                .map(|status| status.map(|status| status.exit_code() as i32)),
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Std(child) => child.kill(),
            #[cfg(windows)]
            Self::Pty(child) => portable_pty::ChildKiller::kill(child.as_mut()),
        }
    }
}

struct Run {
    pid: u32,
    child: Mutex<ManagedChild>,
    writer: Mutex<Box<dyn Write + Send>>,
    expected_stop: AtomicBool,
    killed: AtomicBool,
    ready: AtomicBool,
    reader_done: AtomicBool,
    output_seen: AtomicBool,
}

#[cfg(unix)]
fn exit_code_of(status: ExitStatus) -> i32 {
    // Like Python's returncode: negative means "killed by that signal".
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1))
}

#[cfg(not(unix))]
fn exit_code_of(status: ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

impl Run {
    /// `Some(code)` once the process has exited, `None` while it runs.
    fn poll_exit(&self) -> Option<i32> {
        match lock(&self.child).try_wait() {
            Ok(status) => status,
            Err(_) => Some(-1),
        }
    }

    fn wait_exit(&self, timeout: Option<Duration>) -> Option<i32> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            if let Some(code) = self.poll_exit() {
                return Some(code);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return None;
            }
            thread::sleep(POLL);
        }
    }

    fn wait_reader_done(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !self.reader_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
    }

    fn write_line(&self, text: &str) -> io::Result<()> {
        let mut writer = lock(&self.writer);
        writer.write_all(format!("{text}\n").as_bytes())?;
        writer.flush()
    }
}

#[derive(Default)]
struct ServerState {
    run: Option<Arc<Run>>,
    pending_exit_code: Option<i32>,
    started_at: f64,
    pending_properties: Vec<(String, String)>,
    pending_mods: Vec<(String, String, bool)>,
}

pub struct Server {
    pub spec: ServerSpec,
    ready_re: Regex,
    effective_type: Mutex<ServerType>,
    state: Mutex<ServerState>,
}

impl Server {
    fn new(spec: ServerSpec) -> (Self, Option<String>) {
        let effective_type = detect_server_type(&spec);
        let (ready_re, warning) = match Regex::new(&spec.ready_pattern) {
            Ok(re) => (re, None),
            Err(err) => (
                Regex::new(DEFAULT_READY_PATTERN).expect("default pattern is valid"),
                Some(format!(
                    "[invalid ready_pattern, using the default instead: {err}]"
                )),
            ),
        };
        (
            Self {
                spec,
                ready_re,
                effective_type: Mutex::new(effective_type),
                state: Mutex::new(ServerState::default()),
            },
            warning,
        )
    }

    fn current_run(&self) -> Option<Arc<Run>> {
        lock(&self.state).run.clone()
    }

    fn running_run(&self) -> Option<Arc<Run>> {
        self.current_run().filter(|r| r.poll_exit().is_none())
    }

    pub fn is_running(&self) -> bool {
        self.running_run().is_some()
    }
}

struct Inner {
    servers: RwLock<Vec<Arc<Server>>>,
    /// Servers that were removed from the config while still running. They
    /// stay supervised so quitting still shuts them down.
    orphans: Mutex<Vec<Arc<Server>>>,
    tx: Sender<CoreEvent>,
    shutdown: AtomicBool,
    poller_stop: AtomicBool,
    resources: Mutex<ResourceMonitor>,
}

/// Owns every server's process lifecycle. Cheap to clone (it's an `Arc`).
#[derive(Clone)]
pub struct ServerManager {
    inner: Arc<Inner>,
}

impl ServerManager {
    pub fn new(tx: Sender<CoreEvent>) -> Self {
        Self {
            inner: Arc::new(Inner {
                servers: RwLock::new(Vec::new()),
                orphans: Mutex::new(Vec::new()),
                tx,
                shutdown: AtomicBool::new(false),
                poller_stop: AtomicBool::new(false),
                resources: Mutex::new(ResourceMonitor::new()),
            }),
        }
    }

    fn emit(&self, event: CoreEvent) {
        let _ = self.inner.tx.send(event);
    }

    fn log(&self, name: &str, line: impl Into<String>) {
        self.emit(CoreEvent::Log {
            server: name.to_string(),
            line: line.into(),
        });
    }

    fn status(&self, name: &str) {
        self.emit(CoreEvent::Status {
            server: name.to_string(),
        });
    }

    /// Replace the configured servers. A server that is currently running
    /// and still configured under the same name is kept as-is (edits to it
    /// apply after its next restart); one that was removed while running
    /// stays supervised in the background.
    pub fn load(&self, specs: Vec<ServerSpec>) {
        let mut guard = self
            .inner
            .servers
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let old = std::mem::take(&mut *guard);
        let mut next: Vec<Arc<Server>> = Vec::with_capacity(specs.len());
        for spec in specs {
            if let Some(prev) = old
                .iter()
                .find(|s| s.spec.name == spec.name && s.is_running())
            {
                next.push(prev.clone());
                continue;
            }
            let (server, warning) = Server::new(spec);
            if let Some(warning) = warning {
                self.log(&server.spec.name, warning);
            }
            next.push(Arc::new(server));
        }
        let mut orphans = lock(&self.inner.orphans);
        orphans.retain(|s| s.is_running());
        for server in old {
            if server.is_running() && !next.iter().any(|n| Arc::ptr_eq(n, &server)) {
                orphans.push(server);
            }
        }
        *guard = next;
    }

    fn get(&self, name: &str) -> Option<Arc<Server>> {
        let servers = self.inner.servers.read().unwrap_or_else(|e| e.into_inner());
        servers.iter().find(|s| s.spec.name == name).cloned()
    }

    fn all_servers(&self) -> Vec<Arc<Server>> {
        let mut all: Vec<Arc<Server>> = self
            .inner
            .servers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        all.extend(lock(&self.inner.orphans).iter().cloned());
        all
    }

    pub fn names(&self) -> Vec<String> {
        let servers = self.inner.servers.read().unwrap_or_else(|e| e.into_inner());
        servers.iter().map(|s| s.spec.name.clone()).collect()
    }

    pub fn spec(&self, name: &str) -> Option<ServerSpec> {
        self.get(name).map(|s| s.spec.clone())
    }

    pub fn info(&self, name: &str) -> Option<ServerInfo> {
        let server = self.get(name)?;
        let (run, pending_exit_code, started_at) = {
            let st = lock(&server.state);
            (st.run.clone(), st.pending_exit_code, st.started_at)
        };
        Some(ServerInfo {
            running: run.as_ref().is_some_and(|r| r.poll_exit().is_none()),
            ready: run.as_ref().is_some_and(|r| r.ready.load(Ordering::SeqCst)),
            pending_exit_code,
            started_at,
        })
    }

    pub fn any_running(&self) -> bool {
        self.all_servers().iter().any(|s| s.is_running())
    }

    /// CPU%/RAM for a running server's whole process tree.
    pub fn usage(&self, name: &str) -> Option<Usage> {
        let run = self.get(name)?.running_run()?;
        let usage = lock(&self.inner.resources).sample(run.pid);
        usage
    }

    /// Sample every running server on a background thread and report the
    /// results as [`CoreEvent::Resources`], so the UI thread never waits on
    /// a `/proc` scan.
    pub fn start_resource_poller(&self, interval: Duration) {
        let manager = self.clone();
        let spawned = thread::Builder::new()
            .name("resource-poller".into())
            .spawn(move || {
                while !manager.inner.poller_stop.load(Ordering::SeqCst) {
                    for name in manager.names() {
                        if let Some(usage) = manager.usage(&name) {
                            manager.emit(CoreEvent::Resources {
                                server: name,
                                usage: Some(usage),
                            });
                        }
                    }
                    thread::sleep(interval);
                }
            });
        drop(spawned);
    }

    pub fn stop_resource_poller(&self) {
        self.inner.poller_stop.store(true, Ordering::SeqCst);
    }

    // ------------------------------------------------------------ actions
    pub fn start(&self, name: &str) {
        let Some(server) = self.get(name) else {
            self.log(name, "[unknown server]");
            return;
        };
        if let Some(previous) = server.current_run().filter(|run| run.poll_exit().is_some()) {
            previous.wait_reader_done(READER_JOIN_WAIT);
            self.apply_pending_changes(&server);
        }
        if let Some(run) = server.running_run() {
            if *lock(&server.effective_type) == ServerType::Horizon
                && super::horizon::has_endpoint(Path::new(&server.spec.cwd))
            {
                match super::horizon::HorizonClient::start_server_from_dir(Path::new(
                    &server.spec.cwd,
                )) {
                    Ok(true) => {
                        run.ready.store(false, Ordering::SeqCst);
                        self.log(name, "[starting Horizon game...]");
                        self.status(name);
                    }
                    Ok(false) => self.log(name, "[already running or starting]"),
                    Err(error) => self.log(name, format!("[Horizon start failed: {error}]")),
                }
            } else {
                self.log(name, "[already running]");
            }
            return;
        }
        let mut state = lock(&server.state);
        if state.run.as_ref().is_some_and(|r| r.poll_exit().is_none()) {
            drop(state);
            self.log(name, "[already running]");
            return;
        }
        if !Path::new(&server.spec.cwd).is_dir() {
            drop(state);
            self.log(name, format!("[cwd not found: {}]", server.spec.cwd));
            return;
        }
        let (run, reader, spawn_warning) = match spawn_server(&server.spec) {
            Ok(spawned) => spawned,
            Err(err) => {
                drop(state);
                self.log(name, format!("[failed to start: {err}]"));
                return;
            }
        };
        state.run = Some(run.clone());
        state.pending_exit_code = None;
        state.started_at = unix_now();
        drop(state);
        if let Some(warning) = spawn_warning {
            self.log(name, warning);
        }

        let manager = self.clone();
        let reader_server = server.clone();
        let reader_run = run.clone();
        let spawned = thread::Builder::new()
            .name(format!("reader-{name}"))
            .spawn(move || manager.reader_loop(&reader_server, &reader_run, reader));
        if let Err(err) = spawned {
            self.log(name, format!("[failed to start reader thread: {err}]"));
            run.reader_done.store(true, Ordering::SeqCst);
        }
        if server.spec.server_type == ServerType::Auto
            && *lock(&server.effective_type) == ServerType::Auto
        {
            let manager = self.clone();
            let watched_server = server.clone();
            let watched_run = run.clone();
            let _ = thread::Builder::new()
                .name(format!("detect-{name}"))
                .spawn(move || {
                    thread::sleep(AUTO_BARE_SILENCE);
                    if watched_run.poll_exit().is_none()
                        && !watched_run.output_seen.load(Ordering::SeqCst)
                    {
                        let mut kind = lock(&watched_server.effective_type);
                        if *kind == ServerType::Auto {
                            *kind = ServerType::Bare;
                            drop(kind);
                            manager.log(
                                &watched_server.spec.name,
                                "[auto-detected Bare: no startup output after 60 seconds]",
                            );
                            manager.status(&watched_server.spec.name);
                        }
                    }
                });
        }
        self.status(name);
    }

    fn reader_loop(&self, server: &Arc<Server>, run: &Arc<Run>, mut reader: Box<dyn Read + Send>) {
        let name = server.spec.name.as_str();
        // Horizon logs are polled from its authenticated API. Its supervisor
        // stdout contains the same game log lines, so avoid emitting both.
        let horizon_logs = *lock(&server.effective_type) == ServerType::Horizon;
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                // EIO is how a pty master reports "the slave side is gone".
                Err(_) => break,
            };
            run.output_seen.store(true, Ordering::SeqCst);
            {
                let mut kind = lock(&server.effective_type);
                if *kind == ServerType::Auto {
                    *kind = ServerType::Server;
                }
            }
            pending.extend_from_slice(&chunk[..n]);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                let text = decode_line(&line_bytes[..line_bytes.len() - 1]);
                let is_ready_line = *lock(&server.effective_type) != ServerType::Bare
                    && !run.ready.load(Ordering::SeqCst)
                    && server.ready_re.is_match(&text);
                if !horizon_logs {
                    self.log(name, text);
                }
                if is_ready_line {
                    run.ready.store(true, Ordering::SeqCst);
                    self.status(name);
                }
            }
        }
        if !pending.is_empty() && !horizon_logs {
            self.log(name, decode_line(&pending));
        }

        let code = run.wait_exit(None).unwrap_or(-1);
        self.apply_pending_changes(server);
        lock(&self.inner.resources).forget(name);

        if !self.inner.shutdown.load(Ordering::SeqCst) {
            self.report_exit(server, run, code);
        }
        run.reader_done.store(true, Ordering::SeqCst);
    }

    fn report_exit(&self, server: &Arc<Server>, run: &Arc<Run>, code: i32) {
        let name = server.spec.name.as_str();
        if run.killed.load(Ordering::SeqCst) {
            return; // kill() prints its own "[killed]" and status
        }
        if run.expected_stop.load(Ordering::SeqCst) {
            self.log(name, "[stopped cleanly]");
            self.status(name);
            return;
        }
        if code == 0 {
            self.log(name, "[exited cleanly (code 0)]");
            self.status(name);
            return;
        }
        {
            let mut state = lock(&server.state);
            // A stale run (one that was already replaced by a restart)
            // must not mark the new run as crashed.
            if !state
                .run
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, run))
            {
                return;
            }
            state.pending_exit_code = Some(code);
        }
        self.status(name);
        self.emit(CoreEvent::Crash {
            server: name.to_string(),
            code,
        });
    }

    /// Save server.properties immediately when stopped, or stage the updates
    /// for the next process exit when the server is running. Returns true if staged.
    pub fn save_properties(&self, name: &str, updates: &[(String, String)]) -> io::Result<bool> {
        let server = self.get(name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("unknown server: {name}"))
        })?;
        if let Some(previous) = server.current_run().filter(|run| run.poll_exit().is_some()) {
            previous.wait_reader_done(READER_JOIN_WAIT);
            self.apply_pending_changes(&server);
        }
        let mut state = lock(&server.state);
        if state
            .run
            .as_ref()
            .is_some_and(|run| run.poll_exit().is_none())
        {
            for (key, value) in updates {
                match state
                    .pending_properties
                    .iter_mut()
                    .find(|(existing, _)| existing == key)
                {
                    Some(entry) => entry.1 = value.clone(),
                    None => state.pending_properties.push((key.clone(), value.clone())),
                }
            }
            drop(state);
            self.log(name, "[server.properties changes scheduled for next stop]");
            return Ok(true);
        }
        drop(state);
        write_properties(
            &Path::new(&server.spec.cwd).join("server.properties"),
            updates,
        )?;
        Ok(false)
    }

    /// Toggle a mod/plugin immediately when stopped, or stage its desired state
    /// for the next process exit. Repeated toggles replace the earlier request.
    pub fn toggle_mod(
        &self,
        name: &str,
        kind: &str,
        mod_name: &str,
        enabled: bool,
    ) -> io::Result<bool> {
        if kind != "mods" && kind != "plugins" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "kind must be mods or plugins",
            ));
        }
        let server = self.get(name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("unknown server: {name}"))
        })?;
        if let Some(previous) = server.current_run().filter(|run| run.poll_exit().is_some()) {
            previous.wait_reader_done(READER_JOIN_WAIT);
            self.apply_pending_changes(&server);
        }
        if !mod_name.ends_with(".jar") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a .jar file: {mod_name:?}"),
            ));
        }
        let mut state = lock(&server.state);
        if state
            .run
            .as_ref()
            .is_some_and(|run| run.poll_exit().is_none())
        {
            match state
                .pending_mods
                .iter_mut()
                .find(|(k, n, _)| k == kind && n == mod_name)
            {
                Some(entry) => entry.2 = enabled,
                None => state
                    .pending_mods
                    .push((kind.to_string(), mod_name.to_string(), enabled)),
            }
            drop(state);
            self.log(
                name,
                format!(
                    "[{kind}/{mod_name} {} scheduled for next stop]",
                    if enabled { "enable" } else { "disable" }
                ),
            );
            return Ok(true);
        }
        drop(state);
        toggle_entry(Path::new(&server.spec.cwd), kind, mod_name, enabled)?;
        Ok(false)
    }

    fn apply_pending_changes(&self, server: &Arc<Server>) {
        let (properties, mods) = {
            let mut state = lock(&server.state);
            (
                std::mem::take(&mut state.pending_properties),
                std::mem::take(&mut state.pending_mods),
            )
        };
        if properties.is_empty() && mods.is_empty() {
            return;
        }
        let cwd = Path::new(&server.spec.cwd);
        if !properties.is_empty() {
            match write_properties(&cwd.join("server.properties"), &properties) {
                Ok(()) => self.log(
                    &server.spec.name,
                    format!(
                        "[applied {} scheduled server.properties change(s)]",
                        properties.len()
                    ),
                ),
                Err(error) => self.log(
                    &server.spec.name,
                    format!("[failed to apply scheduled server.properties changes: {error}]"),
                ),
            }
        }
        for (kind, name, enabled) in mods {
            match toggle_entry(cwd, &kind, &name, enabled) {
                Ok(()) => self.log(
                    &server.spec.name,
                    format!(
                        "[applied scheduled {kind} change: {name} {}]",
                        if enabled { "enabled" } else { "disabled" }
                    ),
                ),
                Err(error) => self.log(
                    &server.spec.name,
                    format!("[failed to apply scheduled {kind} change for {name}: {error}]"),
                ),
            }
        }
    }

    pub fn send(&self, name: &str, text: &str) {
        let Some(server) = self.get(name) else {
            self.log(name, "[unknown server]");
            return;
        };
        if *lock(&server.effective_type) == ServerType::Horizon
            && super::horizon::has_endpoint(Path::new(&server.spec.cwd))
        {
            if let Err(error) = super::horizon::HorizonClient::send_command_from_dir(
                Path::new(&server.spec.cwd),
                text,
            ) {
                self.log(name, format!("[Horizon command failed: {error}]"));
            }
            return;
        }
        if *lock(&server.effective_type) == ServerType::Bare {
            self.log(name, "[Bare processes do not accept console commands]");
            return;
        }
        let Some(run) = server.running_run() else {
            self.log(name, "[not responding]");
            return;
        };
        if run.write_line(text).is_err() {
            self.log(name, "[not responding]");
        }
    }

    /// Graceful stop: send the stop command and wait. Blocks for up to
    /// `timeout`, so call it from a worker thread.
    pub fn stop(&self, name: &str, timeout: Duration) {
        let Some(server) = self.get(name) else {
            self.log(name, "[not running]");
            return;
        };
        let Some(run) = server.running_run() else {
            self.log(name, "[not running]");
            return;
        };
        // Bare processes have no console command channel; terminate their tree.
        if *lock(&server.effective_type) == ServerType::Bare {
            self.kill(name);
            return;
        }
        run.expected_stop.store(true, Ordering::SeqCst);
        self.log(name, "[stopping...]");
        let stopped_via_horizon = *lock(&server.effective_type) == ServerType::Horizon
            && super::horizon::has_endpoint(Path::new(&server.spec.cwd));
        let stop_result = if stopped_via_horizon {
            super::horizon::HorizonClient::stop_server_from_dir(Path::new(&server.spec.cwd))
        } else {
            run.write_line(&server.spec.stop_command)
                .map_err(|error| error.to_string())
        };
        if let Err(error) = stop_result {
            self.log(name, format!("[stop request failed: {error}]"));
            // A stale/unreachable API file should not prevent the traditional
            // console stop from working as a fallback.
            if stopped_via_horizon && run.write_line(&server.spec.stop_command).is_err() {
                self.log(name, "[not responding]");
            }
        }
        match run.wait_exit(Some(timeout)) {
            Some(_) => {
                run.wait_reader_done(READER_JOIN_WAIT);
                self.apply_pending_changes(&server);
            }
            None => {
                self.log(name, "[did not stop in time]");
                // From here on an exit is no longer "expected".
                run.expected_stop.store(false, Ordering::SeqCst);
            }
        }
        self.status(name);
        lock(&self.inner.resources).forget(name);
    }

    /// Kill the process and everything under it. A bash launch script
    /// usually `exec`s into java (no child left behind), but a wrapper that
    /// spawns java as a real child would otherwise leave it running orphaned.
    #[cfg(unix)]
    fn kill_tree(&self, run: &Run) {
        let descendants = descendant_pids(run.pid);
        // The server is its own session leader (setsid), so its pid is also
        // its process group id - this takes out everything still in it.
        let _ = killpg(Pid::from_raw(run.pid as i32), Signal::SIGKILL);
        // ...and anything that moved itself into a different group.
        for pid in descendants {
            let _ = kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
        let _ = lock(&run.child).kill();
    }

    /// `taskkill /T` walks the process tree for us (java is usually a child
    /// of a `.bat` wrapper there), `/F` forces it.
    #[cfg(not(unix))]
    fn kill_tree(&self, run: &Run) {
        let mut command = Command::new("taskkill");
        command
            .args(["/PID", &run.pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        super::util::hide_window(&mut command);
        let _ = command.status();
        let _ = lock(&run.child).kill();
    }

    pub fn kill(&self, name: &str) {
        let Some(run) = self.get(name).and_then(|s| s.running_run()) else {
            self.log(name, "[not running]");
            return;
        };
        run.expected_stop.store(true, Ordering::SeqCst);
        run.killed.store(true, Ordering::SeqCst);
        self.kill_tree(&run);
        run.wait_exit(Some(KILL_WAIT));
        run.wait_reader_done(READER_JOIN_WAIT);
        self.log(name, "[killed]");
        self.status(name);
        lock(&self.inner.resources).forget(name);
    }

    pub fn restart(&self, name: &str) {
        let Some(server) = self.get(name) else { return };
        if let Some(run) = server.running_run() {
            if *lock(&server.effective_type) == ServerType::Horizon
                && super::horizon::has_endpoint(Path::new(&server.spec.cwd))
            {
                match super::horizon::HorizonClient::restart_server_from_dir(Path::new(
                    &server.spec.cwd,
                )) {
                    Ok(true) => {
                        run.ready.store(false, Ordering::SeqCst);
                        self.log(name, "[restarting Horizon game...]");
                        self.status(name);
                    }
                    Ok(false) => self.log(name, "[Horizon game is already transitioning]"),
                    Err(error) => {
                        self.log(name, format!("[Horizon restart failed: {error}]"));
                    }
                }
                return;
            }
        }
        if server.is_running() {
            self.stop(name, STOP_TIMEOUT);
        }
        lock(&server.state).pending_exit_code = None;
        self.start(name);
    }

    pub fn clear_pending(&self, name: &str) {
        if let Some(server) = self.get(name) {
            lock(&server.state).pending_exit_code = None;
            self.status(name);
        }
    }

    /// Ask every running server to stop, wait (up to `timeout` each), then
    /// force-kill whatever is left. Blocks - call from a worker thread.
    pub fn stop_all(&self, timeout: Duration) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        let all = self.all_servers();
        for server in &all {
            if let Some(run) = server.running_run() {
                if *lock(&server.effective_type) == ServerType::Bare {
                    self.kill(&server.spec.name);
                    continue;
                }
                run.expected_stop.store(true, Ordering::SeqCst);
                let stopped_via_horizon = *lock(&server.effective_type) == ServerType::Horizon
                    && super::horizon::has_endpoint(Path::new(&server.spec.cwd));
                let result = if stopped_via_horizon {
                    super::horizon::HorizonClient::stop_server_from_dir(Path::new(&server.spec.cwd))
                } else {
                    run.write_line(&server.spec.stop_command)
                        .map_err(|error| error.to_string())
                };
                if result.is_err() && stopped_via_horizon {
                    let _ = run.write_line(&server.spec.stop_command);
                }
            }
        }
        for server in &all {
            if let Some(run) = server.current_run() {
                if run.wait_exit(Some(timeout)).is_some() {
                    run.wait_reader_done(READER_JOIN_WAIT);
                    self.apply_pending_changes(server);
                }
            }
        }
        self.force_kill_all();
        self.inner.shutdown.store(false, Ordering::SeqCst);
    }

    pub fn force_kill_all(&self) {
        let all = self.all_servers();
        for server in &all {
            if let Some(run) = server.running_run() {
                run.killed.store(true, Ordering::SeqCst);
                self.kill_tree(&run);
            }
        }
        for server in &all {
            if let Some(run) = server.current_run() {
                if run.wait_exit(Some(Duration::from_secs(10))).is_some() {
                    run.wait_reader_done(READER_JOIN_WAIT);
                    self.apply_pending_changes(server);
                }
            }
        }
    }
}

/// Common control surface used by local and network-backed frontends.
/// Implementations must keep queries cheap and dispatch long-running actions
/// away from the UI thread.
pub trait ServerControl: Send + Sync {
    fn load(&self, specs: Vec<ServerSpec>);
    fn names(&self) -> Vec<String>;
    fn spec(&self, name: &str) -> Option<ServerSpec>;
    fn info(&self, name: &str) -> Option<ServerInfo>;
    fn any_running(&self) -> bool;
    fn usage(&self, name: &str) -> Option<Usage>;
    fn start_resource_poller(&self, interval: Duration);
    fn stop_resource_poller(&self);
    fn start(&self, name: &str);
    fn send(&self, name: &str, text: &str);
    fn save_properties(&self, name: &str, updates: &[(String, String)]) -> io::Result<bool>;
    fn toggle_mod(&self, name: &str, kind: &str, mod_name: &str, enabled: bool)
        -> io::Result<bool>;
    fn stop(&self, name: &str, timeout: Duration);
    fn stop_background(&self, name: &str, timeout: Duration);
    fn kill(&self, name: &str);
    fn restart(&self, name: &str);
    fn restart_background(&self, name: &str);
    fn send_background(&self, name: &str, text: &str) {
        self.send(name, text);
    }
    fn clear_pending(&self, name: &str);
    fn stop_all(&self, timeout: Duration);
    fn force_kill_all(&self);
}

impl ServerControl for ServerManager {
    fn load(&self, specs: Vec<ServerSpec>) {
        ServerManager::load(self, specs)
    }
    fn names(&self) -> Vec<String> {
        ServerManager::names(self)
    }
    fn spec(&self, name: &str) -> Option<ServerSpec> {
        ServerManager::spec(self, name)
    }
    fn info(&self, name: &str) -> Option<ServerInfo> {
        ServerManager::info(self, name)
    }
    fn any_running(&self) -> bool {
        ServerManager::any_running(self)
    }
    fn usage(&self, name: &str) -> Option<Usage> {
        ServerManager::usage(self, name)
    }
    fn start_resource_poller(&self, interval: Duration) {
        ServerManager::start_resource_poller(self, interval)
    }
    fn stop_resource_poller(&self) {
        ServerManager::stop_resource_poller(self)
    }
    fn start(&self, name: &str) {
        ServerManager::start(self, name)
    }
    fn send(&self, name: &str, text: &str) {
        ServerManager::send(self, name, text)
    }
    fn save_properties(&self, name: &str, updates: &[(String, String)]) -> io::Result<bool> {
        ServerManager::save_properties(self, name, updates)
    }
    fn toggle_mod(
        &self,
        name: &str,
        kind: &str,
        mod_name: &str,
        enabled: bool,
    ) -> io::Result<bool> {
        ServerManager::toggle_mod(self, name, kind, mod_name, enabled)
    }
    fn stop(&self, name: &str, timeout: Duration) {
        ServerManager::stop(self, name, timeout)
    }
    fn stop_background(&self, name: &str, timeout: Duration) {
        let manager = self.clone();
        let name = name.to_string();
        thread::spawn(move || manager.stop(&name, timeout));
    }
    fn kill(&self, name: &str) {
        ServerManager::kill(self, name)
    }
    fn restart(&self, name: &str) {
        ServerManager::restart(self, name)
    }
    fn restart_background(&self, name: &str) {
        let manager = self.clone();
        let name = name.to_string();
        thread::spawn(move || manager.restart(&name));
    }
    fn clear_pending(&self, name: &str) {
        ServerManager::clear_pending(self, name)
    }
    fn stop_all(&self, timeout: Duration) {
        ServerManager::stop_all(self, timeout)
    }
    fn force_kill_all(&self) {
        ServerManager::force_kill_all(self)
    }
}

fn decode_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches('\r')
        .to_string()
}

#[cfg(unix)]
fn set_cloexec(fd: &impl AsRawFd) -> io::Result<()> {
    fcntl(fd.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
        .map(|_| ())
        .map_err(io::Error::from)
}

/// Launch `spec.command` attached to a fresh pty in its own session.
/// Returns the run plus a reader handle onto the pty master.
#[cfg(unix)]
fn spawn_server(spec: &ServerSpec) -> io::Result<(Arc<Run>, Box<dyn Read + Send>, Option<String>)> {
    let (program, args) = spec
        .command
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;

    let winsize = Winsize {
        ws_row: 24,
        ws_col: 200,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(Some(&winsize), None).map_err(io::Error::from)?;
    // Neither end may leak into the child (or into other servers' children).
    set_cloexec(&pty.master)?;
    set_cloexec(&pty.slave)?;

    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&spec.cwd)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(pty.slave.try_clone()?))
        .stdout(Stdio::from(pty.slave.try_clone()?))
        .stderr(Stdio::from(pty.slave));
    // SAFETY: the closure only calls setsid(), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| setsid().map(|_| ()).map_err(io::Error::from));
    }
    let child = command.spawn()?;
    // Drop our copies of the slave end so the master sees EOF when the
    // server (and anything it spawned) is gone.
    drop(command);

    let master = std::fs::File::from(pty.master);
    let reader = master.try_clone()?;
    let run = Arc::new(Run {
        pid: child.id(),
        child: Mutex::new(ManagedChild::Std(child)),
        writer: Mutex::new(Box::new(master)),
        expected_stop: AtomicBool::new(false),
        killed: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        output_seen: AtomicBool::new(false),
    });
    Ok((run, Box::new(reader), None))
}

/// Pipe-based launch for platforms without ptys (Windows). stdout and
/// stderr share one pipe so lines arrive interleaved in the order written,
/// like on a terminal. When explicitly requested, Windows first tries a
/// ConPTY and falls back to these pipes on any failure.
#[cfg(not(unix))]
fn spawn_server(spec: &ServerSpec) -> io::Result<(Arc<Run>, Box<dyn Read + Send>, Option<String>)> {
    let (program, args) = spec
        .command
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;

    #[cfg(windows)]
    if spec.use_conpty {
        match spawn_conpty_server(spec, program, args) {
            Ok((run, reader)) => return Ok((run, reader, None)),
            Err(err) => {
                let warning = format!("[ConPTY unavailable, falling back to pipes: {err}]");
                let (run, reader) = spawn_pipe_server(spec, program, args)?;
                return Ok((run, reader, Some(warning)));
            }
        }
    }

    let (run, reader) = spawn_pipe_server(spec, program, args)?;
    Ok((run, reader, None))
}

#[cfg(not(unix))]
fn spawn_pipe_server(
    spec: &ServerSpec,
    program: &str,
    args: &[String],
) -> io::Result<(Arc<Run>, Box<dyn Read + Send>)> {
    let (reader, output) = io::pipe()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&spec.cwd)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(output);
    super::util::hide_window(&mut command);
    let mut child = command.spawn()?;
    drop(command);
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("no stdin pipe"))?;
    let run = Arc::new(Run {
        pid: child.id(),
        child: Mutex::new(ManagedChild::Std(child)),
        writer: Mutex::new(Box::new(stdin)),
        expected_stop: AtomicBool::new(false),
        killed: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        output_seen: AtomicBool::new(false),
    });
    Ok((run, Box::new(reader)))
}

#[cfg(windows)]
fn spawn_conpty_server(
    spec: &ServerSpec,
    program: &str,
    args: &[String],
) -> io::Result<(Arc<Run>, Box<dyn Read + Send>)> {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(io::Error::other)?;

    let mut command = CommandBuilder::new(program);
    command.args(args);
    command.cwd(&spec.cwd);
    command.env("TERM", "xterm-256color");

    // Acquire both I/O handles before spawning, so an I/O setup error
    // cannot leave an already-started server orphaned.
    let reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
    let writer = pair.master.take_writer().map_err(io::Error::other)?;
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(io::Error::other)?;
    drop(pair.slave);

    let pid = match child.process_id() {
        Some(pid) => pid,
        None => {
            let _ = portable_pty::ChildKiller::kill(child.as_mut());
            return Err(io::Error::other("ConPTY child did not expose a process ID"));
        }
    };

    let run = Arc::new(Run {
        pid,
        child: Mutex::new(ManagedChild::Pty(child)),
        writer: Mutex::new(writer),
        expected_stop: AtomicBool::new(false),
        killed: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        output_seen: AtomicBool::new(false),
    });
    Ok((run, reader))
}

#[cfg(all(test, windows))]
mod windows_conpty_tests {
    use super::*;

    #[test]
    #[ignore = "ConPTY is opt-in and currently fails on the GitHub Actions Windows runner; run manually when investigating ConPTY"]
    fn opt_in_conpty_launches_a_console_process_and_streams_its_output() {
        let cwd = std::env::current_dir().unwrap();
        let system_root =
            std::env::var_os("SystemRoot").expect("Windows test runner did not define SystemRoot");
        let cmd_exe = std::path::PathBuf::from(&system_root)
            .join("System32")
            .join("cmd.exe");

        // Establish that cmd.exe itself can start in this runner before
        // attributing a child-startup failure to ConPTY.
        let baseline = std::process::Command::new(&cmd_exe)
            .args(["/D", "/S", "/C", "echo MCMANAGER_DIRECT_OK"])
            .current_dir(&cwd)
            .output()
            .expect("could not start the direct cmd.exe baseline");
        assert!(
            baseline.status.success(),
            "direct cmd.exe baseline failed: status={:?}, stdout={:?}, stderr={:?}, SystemRoot={:?}",
            baseline.status,
            String::from_utf8_lossy(&baseline.stdout),
            String::from_utf8_lossy(&baseline.stderr),
            system_root,
        );

        let cmd_exe = cmd_exe.to_str().expect("cmd.exe path was not Unicode");
        let mut spec = ServerSpec::new(
            "ConPTY test",
            &[cmd_exe, "/D", "/S", "/C", "echo MCMANAGER_CONPTY_OK"],
            cwd.to_str().unwrap(),
        );
        spec.use_conpty = true;

        let (run, mut reader, warning) = spawn_server(&spec).unwrap();
        let exit_code = run.wait_exit(Some(Duration::from_secs(10)));
        assert_eq!(exit_code, Some(0), "console process did not exit cleanly");

        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();

        assert!(
            output.contains("MCMANAGER_CONPTY_OK"),
            "server output was {output:?}; fallback warning: {warning:?}"
        );
        assert!(
            warning.is_none(),
            "ConPTY should be available on the Windows CI runner: {warning:?}"
        );
    }
}

#[cfg(test)]
mod server_type_tests {
    use super::*;

    #[test]
    fn detects_velocity_and_bungee_waterfall_proxy_markers() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = ServerSpec::new("proxy", &["java"], dir.path().to_str().unwrap());
        std::fs::write(dir.path().join("velocity.toml"), "[servers]").unwrap();
        assert_eq!(detect_server_type(&spec), ServerType::Proxy);
        std::fs::remove_file(dir.path().join("velocity.toml")).unwrap();
        std::fs::write(
            dir.path().join("config.yml"),
            "listeners:\n- query_port: 25577\nservers:\n  lobby:\n    address: localhost:25565\n",
        )
        .unwrap();
        assert_eq!(detect_server_type(&spec), ServerType::Proxy);
        std::fs::write(dir.path().join("config.yml"), "motd: hello\nservers: 2\n").unwrap();
        assert_eq!(detect_server_type(&spec), ServerType::Auto);
        spec.server_type = ServerType::Server;
        assert_eq!(detect_server_type(&spec), ServerType::Server);
    }

    #[test]
    fn detects_horizon_directory_and_explicit_bare() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = ServerSpec::new("test", &["java"], dir.path().to_str().unwrap());
        std::fs::create_dir(dir.path().join(".horizon")).unwrap();
        assert_eq!(detect_server_type(&spec), ServerType::Horizon);
        spec.server_type = ServerType::Bare;
        assert_eq!(detect_server_type(&spec), ServerType::Bare);
    }
}
