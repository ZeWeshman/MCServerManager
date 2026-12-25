//! Asynchronous WebSocket client for independent MCServerManager frontends.
//!
//! Connection setup is explicit; after that, requests are multiplexed over a
//! background I/O thread. Responses are matched by request ID and pushed
//! events are delivered on a separate receiver, so a slow request never
//! blocks event handling or the UI thread.

use std::collections::HashMap;
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::thread;
use std::time::Duration;

use crate::core::{
    servers_from_config, Config, CoreEvent, ServerControl, ServerInfo, ServerSpec, Usage,
};

use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{connect, Error as WsError, Message, WebSocket};

const IO_TICK: Duration = Duration::from_millis(20);

/// A client-side connection to a running MCServerManager network backend.
pub struct NetworkClient {
    commands: Sender<Command>,
    events: Mutex<Receiver<Value>>,
    connected: Arc<AtomicBool>,
    request_counter: AtomicU64,
}

enum Command {
    Request {
        id: String,
        method: String,
        params: Value,
        response: Sender<Result<Value, String>>,
    },
    Subscribe {
        id: String,
        servers: Vec<String>,
        response: Sender<Result<Value, String>>,
    },
    Unsubscribe {
        id: String,
        servers: Vec<String>,
        response: Sender<Result<Value, String>>,
    },
    CancelPending(String),
    Close,
}

impl NetworkClient {
    /// Connect to the configured local backend, starting the companion
    /// `mcmanager-net` process if no backend is listening yet. The daemon is
    /// independent of the frontend lifetime, so other frontends can attach
    /// after this one exits.
    pub fn connect_or_start(config_path: &Path, config: &Config) -> Result<Arc<Self>, String> {
        let host = match config.network.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" => "::1",
            value => value,
        };
        if !matches!(
            config.network.host.as_str(),
            "127.0.0.1" | "localhost" | "::1"
        ) && config.network.token.as_deref().is_none_or(str::is_empty)
        {
            return Err(
                "refusing to auto-start a non-loopback backend without an authentication token"
                    .into(),
            );
        }
        let authority = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let url = format!("ws://{authority}:{}", config.network.port);
        if let Ok(client) = Self::connect(&url, config.network.token.as_deref()) {
            return Ok(Arc::new(client));
        }

        let current_exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let sibling = current_exe.parent().map(|parent| {
            parent.join(if cfg!(windows) {
                "mcmanager-net.exe"
            } else {
                "mcmanager-net"
            })
        });
        let executable = sibling
            .filter(|path| path.is_file())
            .unwrap_or_else(|| Path::new("mcmanager-net").to_path_buf());
        let mut command = ProcessCommand::new(&executable);
        command
            .arg("--config")
            .arg(config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // A GUI launch should not flash a separate console for the daemon.
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn().map_err(|error| {
            format!(
                "could not start backend '{}': {error}",
                executable.display()
            )
        })?;

        let mut last_error = String::new();
        for _ in 0..100 {
            match Self::connect(&url, config.network.token.as_deref()) {
                Ok(client) => return Ok(Arc::new(client)),
                Err(error) => last_error = error,
            }
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                // Another frontend may have won the startup race and bound
                // the port just before this child exited with EADDRINUSE.
                if let Ok(client) = Self::connect(&url, config.network.token.as_deref()) {
                    return Ok(Arc::new(client));
                }
                return Err(format!(
                    "backend process exited with {status}; last connection error: {last_error}"
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "backend did not become available at {url}: {last_error}"
        ))
    }

    /// Connect to a `ws://` or `wss://` endpoint. If the server requires a
    /// token, it is sent as the first application frame before the I/O worker
    /// starts. This method performs the initial connection handshake.
    pub fn connect(url: &str, token: Option<&str>) -> Result<Self, String> {
        let (mut socket, _) = connect(url).map_err(|error| error.to_string())?;
        match socket.get_mut() {
            MaybeTlsStream::Plain(stream) => {
                stream
                    .set_read_timeout(Some(IO_TICK))
                    .map_err(|error| error.to_string())?;
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .map_err(|error| error.to_string())?;
                stream
                    .set_nodelay(true)
                    .map_err(|error| error.to_string())?;
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }

        if let Some(token) = token {
            socket
                .send(Message::text(
                    json!({"type": "auth", "token": token}).to_string(),
                ))
                .map_err(|error| error.to_string())?;
            socket.flush().map_err(|error| error.to_string())?;
        }

        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let connected = Arc::new(AtomicBool::new(true));
        let worker_connected = connected.clone();
        thread::Builder::new()
            .name("net-client-io".into())
            .spawn(move || run_io(socket, command_rx, event_tx, worker_connected))
            .map_err(|error| error.to_string())?;

        Ok(Self {
            commands: command_tx,
            events: Mutex::new(event_rx),
            connected,
            request_counter: AtomicU64::new(1),
        })
    }

    /// Queue a request and return immediately with a receiver for its result.
    /// This is the preferred API for GUI/TUI event handlers.
    pub fn request_async(
        &self,
        method: impl Into<String>,
        params: Value,
    ) -> Result<Receiver<Result<Value, String>>, String> {
        if !self.is_connected() {
            return Err("network client is disconnected".into());
        }
        let id = self
            .request_counter
            .fetch_add(1, Ordering::Relaxed)
            .to_string();
        let (response_tx, response_rx) = mpsc::channel();
        self.commands
            .send(Command::Request {
                id,
                method: method.into(),
                params,
                response: response_tx,
            })
            .map_err(|_| "network client is disconnected".to_string())?;
        Ok(response_rx)
    }

    /// Convenience blocking request. Do not call this from a UI/render
    /// thread; use [`request_async`](Self::request_async) there instead.
    pub fn request(
        &self,
        method: impl Into<String>,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.request_async(method, params)?
            .recv_timeout(timeout)
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => "network request timed out".to_string(),
                RecvTimeoutError::Disconnected => "network client is disconnected".to_string(),
            })?
    }

