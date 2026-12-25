//! Network front-end: exposes the [`ServerManager`] over a WebSocket so
//! non-Rust clients (starting with a client-side Minecraft mod, and the
//! bundled `net-client.html`) can control and observe managed servers in
//! real time. It hosts the shared [`Backend`] used by attached frontends;
//! clients connect independently and observe the same server processes.
//!
//! Wire protocol (JSON text frames), identical to the Python version:
//!
//! * if a token is configured the first frame must be
//!   `{"type":"auth","token":"..."}` within 5 s, else the socket is closed
//!   (code 4001 for a wrong token)
//! * `{"type":"subscribe"|"unsubscribe","servers":[...]}`
//! * `{"type":"request","id":..,"method":..,"params":{..}}` answered with
//!   `{"type":"response","id":..,"ok":true,"result":..}` or `"ok":false,"error":".."`
//! * pushed `{"type":"event","event":"log"|"status"|"crash"|"stats"|"players",...}`
//!   for subscribed servers

pub mod client;

use std::collections::HashSet;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::{Error as WsError, Message, WebSocket};

use crate::core::util::lock;
use crate::core::{
    find_latest_crash_report, list_mod_entries, read_properties, save_config, servers_from_config,
    toggle_mod_entry, write_properties, Backend, Config, CoreEvent, ServerManager, ServerSpec,
    Usage, STOP_ALL_TIMEOUT, STOP_TIMEOUT,
};

pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TICK: Duration = Duration::from_millis(20);

struct Client {
    subscribed: Mutex<HashSet<String>>,
    outgoing: Sender<String>,
}

pub struct NetworkFrontend {
    pub manager: ServerManager,
    backend: Arc<Backend>,
    host: String,
    token: Option<String>,
    owns_backend: bool,
    config_path: Option<PathBuf>,
    config_lock: Mutex<()>,
    clients: Mutex<Vec<Arc<Client>>>,
    stop: AtomicBool,
    request_counter: AtomicU64,
}

impl NetworkFrontend {
    /// `token: None` means no auth handshake at all. Hand the returned
    /// receiver to [`serve`](Self::serve).
    pub fn new(
        specs: Vec<ServerSpec>,
        host: &str,
        token: Option<String>,
    ) -> (Arc<Self>, Receiver<CoreEvent>) {
        let (backend, rx) = Backend::create(specs);
        (Self::build(backend, host, token, true, None), rx)
    }

    /// Create a network frontend with access to the persisted application
    /// config. Config reads/writes are exposed over the API, and a successful
    /// save reloads the shared runtime server set.
    pub fn new_with_config(
        cfg: &Config,
        config_path: PathBuf,
        host: &str,
        token: Option<String>,
    ) -> (Arc<Self>, Receiver<CoreEvent>) {
        let (backend, rx) = Backend::create(servers_from_config(cfg));
        (
            Self::build(backend, host, token, true, Some(config_path)),
            rx,
        )
    }

    /// Attach the WebSocket API to an already-running backend. This is the
    /// integration point for hosts that also provide an in-process frontend.
    /// Subscribe to `backend` events separately and pass that receiver to
    /// [`serve`](Self::serve) so every frontend gets its own event stream.
    pub fn with_backend(backend: Arc<Backend>, host: &str, token: Option<String>) -> Arc<Self> {
        Self::build(backend, host, token, false, None)
    }

