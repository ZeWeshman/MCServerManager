//! Client for the optional companion mod's local socket (see the
//! mcmanager-companion project's PROTOCOL.md). Purely additive: if the mod
//! isn't installed the port file never appears and everything here just
//! stays idle.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::events::CoreEvent;
use super::util::lock;

pub const PORT_FILE_NAME: &str = ".mcmanager-companion-port";
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const RECONNECT_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Shared {
    /// Write half (and the handle `stop()` uses to unblock the reader).
    socket: Mutex<Option<TcpStream>>,
    pending: Mutex<HashSet<u64>>,
}

/// Watches one server's directory for the companion mod's port file,
/// connects when present, and reports tick/player updates and completion
/// answers as [`CoreEvent`]s. Runs its own background thread; call
/// [`stop`](Self::stop) to end it for good.
pub struct CompanionClient {
    server: String,
    cwd: PathBuf,
    tx: Sender<CoreEvent>,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    poll_interval: Duration,
    reconnect_delay: Duration,
    started: AtomicBool,
}

impl CompanionClient {
    pub fn new(server: &str, cwd: PathBuf, tx: Sender<CoreEvent>) -> Self {
        Self::with_timing(server, cwd, tx, POLL_INTERVAL, RECONNECT_DELAY)
    }

    pub fn with_timing(
        server: &str,
        cwd: PathBuf,
        tx: Sender<CoreEvent>,
        poll_interval: Duration,
        reconnect_delay: Duration,
    ) -> Self {
        Self {
            server: server.to_string(),
            cwd,
            tx,
            stop: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(Shared::default()),
            poll_interval,
            reconnect_delay,
            started: AtomicBool::new(false),
        }
    }

    pub fn start(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let worker = Worker {
            server: self.server.clone(),
            port_file: self.cwd.join(PORT_FILE_NAME),
            tx: self.tx.clone(),
            stop: self.stop.clone(),
            shared: self.shared.clone(),
            poll_interval: self.poll_interval,
            reconnect_delay: self.reconnect_delay,
        };
        let _ = thread::Builder::new()
            .name(format!("companion-{}", self.server))
            .spawn(move || worker.run());
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // shutdown() (not just drop) is what reliably wakes a reader that is
        // blocked in read() on this same socket.
        if let Some(socket) = lock(&self.shared.socket).as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn connected(&self) -> bool {
        lock(&self.shared.socket).is_some()
    }

    /// Ask the mod for completions of `text`. The answer arrives as
    /// [`CoreEvent::Completions`] carrying `request_id`; if there's no
    /// connection (or it drops first) it arrives empty.
    pub fn request_completions(&self, text: &str, request_id: u64) {
        let sent = {
            let mut guard = lock(&self.shared.socket);
            match guard.as_mut() {
                None => false,
                Some(socket) => {
                    lock(&self.shared.pending).insert(request_id);
                    let message = json!({"type": "complete_request", "id": request_id.to_string(), "text": text});
                    socket.write_all(format!("{message}\n").as_bytes()).is_ok()
                }
            }
        };
        if !sent {
            lock(&self.shared.pending).remove(&request_id);
            let _ = self.tx.send(CoreEvent::Completions {
                server: self.server.clone(),
                request_id,
                suggestions: Vec::new(),
            });
        }
    }
}

struct Worker {
    server: String,
    port_file: PathBuf,
    tx: Sender<CoreEvent>,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    poll_interval: Duration,
    reconnect_delay: Duration,
}

impl Worker {
    fn emit(&self, event: CoreEvent) {
        let _ = self.tx.send(event);
    }