    /// Subscribe to pushed events for the listed server names.
    pub fn subscribe(&self, servers: impl IntoIterator<Item = String>) -> Result<(), String> {
        self.subscription_request(true, servers.into_iter().collect())
    }

    /// Stop receiving pushed events for the listed server names.
    pub fn unsubscribe(&self, servers: impl IntoIterator<Item = String>) -> Result<(), String> {
        self.subscription_request(false, servers.into_iter().collect())
    }

    fn subscription_request(&self, subscribe: bool, servers: Vec<String>) -> Result<(), String> {
        let id = self
            .request_counter
            .fetch_add(1, Ordering::Relaxed)
            .to_string();
        let (response_tx, response_rx) = mpsc::channel();
        let cancel_id = id.clone();
        let command = if subscribe {
            Command::Subscribe {
                id,
                servers,
                response: response_tx,
            }
        } else {
            Command::Unsubscribe {
                id,
                servers,
                response: response_tx,
            }
        };
        self.commands
            .send(command)
            .map_err(|_| "network client is disconnected".to_string())?;
        match response_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => {
                let _ = self.commands.send(Command::CancelPending(cancel_id));
                Err("subscription request timed out".into())
            }
            Err(RecvTimeoutError::Disconnected) => Err("network client is disconnected".into()),
        }
    }

    /// Receive the next pushed event, if one is already available.
    pub fn try_recv_event(&self) -> Result<Option<Value>, String> {
        match self
            .events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .try_recv()
        {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("network client is disconnected".into()),
        }
    }

    /// Wait briefly for a pushed event. A timeout is not a disconnection.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Result<Option<Value>, String> {
        match self
            .events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .recv_timeout(timeout)
        {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("network client is disconnected".into()),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Ask the worker to close the socket. Also called automatically on drop.
    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }
}