    fn build(
        backend: Arc<Backend>,
        host: &str,
        token: Option<String>,
        owns_backend: bool,
        config_path: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager: backend.manager.clone(),
            backend,
            host: host.to_string(),
            token,
            owns_backend,
            config_path,
            config_lock: Mutex::new(()),
            clients: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            request_counter: AtomicU64::new(0),
        })
    }

    /// Bind and start serving on background threads. Pass port 0 to let the
    /// OS pick one; the real address is returned.
    pub fn serve(self: &Arc<Self>, port: u16, rx: Receiver<CoreEvent>) -> io::Result<SocketAddr> {
        let listener = TcpListener::bind((self.host.as_str(), port))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        // The router must not keep the frontend/backend alive while waiting
        // for events. A strong Arc here forms a lifetime cycle: the backend
        // owns the event sender, while this thread owns the frontend/backend.
        let router = Arc::downgrade(self);
        thread::Builder::new()
            .name("net-router".into())
            .spawn(move || loop {
                match rx.recv_timeout(IO_TICK) {
                    Ok(event) => {
                        let Some(router) = router.upgrade() else {
                            break;
                        };
                        if router.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        router.route(event);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if router
                            .upgrade()
                            .is_none_or(|router| router.stop.load(Ordering::SeqCst))
                        {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            })?;

        let acceptor = self.clone();
        thread::Builder::new()
            .name("net-accept".into())
            .spawn(move || {
                while !acceptor.stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let frontend = acceptor.clone();
                            let _ = thread::Builder::new()
                                .name("net-conn".into())
                                .spawn(move || frontend.handle_connection(stream));
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(IO_TICK)
                        }
                        Err(_) => thread::sleep(IO_TICK),
                    }
                }
            })?;
        Ok(addr)
    }

    /// Stop accepting, close connections, and end the companion clients'
    /// threads (they'd linger otherwise). Does not stop the game servers.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if self.owns_backend {
            self.backend.shutdown();
        }
    }

    // ----------------------------------------------------------- events
    /// Same status strings, same precedence, as the TUI - so a client can't
    /// show a different state than the local UI for the same server.
    pub fn status_of(&self, name: &str) -> String {
        let Some(info) = self.manager.info(name) else {
            return "unknown".to_string();
        };
        if let Some(code) = info.pending_exit_code {
            format!("CRASHED (code {code})")
        } else if info.running && info.ready {
            "running".to_string()
        } else if info.running {
            "starting...".to_string()
        } else {
            "stopped".to_string()
        }
    }

    fn route(&self, event: CoreEvent) {
        let (server, body) = match event {
            CoreEvent::ConfigChanged => {
                let event = json!({"type": "event", "event": "config_changed"}).to_string();
                for client in lock(&self.clients).iter() {
                    let _ = client.outgoing.send(event.clone());
                }
                return;
            }
            CoreEvent::Log { server, line } => {
                let body = json!({"event": "log", "server": server, "line": line});
                (server, body)
            }
            CoreEvent::Status { server } => {
                let body =
                    json!({"event": "status", "server": server, "status": self.status_of(&server)});
                (server, body)
            }
            CoreEvent::Crash { server, code } => {
                let body = json!({"event": "crash", "server": server, "exit_code": code});
                (server, body)
            }
            CoreEvent::CompanionConnected { server } => {
                let body = json!({"event": "stats", "server": server, "connected": true});
                (server, body)
            }
            CoreEvent::CompanionDisconnected { server } => {
                let body = json!({"event": "stats", "server": server, "connected": false});
                (server, body)
            }
            CoreEvent::Tick { server, mspt, tps } => {
                let body = json!({"event": "stats", "server": server, "mspt": mspt, "tps": tps});
                (server, body)
            }
            CoreEvent::Players {
                server,
                online,
                count,
                max,
            } => {
                let body = json!({"event": "players", "server": server, "names": online, "count": count, "max": max});
                (server, body)
            }
            CoreEvent::Completions {
                request_id,
                suggestions,
                ..
            } => {
                self.backend.resolve_completions(request_id, suggestions);
                return;
            }
            CoreEvent::PlayitLog(line) => {
                let body = json!({"event": "playit_log", "line": line});
                ("playit".to_string(), body)
            }
            CoreEvent::Resources { server, usage } => {
                let usage = match usage {
                    None => Value::Null,
                    Some(Usage::Unavailable) => json!({"unavailable": true}),
                    Some(Usage::Sample {
                        cpu_percent,
                        mem_mb,
                    }) => {
                        json!({"cpu_percent": cpu_percent, "mem_mb": mem_mb})
                    }
                };
                let body = json!({"event": "resources", "server": server, "usage": usage});
                (server, body)
            }
        };
        let mut payload = body;
        payload["type"] = json!("event");
        let payload = payload.to_string();
        for client in lock(&self.clients).iter() {
            if lock(&client.subscribed).contains(&server) {
                let _ = client.outgoing.send(payload.clone());
            }
        }
    }

    // ------------------------------------------------------- connections
    fn handle_connection(self: Arc<Self>, stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        // Blocking handshake (bounded), then short read timeouts so one
        // thread can both read requests and flush queued pushes.
        let _ = stream.set_read_timeout(Some(AUTH_TIMEOUT));
        let Ok(mut ws) = tungstenite::accept(stream) else {
            return;
        };
        let _ = ws.get_mut().set_read_timeout(Some(IO_TICK));

        if let Some(token) = &self.token {
            if !authenticate(&mut ws, token) {
                return;
            }
        }
        let (tx, rx) = channel::<String>();
        let client = Arc::new(Client {
            subscribed: Mutex::new(HashSet::new()),
            outgoing: tx,
        });
        lock(&self.clients).push(client.clone());

        'conn: loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            loop {
                match rx.try_recv() {
                    Ok(message) => {
                        if ws.send(Message::text(message)).is_err() {
                            break 'conn;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break 'conn,
                }
            }
            match ws.read() {
                Ok(Message::Text(text)) => self.handle_message(&client, text.as_str()),
                Ok(Message::Close(_)) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                    break
                }
                Ok(_) => {}
                Err(WsError::Io(err)) if is_timeout(&err) => {
                    let _ = ws.flush();
                }
                Err(_) => break,
            }
        }
        lock(&self.clients).retain(|c| !Arc::ptr_eq(c, &client));
    }

    fn handle_message(self: &Arc<Self>, client: &Arc<Client>, raw: &str) {
        let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let servers = |msg: &serde_json::Map<String, Value>| -> Vec<String> {
            msg.get("servers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        match msg.get("type").and_then(Value::as_str) {
            Some("subscribe") => {
                lock(&client.subscribed).extend(servers(&msg));
                if let Some(id) = msg.get("id") {
                    let response =
                        json!({"type": "response", "id": id, "ok": true, "result": Value::Null});
                    let _ = client.outgoing.send(response.to_string());
                }
            }
            Some("unsubscribe") => {
                let mut subscribed = lock(&client.subscribed);
                for name in servers(&msg) {
                    subscribed.remove(&name);
                }
                drop(subscribed);
                if let Some(id) = msg.get("id") {
                    let response =
                        json!({"type": "response", "id": id, "ok": true, "result": Value::Null});
                    let _ = client.outgoing.send(response.to_string());
                }
            }
            Some("request") => {
                // Some calls block (stop() waits for the server), so every
                // request gets its own thread - one slow stop must not
                // stall every other request on this connection.
                let frontend = self.clone();
                let outgoing = client.outgoing.clone();
                let id = msg
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| json!(self.fresh_request_id()));
                let method = msg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                let _ = thread::Builder::new()
                    .name("net-request".into())
                    .spawn(move || {
                        let response = match frontend.call(&method, &params) {
                            Ok(result) => {
                                json!({"type": "response", "id": id, "ok": true, "result": result})
                            }
                            Err(error) => {
                                json!({"type": "response", "id": id, "ok": false, "error": error})
                            }
                        };
                        let _ = outgoing.send(response.to_string());
                    });
            }
            _ => {}
        }
    }

    fn fresh_request_id(&self) -> String {
        let n = self.request_counter.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{nanos:x}-{n:x}")
    }

    // ----------------------------------------------------------- methods
    /// The request surface. Errors become `{"ok":false,"error":...}`.
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let text = |key: &str| -> Result<String, String> {
            params
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("'{key}'"))
        };
        let seconds = |default: f64| {
            Duration::from_secs_f64(
                params
                    .get("timeout")
                    .and_then(Value::as_f64)
                    .unwrap_or(default)
                    .max(0.0),
            )
        };
        let m = &self.manager;
        match method {
            "get_config" => {
                let path = self
                    .config_path
                    .as_ref()
                    .ok_or("config access is not enabled")?;
                let cfg = crate::core::load_config(path).map_err(|error| error.to_string())?;
                serde_json::to_value(cfg).map_err(|error| error.to_string())
            }
            "save_config" => {
                let _config_guard = lock(&self.config_lock);
                let path = self
                    .config_path
                    .as_ref()
                    .ok_or("config access is not enabled")?;
                let value = params.get("config").cloned().ok_or("'config'")?;
                let cfg: Config =
                    serde_json::from_value(value).map_err(|error| error.to_string())?;
                save_config(path, &cfg).map_err(|error| error.to_string())?;
                self.backend.replace_servers(servers_from_config(&cfg));
                let event = json!({"type": "event", "event": "config_changed"}).to_string();
                for client in lock(&self.clients).iter() {
                    let _ = client.outgoing.send(event.clone());
                }
                Ok(json!({"saved": true, "server_count": cfg.servers.len()}))
            }
            "list_servers" => Ok(Value::Array(
                m.names()
                    .into_iter()
                    .filter_map(|name| {
                        let spec = m.spec(&name)?;
                        Some(json!({
                            "name": name,
                            "status": self.status_of(&name),
                            "color": spec.color,
                            "has_mods": spec.has_mods(),
                            "has_plugins": spec.has_plugins(),
                        }))
                    })
                    .collect(),
            )),
            "get_server" => {
                let name = text("server")?;
                let spec = m
                    .spec(&name)
                    .ok_or_else(|| format!("unknown server: '{name}'"))?;
                let info = m
                    .info(&name)
                    .ok_or_else(|| format!("unknown server: '{name}'"))?;
                Ok(json!({
                    "name": spec.name,
                    "command": spec.command,
                    "cwd": spec.cwd,
                    "color": spec.color,
                    "stop_command": spec.stop_command,
                    "ready_pattern": spec.ready_pattern,
                    "use_conpty": spec.use_conpty,
                    "status": self.status_of(&name),
                    "running": info.running,
                    "ready": info.ready,
                    "pending_exit_code": info.pending_exit_code,
                    "started_at": info.started_at,
                    "has_properties": spec.has_server_properties(),
                    "has_mods": spec.has_mods(),
                    "has_plugins": spec.has_plugins(),
                }))
            }
            "get_properties" => {
                let name = text("server")?;
                let spec = m
                    .spec(&name)
                    .ok_or_else(|| format!("unknown server: '{name}'"))?;
                Ok(json!(read_properties(
                    &std::path::Path::new(&spec.cwd).join("server.properties")
                )))
            }
            "save_properties" => {
                let name = text("server")?;
                let spec = m
                    .spec(&name)
                    .ok_or_else(|| format!("unknown server: '{name}'"))?;
                if m.info(&name).is_some_and(|info| info.running) {
                    return Err(format!(
                        "{name} is running; stop it before editing server.properties"
                    ));
                }
                let updates = params
                    .get("properties")
                    .and_then(Value::as_array)
                    .ok_or("'properties'")?;
                let mut pairs = Vec::with_capacity(updates.len());
                for item in updates {
                    let pair = item
                        .as_array()
                        .filter(|pair| pair.len() == 2)
                        .ok_or("each property must be a [key, value] pair")?;
                    let key = pair[0].as_str().ok_or("property key must be a string")?;
                    let value = pair[1].as_str().ok_or("property value must be a string")?;
                    pairs.push((key.to_string(), value.to_string()));
                }
                write_properties(
                    &std::path::Path::new(&spec.cwd).join("server.properties"),
                    &pairs,
                )
                .map_err(|error| error.to_string())?;
                Ok(Value::Null)
            }
            "get_crash_report" => {
                let name = text("server")?;
                let spec = m
                    .spec(&name)
                    .ok_or_else(|| format!("unknown server: '{name}'"))?;
                let started_at = m.info(&name).map_or(0.0, |info| info.started_at);
                let Some(path) =
                    find_latest_crash_report(std::path::Path::new(&spec.cwd), started_at)
                else {
                    return Ok(Value::Null);
                };
                let content = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
                Ok(json!({ "path": path, "content": content }))
            }
            "start" => {
                m.start(&text("server")?);
                Ok(Value::Null)
            }
            "stop" => {
                m.stop(&text("server")?, seconds(STOP_TIMEOUT.as_secs_f64()));
                Ok(Value::Null)
            }
            "kill" => {
                m.kill(&text("server")?);
                Ok(Value::Null)
            }
            "restart" => {
                m.restart(&text("server")?);
                Ok(Value::Null)
            }
            "send" => {
                m.send(&text("server")?, &text("text")?);
                Ok(Value::Null)
            }
            "clear_pending" => {
                m.clear_pending(&text("server")?);
                Ok(Value::Null)
            }
            "get_resources" => Ok(match m.usage(&text("server")?) {
                None => Value::Null,
                Some(Usage::Unavailable) => json!({"unavailable": true}),
                Some(Usage::Sample {
                    cpu_percent,
                    mem_mb,
                }) => json!({"cpu_percent": cpu_percent, "mem_mb": mem_mb}),
            }),
            "stop_all" => {
                m.stop_all(seconds(STOP_ALL_TIMEOUT.as_secs_f64()));
                Ok(Value::Null)
            }
            "kill_all" => {
                m.force_kill_all();
                Ok(Value::Null)
            }
            "playit_start" => {
                self.backend.playit.start();
                Ok(Value::Null)
            }
            "playit_stop" => {
                self.backend.playit.stop();
                Ok(Value::Null)
            }
            "playit_status" => {
                self.backend.playit.status();
                Ok(Value::Null)
            }
            "playit_restart" => {
                self.backend.playit.restart();
                Ok(Value::Null)
            }
            "playit_attach" => {
                self.backend.playit.attach();
                Ok(Value::Null)
            }
            "playit_detach" => {
                self.backend.playit.detach();
                Ok(Value::Null)
            }
            "playit_open" => {
                self.backend.playit.open_terminal();
                Ok(Value::Null)
            }
            "playit_is_attached" => Ok(json!(self.backend.playit.is_attached())),
            "list_mods" => {
                let name = text("server")?;
                let spec = m.spec(&name).ok_or_else(|| format!("'{name}'"))?;
                let kind = text("kind")?;
                Ok(Value::Array(
                    list_mod_entries(std::path::Path::new(&spec.cwd), &kind)
                        .into_iter()
                        .map(|e| json!({"name": e.name, "enabled": e.enabled}))
                        .collect(),
                ))
            }
            "toggle_mod" => {
                let name = text("server")?;
                let spec = m.spec(&name).ok_or_else(|| format!("'{name}'"))?;
                if m.info(&name).is_some_and(|i| i.running) {
                    // Same guard the TUI enforces: never rename a file the
                    // running process might currently hold open.
                    return Err(format!(
                        "{name} is running; stop it before toggling mods/plugins"
                    ));
                }
                let enabled = params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or("'enabled'")?;
                toggle_mod_entry(
                    std::path::Path::new(&spec.cwd),
                    &text("kind")?,
                    &text("mod")?,
                    enabled,
                )
                .map_err(|e| e.to_string())?;
                Ok(Value::Null)
            }
            "complete" => {
                let name = text("server")?;
                Ok(json!(self.backend.complete(
                    &name,
                    &text("text")?,
                    Duration::from_secs(5),
                )))
            }
            other => Err(format!("unknown method: '{other}'")),
        }
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Constant-time comparison, so a wrong token can't be guessed byte by byte
/// from response timing.
fn tokens_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// First frame must be `{"type":"auth","token":...}` within the timeout.
fn authenticate(ws: &mut WebSocket<TcpStream>, token: &str) -> bool {
    let deadline = Instant::now() + AUTH_TIMEOUT;
    loop {
        match ws.read() {
            Ok(Message::Text(text)) => {
                let msg: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                let supplied = msg.get("token").and_then(Value::as_str).unwrap_or("");
                if msg.get("type").and_then(Value::as_str) == Some("auth")
                    && tokens_match(supplied, token)
                {
                    return true;
                }
                let _ = ws.close(Some(CloseFrame {
                    code: CloseCode::Library(4001),
                    reason: "bad auth".into(),
                }));
                let _ = ws.flush();
                return false;
            }
            Ok(Message::Close(_)) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                return false
            }
            Ok(_) => {}
            Err(WsError::Io(err)) if is_timeout(&err) => {
                if Instant::now() >= deadline {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// A random-looking token for whoever turns on `network.token`.
pub fn generate_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 24];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_err()
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (nanos >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(131);
        }
    }
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    bytes
        .iter()
        .map(|b| ALPHABET[(b & 63) as usize] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison_is_exact() {
        assert!(tokens_match("secret", "secret"));
        assert!(!tokens_match("secret", "secreT"));
        assert!(!tokens_match("secret", "secret2"));
        assert!(!tokens_match("", "secret"));
        assert!(tokens_match("", ""));
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let (a, b) = (generate_token(), generate_token());
        assert_eq!(a.len(), 24);
        assert_ne!(a, b);
    }
}
