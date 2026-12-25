//! Asynchronous WebSocket client for independent MCServerManager frontends.
//!
//! Connection setup is explicit; after that, requests are multiplexed over a
//! background I/O thread. Responses are matched by request ID and pushed
//! events are delivered on a separate receiver, so a slow request never
//! blocks event handling or the UI thread.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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
    Subscribe(Vec<String>),
    Unsubscribe(Vec<String>),
    Close,
}

impl NetworkClient {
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
        self.commands
            .send(Command::Subscribe(servers.into_iter().collect()))
            .map_err(|_| "network client is disconnected".to_string())
    }

    /// Stop receiving pushed events for the listed server names.
    pub fn unsubscribe(&self, servers: impl IntoIterator<Item = String>) -> Result<(), String> {
        self.commands
            .send(Command::Unsubscribe(servers.into_iter().collect()))
            .map_err(|_| "network client is disconnected".to_string())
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
                Ok(Command::Subscribe(servers)) => {
                    if socket
                        .send(Message::text(
                            json!({"type": "subscribe", "servers": servers}).to_string(),
                        ))
                        .is_err()
                    {
                        close = true;
                        break;
                    }
                }
                Ok(Command::Unsubscribe(servers)) => {
                    if socket
                        .send(Message::text(
                            json!({"type": "unsubscribe", "servers": servers}).to_string(),
                        ))
                        .is_err()
                    {
                        close = true;
                        break;
                    }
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