impl Drop for NetworkClient {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

fn run_io(
    mut socket: WebSocket<MaybeTlsStream<TcpStream>>,
    commands: Receiver<Command>,
    events: Sender<Value>,
    connected: Arc<AtomicBool>,
) {
    let mut pending: HashMap<String, Sender<Result<Value, String>>> = HashMap::new();
    let mut close = false;

    while !close {
        loop {
            match commands.try_recv() {
                Ok(Command::Request {
                    id,
                    method,
                    params,
                    response,
                }) => {
                    let message = json!({
                        "type": "request", "id": id, "method": method, "params": params
                    });
                    match socket.send(Message::text(message.to_string())) {
                        Ok(()) => {
                            pending.insert(id, response);
                        }
                        Err(error) => {
                            let _ = response.send(Err(error.to_string()));
                            close = true;
                            break;
                        }
                    }
                }
                Ok(Command::Subscribe {
                    id,
                    servers,
                    response,
                }) => {
                    let message = json!({"type": "subscribe", "id": id, "servers": servers});
                    match socket.send(Message::text(message.to_string())) {
                        Ok(()) => {
                            pending.insert(id, response);
                        }
                        Err(error) => {
                            let _ = response.send(Err(error.to_string()));
                            close = true;
                            break;
                        }
                    }
                }
                Ok(Command::Unsubscribe {
                    id,
                    servers,
                    response,
                }) => {
                    let message = json!({"type": "unsubscribe", "id": id, "servers": servers});
                    match socket.send(Message::text(message.to_string())) {
                        Ok(()) => {
                            pending.insert(id, response);
                        }
                        Err(error) => {
                            let _ = response.send(Err(error.to_string()));
                            close = true;
                            break;
                        }
                    }
                }
                Ok(Command::CancelPending(id)) => {
                    pending.remove(&id);
                }
                Ok(Command::Close) => {
                    close = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    close = true;
                    break;
                }
            }
        }
        if close {
            break;
        }

        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                match message.get("type").and_then(Value::as_str) {
                    Some("response") => {
                        let id = message.get("id").map(value_id).unwrap_or_default();
                        if let Some(response) = pending.remove(&id) {
                            let result = if message.get("ok").and_then(Value::as_bool) == Some(true)
                            {
                                Ok(message.get("result").cloned().unwrap_or(Value::Null))
                            } else {
                                Err(message
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .unwrap_or("request failed")
                                    .to_string())
                            };
                            let _ = response.send(result);
                        }
                    }
                    Some("event") => {
                        let _ = events.send(message);
                    }
                    _ => {}
                }
            }
            Ok(Message::Ping(_)) => {
                let _ = socket.flush();
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(error)) if is_timeout(&error) => {
                let _ = socket.flush();
            }
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => break,
            Err(_) => break,
        }
    }

    connected.store(false, Ordering::SeqCst);
    for (_, response) in pending {
        let _ = response.send(Err("network connection closed".into()));
    }
    let _ = socket.close(None);
}