    /// Sleep that wakes early once `stop` is set.
    fn pause(&self, total: Duration) {
        let deadline = Instant::now() + total;
        while !self.stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn run(self) {
        while !self.stop.load(Ordering::SeqCst) {
            let Some(port) = self.read_port() else {
                self.pause(self.poll_interval);
                continue;
            };
            self.connect_and_read(port);
            if !self.stop.load(Ordering::SeqCst) {
                self.pause(self.reconnect_delay);
            }
        }
    }

    fn read_port(&self) -> Option<u16> {
        std::fs::read_to_string(&self.port_file)
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn connect_and_read(&self, port: u16) {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let Ok(mut reader) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else {
            return;
        };
        let Ok(write_half) = reader.try_clone() else {
            return;
        };
        // A shutdown on a cloned socket does not reliably interrupt a
        // blocking read on every platform (notably Windows). A short read
        // timeout lets the worker observe `stop` without sacrificing the
        // persistent connection or adding a separate polling thread.
        if reader
            .set_read_timeout(Some(Duration::from_millis(100)))
            .is_err()
        {
            return;
        }
        *lock(&self.shared.socket) = Some(write_half);
        self.emit(CoreEvent::CompanionConnected {
            server: self.server.clone(),
        });

        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        while !self.stop.load(Ordering::SeqCst) {
            let n = match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                self.handle_line(&line[..line.len() - 1]);
            }
        }

        *lock(&self.shared.socket) = None;
        // Anything still waiting will never get an answer now - resolve it
        // with "no suggestions" rather than leaving callers hanging.
        let stale: Vec<u64> = lock(&self.shared.pending).drain().collect();
        for request_id in stale {
            self.emit(CoreEvent::Completions {
                server: self.server.clone(),
                request_id,
                suggestions: Vec::new(),
            });
        }
        let _ = reader.shutdown(Shutdown::Both);
        self.emit(CoreEvent::CompanionDisconnected {
            server: self.server.clone(),
        });
    }

    fn handle_line(&self, raw: &[u8]) {
        let Ok(Value::Object(msg)) = serde_json::from_slice::<Value>(raw) else {
            return;
        };
        let server = self.server.clone();
        match msg.get("type").and_then(Value::as_str) {
            Some("tick") => self.emit(CoreEvent::Tick {
                server,
                mspt: msg.get("mspt").and_then(Value::as_f64).unwrap_or(0.0),
                tps: msg.get("tps").and_then(Value::as_f64).unwrap_or(0.0),
            }),
            Some("players") => self.emit(CoreEvent::Players {
                server,
                online: strings(msg.get("online")),
                count: msg.get("count").and_then(Value::as_i64).unwrap_or(0),
                max: msg.get("max").and_then(Value::as_i64).unwrap_or(0),
            }),
            Some("complete_response") => {
                let request_id = msg
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<u64>().ok());
                if let Some(request_id) = request_id {
                    if lock(&self.shared.pending).remove(&request_id) {
                        self.emit(CoreEvent::Completions {
                            server,
                            request_id,
                            suggestions: strings(msg.get("suggestions")),
                        });
                    }
                }
            }
            // "hello" and any unrecognised type are ignored on purpose -
            // the protocol says forward-compatibility beats strictness.
            _ => {}
        }
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// For front-ends that want a *blocking* "complete this text" call (the
/// CLI's Tab completion, the network front-end's `complete` method) on top
/// of the event-based `request_completions`. Feed every
/// [`CoreEvent::Completions`] you receive to [`resolve`](Self::resolve).
#[derive(Clone, Default)]
pub struct CompletionBroker {
    next: Arc<AtomicU64>,
    waiting: Arc<Mutex<HashMap<u64, Sender<Vec<String>>>>>,
}

impl CompletionBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask `client` and wait up to `timeout` for the answer. Not connected,
    /// or no answer in time: no suggestions (never an error, never a hang).
    pub fn complete(&self, client: &CompanionClient, text: &str, timeout: Duration) -> Vec<String> {
        if !client.connected() {
            return Vec::new();
        }
        let request_id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = channel();
        lock(&self.waiting).insert(request_id, tx);
        client.request_completions(text, request_id);
        let answer = rx.recv_timeout(timeout).unwrap_or_default();
        lock(&self.waiting).remove(&request_id);
        answer
    }

    /// Deliver an answer to whoever is waiting for it (if anyone still is).
    pub fn resolve(&self, request_id: u64, suggestions: Vec<String>) {
        if let Some(waiter) = lock(&self.waiting).remove(&request_id) {
            let _ = waiter.send(suggestions);
        }
    }
}
