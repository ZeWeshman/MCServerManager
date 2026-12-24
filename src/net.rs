//! Network front-end: exposes the [`ServerManager`] over a WebSocket so
//! non-Rust clients (starting with a client-side Minecraft mod, and the
//! bundled `net-client.html`) can control and observe managed servers in
//! real time. A peer to the CLI/TUI, not an add-on to one of them: run it
//! *instead of* them, not alongside.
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

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::{Error as WsError, Message, WebSocket};

use crate::core::util::lock;
use crate::core::{
    list_mod_entries, toggle_mod_entry, CompanionClient, CompletionBroker, CoreEvent,
    ServerManager, ServerSpec, Usage, STOP_ALL_TIMEOUT, STOP_TIMEOUT,
};

pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TICK: Duration = Duration::from_millis(20);

struct Client {
    subscribed: Mutex<HashSet<String>>,
    outgoing: Sender<String>,
}

pub struct NetworkFrontend {
    pub manager: ServerManager,
    host: String,
    token: Option<String>,
    companions: HashMap<String, CompanionClient>,
    broker: CompletionBroker,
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
        let (tx, rx) = channel();
        let manager = ServerManager::new(tx.clone());
        manager.load(specs.clone());
        // Companion stats don't flow through the manager: one client per
        // server, owned here, same as every pane in the TUI owns its own.
        let mut companions = HashMap::new();
        for spec in &specs {
            let client =
                CompanionClient::new(&spec.name, std::path::PathBuf::from(&spec.cwd), tx.clone());
            client.start();
            companions.insert(spec.name.clone(), client);
        }
        let frontend = Arc::new(Self {
            manager,
            host: host.to_string(),
            token,
            companions,
            broker: CompletionBroker::new(),
            clients: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            request_counter: AtomicU64::new(0),
        });
        (frontend, rx)
    }

    /// Bind and start serving on background threads. Pass port 0 to let the
    /// OS pick one; the real address is returned.
    pub fn serve(self: &Arc<Self>, port: u16, rx: Receiver<CoreEvent>) -> io::Result<SocketAddr> {
        let listener = TcpListener::bind((self.host.as_str(), port))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let router = self.clone();
        thread::Builder::new()
            .name("net-router".into())
            .spawn(move || {
                for event in rx {
                    router.route(event);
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
        for client in self.companions.values() {
            client.stop();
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
                self.broker.resolve(request_id, suggestions);
                return;
            }
            CoreEvent::CompanionConnected { .. }
            | CoreEvent::PlayitLog(_)
            | CoreEvent::Resources { .. } => return,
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
            Some("subscribe") => lock(&client.subscribed).extend(servers(&msg)),
            Some("unsubscribe") => {
                let mut subscribed = lock(&client.subscribed);
                for name in servers(&msg) {
                    subscribed.remove(&name);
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
                let client = self.companions.get(&name).filter(|c| c.connected());
                let suggestions = match client {
                    None => Vec::new(),
                    Some(client) => {
                        self.broker
                            .complete(client, &text("text")?, Duration::from_secs(5))
                    }
                };
                Ok(json!(suggestions))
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