fn value_id(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Cached server-state facade backed by a remote NetworkClient. Queries are
/// memory-only; control operations are queued asynchronously over WebSocket.
pub struct RemoteServerManager {
    client: Arc<NetworkClient>,
    config: RwLock<Config>,
    specs: RwLock<Vec<ServerSpec>>,
    infos: RwLock<HashMap<String, ServerInfo>>,
    usages: RwLock<HashMap<String, Usage>>,
}

impl RemoteServerManager {
    pub fn new(client: Arc<NetworkClient>, config: Config, events: Sender<CoreEvent>) -> Arc<Self> {
        let specs = servers_from_config(&config);
        let manager = Arc::new(Self {
            client: client.clone(),
            config: RwLock::new(config),
            specs: RwLock::new(specs.clone()),
            infos: RwLock::new(HashMap::new()),
            usages: RwLock::new(HashMap::new()),
        });

        for spec in &specs {
            if let Ok(value) = client.request(
                "get_server",
                json!({"server": spec.name}),
                Duration::from_secs(3),
            ) {
                manager.update_info(&spec.name, &value);
            } else {
                manager.write_infos().insert(
                    spec.name.clone(),
                    ServerInfo {
                        running: false,
                        ready: false,
                        pending_exit_code: None,
                        started_at: 0.0,
                    },
                );
            }
        }
        let _ = client.subscribe(specs.iter().map(|spec| spec.name.clone()));

        let weak = Arc::downgrade(&manager);
        thread::Builder::new()
            .name("remote-backend-events".into())
            .spawn(move || remote_event_loop(weak, client, events))
            .expect("failed to start remote backend event loop");
        manager
    }

    pub fn client(&self) -> Arc<NetworkClient> {
        self.client.clone()
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn save_config(&self, config: &Config) -> Result<(), String> {
        self.client.request(
            "save_config",
            json!({"config": config}),
            Duration::from_secs(8),
        )?;
        *self
            .config
            .write()
            .unwrap_or_else(|error| error.into_inner()) = config.clone();
        self.load(servers_from_config(config));
        Ok(())
    }

    fn write_infos(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, ServerInfo>> {
        self.infos
            .write()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn update_info(&self, name: &str, value: &Value) {
        let info = ServerInfo {
            running: value
                .get("running")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ready: value.get("ready").and_then(Value::as_bool).unwrap_or(false),
            pending_exit_code: value
                .get("pending_exit_code")
                .and_then(Value::as_i64)
                .map(|code| code as i32),
            started_at: value
                .get("started_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        };
        self.write_infos().insert(name.to_string(), info);
    }

    fn queue(&self, method: &str, params: Value) {
        if let Ok(response) = self.client.request_async(method, params) {
            thread::spawn(move || {
                let _ = response.recv_timeout(Duration::from_secs(130));
            });
        }
    }
}

impl ServerControl for RemoteServerManager {
    fn load(&self, specs: Vec<ServerSpec>) {
        let old_names: std::collections::HashSet<String> = self
            .specs
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|spec| spec.name.clone())
            .collect();
        let new_names: std::collections::HashSet<String> =
            specs.iter().map(|spec| spec.name.clone()).collect();
        let removed: Vec<String> = old_names.difference(&new_names).cloned().collect();
        let added: Vec<String> = new_names.difference(&old_names).cloned().collect();
        if !removed.is_empty() {
            let _ = self.client.unsubscribe(removed);
        }
        if !added.is_empty() {
            let _ = self.client.subscribe(added.clone());
        }
        *self
            .specs
            .write()
            .unwrap_or_else(|error| error.into_inner()) = specs.clone();
        self.write_infos()
            .retain(|name, _| new_names.contains(name));
        self.usages
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|name, _| new_names.contains(name));
        for spec in specs.iter().filter(|spec| added.contains(&spec.name)) {
            if let Ok(value) = self.client.request(
                "get_server",
                json!({"server": spec.name}),
                Duration::from_secs(3),
            ) {
                self.update_info(&spec.name, &value);
            } else {
                self.write_infos().insert(
                    spec.name.clone(),
                    ServerInfo {
                        running: false,
                        ready: false,
                        pending_exit_code: None,
                        started_at: 0.0,
                    },
                );
            }
        }
    }

    fn names(&self) -> Vec<String> {
        self.specs
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|spec| spec.name.clone())
            .collect()
    }
    fn spec(&self, name: &str) -> Option<ServerSpec> {
        self.specs
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .find(|spec| spec.name == name)
            .cloned()
    }
    fn info(&self, name: &str) -> Option<ServerInfo> {
        self.infos
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(name)
            .copied()
    }
    fn any_running(&self) -> bool {
        self.infos
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .any(|info| info.running)
    }
    fn usage(&self, name: &str) -> Option<Usage> {
        self.usages
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(name)
            .copied()
    }
    fn start_resource_poller(&self, _interval: Duration) {}
    fn stop_resource_poller(&self) {}
    fn start(&self, name: &str) {
        self.queue("start", json!({"server": name}));
    }
    fn send(&self, name: &str, text: &str) {
        self.queue("send", json!({"server": name, "text": text}));
    }
    fn stop(&self, name: &str, timeout: Duration) {
        self.queue(
            "stop",
            json!({"server": name, "timeout": timeout.as_secs_f64()}),
        );
    }
    fn stop_background(&self, name: &str, timeout: Duration) {
        self.stop(name, timeout);
    }
    fn kill(&self, name: &str) {
        self.queue("kill", json!({"server": name}));
    }
    fn restart(&self, name: &str) {
        self.queue("restart", json!({"server": name}));
    }
    fn restart_background(&self, name: &str) {
        self.restart(name);
    }
    fn clear_pending(&self, name: &str) {
        self.queue("clear_pending", json!({"server": name}));
    }
    fn stop_all(&self, timeout: Duration) {
        self.queue("stop_all", json!({"timeout": timeout.as_secs_f64()}));
    }
    fn force_kill_all(&self) {
        self.queue("kill_all", json!({}));
    }
}

fn remote_event_loop(
    manager: Weak<RemoteServerManager>,
    client: Arc<NetworkClient>,
    events: Sender<CoreEvent>,
) {
    loop {
        if manager.upgrade().is_none() {
            break;
        }
        let event = match client.recv_event_timeout(Duration::from_millis(100)) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(_) => break,
        };
        let Some(manager) = manager.upgrade() else {
            break;
        };
        let server = event
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match event.get("event").and_then(Value::as_str) {
            Some("log") => {
                if !server.is_empty() {
                    if let Some(line) = event.get("line").and_then(Value::as_str) {
                        let _ = events.send(CoreEvent::Log {
                            server,
                            line: line.to_string(),
                        });
                    }
                }
            }
            Some("status") => {
                let status = event
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let mut infos = manager.write_infos();
                if let Some(info) = infos.get_mut(&server) {
                    info.running = status == "running"
                        || status == "starting..."
                        || status.starts_with("CRASHED");
                    info.ready = status == "running";
                    if status == "stopped" {
                        info.pending_exit_code = None;
                    }
                }
                drop(infos);
                if status == "running" {
                    if let Ok(value) = client.request(
                        "get_server",
                        json!({"server": server}),
                        Duration::from_secs(3),
                    ) {
                        manager.update_info(&server, &value);
                    }
                }
                let _ = events.send(CoreEvent::Status { server });
            }
            Some("crash") => {
                let code = event.get("exit_code").and_then(Value::as_i64).unwrap_or(-1) as i32;
                if let Some(info) = manager.write_infos().get_mut(&server) {
                    info.running = false;
                    info.ready = false;
                    info.pending_exit_code = Some(code);
                }
                let _ = events.send(CoreEvent::Crash { server, code });
            }
            Some("stats") => {
                if event.get("connected").and_then(Value::as_bool) == Some(true) {
                    let _ = events.send(CoreEvent::CompanionConnected {
                        server: server.clone(),
                    });
                } else if event.get("connected").and_then(Value::as_bool) == Some(false) {
                    let _ = events.send(CoreEvent::CompanionDisconnected {
                        server: server.clone(),
                    });
                }
                if let (Some(mspt), Some(tps)) = (
                    event.get("mspt").and_then(Value::as_f64),
                    event.get("tps").and_then(Value::as_f64),
                ) {
                    let _ = events.send(CoreEvent::Tick { server, mspt, tps });
                }
            }
            Some("players") => {
                let online = event
                    .get("names")
                    .and_then(Value::as_array)
                    .map(|names| {
                        names
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let count = event.get("count").and_then(Value::as_i64).unwrap_or(0);
                let max = event.get("max").and_then(Value::as_i64).unwrap_or(0);
                let _ = events.send(CoreEvent::Players {
                    server,
                    online,
                    count,
                    max,
                });
            }
            Some("resources") => {
                let usage = match event.get("usage") {
                    Some(Value::Object(value))
                        if value.get("unavailable").and_then(Value::as_bool) == Some(true) =>
                    {
                        Some(Usage::Unavailable)
                    }
                    Some(Value::Object(value)) => match (
                        value.get("cpu_percent").and_then(Value::as_f64),
                        value.get("mem_mb").and_then(Value::as_f64),
                    ) {
                        (Some(cpu_percent), Some(mem_mb)) => Some(Usage::Sample {
                            cpu_percent: cpu_percent as f32,
                            mem_mb,
                        }),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(usage) = usage {
                    manager
                        .usages
                        .write()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(server.clone(), usage);
                }
                let _ = events.send(CoreEvent::Resources { server, usage });
            }
            Some("playit_log") => {
                if let Some(line) = event.get("line").and_then(Value::as_str) {
                    let _ = events.send(CoreEvent::PlayitLog(line.to_string()));
                }
            }
            Some("config_changed") => {
                if let Ok(value) = client.request("get_config", json!({}), Duration::from_secs(5)) {
                    if let Ok(config) = serde_json::from_value::<Config>(value) {
                        manager.load(servers_from_config(&config));
                        *manager
                            .config
                            .write()
                            .unwrap_or_else(|error| error.into_inner()) = config;
                        let _ = events.send(CoreEvent::ConfigChanged);
                    }
                }
            }
            _ => {}
        }
    }
}
