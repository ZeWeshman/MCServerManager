//! Adapter for Horizon's first-party authenticated HTTP control API.
//! Credentials are read from the server folder and never sent to a frontend.
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::events::CoreEvent;
use super::resources::Usage;

const ENDPOINT: &str = ".horizon/api.json";
const POLL: Duration = Duration::from_secs(2);

#[derive(Clone, Deserialize)]
struct ApiFile {
    address: String,
    token: String,
    #[serde(default)]
    tls: bool,
}

#[derive(Clone)]
pub struct HorizonClient {
    server: String,
    cwd: PathBuf,
    stop: Arc<AtomicBool>,
}

impl HorizonClient {
    /// Watch the server directory even before Horizon has started. Its supervisor
    /// creates api.json at runtime, so discovery must keep working after startup.
    pub fn discover(server: &str, cwd: PathBuf) -> Option<Self> {
        Some(Self {
            server: server.to_string(),
            cwd,
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn start(&self, tx: Sender<CoreEvent>) {
        let this = self.clone();
        let _ = thread::Builder::new()
            .name(format!("horizon-{}", self.server))
            .spawn(move || this.run(tx));
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn api(&self) -> Option<ApiFile> {
        serde_json::from_slice(&std::fs::read(self.cwd.join(ENDPOINT)).ok()?).ok()
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let api = self.api().ok_or("Horizon API credentials unavailable")?;
        let scheme = if api.tls { "https" } else { "http" };
        let address = api
            .address
            .parse::<std::net::SocketAddr>()
            .map(|addr| {
                if addr.ip().is_unspecified() {
                    std::net::SocketAddr::new(
                        if addr.is_ipv4() {
                            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                        } else {
                            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                        },
                        addr.port(),
                    )
                } else {
                    addr
                }
            })
            .map(|addr| addr.to_string())
            .unwrap_or(api.address);
        let url = format!("{scheme}://{address}/api/v1/{path}");
        // Feed credentials and payload over stdin instead of exposing the bearer
        // token in curl's process arguments (visible in process listings).
        let quote =
            |value: &str| format!("\"{}\"", value.replace('\\', "\\\\").replace('\"', "\\\""));
        let mut config = format!("silent\nshow-error\nfail-with-body\nmax-time = 4\nrequest = {}\nurl = {}\nheader = {}\n", quote(method), quote(&url), quote(&format!("Authorization: Bearer {}", api.token)));
        if let Some(body) = body {
            config.push_str(&format!(
                "header = {}\ndata = {}\n",
                quote("Content-Type: application/json"),
                quote(&body.to_string())
            ));
        }
        let mut child = Command::new("curl")
            .arg("--config")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl: {e}"))?;
        use std::io::Write;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(config.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        let output = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("invalid Horizon API response: {e}"))
    }

    pub fn send_command_from_dir(cwd: &Path, line: &str) -> Result<(), String> {
        let client = Self {
            server: String::new(),
            cwd: cwd.to_path_buf(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        client.send_command(line)
    }

    pub fn send_command(&self, line: &str) -> Result<(), String> {
        if line.trim().is_empty() || line.contains(['\n', '\r']) {
            return Err("invalid command".into());
        }
        self.request("POST", "command", Some(&json!({"line": line})))
            .map(|_| ())
    }

    /// Start the game again when its supervisor is still alive but the game is stopped.
    /// Returns false when it is already starting, running or restarting.
    pub fn start_server_from_dir(cwd: &Path) -> Result<bool, String> {
        let client = Self {
            server: String::new(),
            cwd: cwd.to_path_buf(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let status = client.request("GET", "status", None)?;
        match status["phase"].as_str() {
            Some("stopped") => {
                client.request("POST", "start", None)?;
                Ok(true)
            }
            Some("starting" | "running" | "restarting") => Ok(false),
            Some("stopping") => Err("Horizon server is stopping".into()),
            _ => Err("Horizon returned an unknown server phase".into()),
        }
    }

    /// Restart the Horizon game without replacing its supervisor. If the game is
    /// already stopped, this starts it instead. Returns false if already transitioning.
    pub fn restart_server_from_dir(cwd: &Path) -> Result<bool, String> {
        let client = Self {
            server: String::new(),
            cwd: cwd.to_path_buf(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let status = client.request("GET", "status", None)?;
        let action = match status["phase"].as_str() {
            Some("stopped") => "start",
            Some("running") => "restart",
            Some("starting" | "restarting") => return Ok(false),
            Some("stopping") => return Err("Horizon server is stopping".into()),
            _ => return Err("Horizon returned an unknown server phase".into()),
        };
        client.request("POST", action, None)?;
        Ok(true)
    }

    /// Ask Horizon's supervisor to stop the game and itself cleanly.
    pub fn stop_server_from_dir(cwd: &Path) -> Result<(), String> {
        let client = Self {
            server: String::new(),
            cwd: cwd.to_path_buf(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        client.request("POST", "stop", None).map(|_| ())
    }

    fn run(self, tx: Sender<CoreEvent>) {
        let mut log_cursor = 0u64;
        let mut connected = false;
        while !self.stop.load(Ordering::SeqCst) {
            match self.request("GET", "status", None) {
                Ok(status) => {
                    if !connected {
                        let _ = tx.send(CoreEvent::CompanionConnected {
                            server: self.server.clone(),
                        });
                        connected = true;
                    }
                    let sample = &status["sample"];
                    if let (Some(cpu), Some(rss)) =
                        (sample["cpu_percent"].as_f64(), sample["rss_bytes"].as_u64())
                    {
                        let _ = tx.send(CoreEvent::Resources {
                            server: self.server.clone(),
                            usage: Some(Usage::Sample {
                                cpu_percent: cpu as f32,
                                mem_mb: rss as f64 / (1024.0 * 1024.0),
                            }),
                        });
                    }
                    let game = &sample["game"];
                    if let Some(tps) = game["tps"].as_f64() {
                        let _ = tx.send(CoreEvent::Tick {
                            server: self.server.clone(),
                            tps,
                            mspt: game["mspt"]["average"].as_f64().unwrap_or(0.0),
                        });
                    }
                    if let Some(players) = game["players"].as_array() {
                        let names = players
                            .iter()
                            .filter_map(|p| p["name"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        let _ = tx.send(CoreEvent::Players {
                            server: self.server.clone(),
                            count: names.len() as i64,
                            online: names,
                            max: game["max_players"].as_i64().unwrap_or(0),
                        });
                    }
                    if let Ok(logs) = self.request("GET", &format!("logs?since={log_cursor}"), None)
                    {
                        log_cursor = logs["next"].as_u64().unwrap_or(log_cursor);
                        if let Some(lines) = logs["lines"].as_array() {
                            for line in lines.iter().filter_map(Value::as_str) {
                                let _ = tx.send(CoreEvent::Log {
                                    server: self.server.clone(),
                                    line: line.to_string(),
                                });
                            }
                        }
                    }
                }
                Err(_) if connected => {
                    let _ = tx.send(CoreEvent::CompanionDisconnected {
                        server: self.server.clone(),
                    });
                    connected = false;
                }
                Err(_) => {}
            }
            for _ in 0..20 {
                if self.stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(POLL / 20);
            }
        }
        if connected {
            let _ = tx.send(CoreEvent::CompanionDisconnected {
                server: self.server,
            });
        }
    }
}

pub fn is_horizon_spec(spec: &super::ServerSpec) -> bool {
    super::process::detect_server_type(spec) == super::config::ServerType::Horizon
}

pub fn has_endpoint(cwd: &Path) -> bool {
    cwd.join(ENDPOINT).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn starts_a_stopped_horizon_game_without_replacing_its_supervisor() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join(ENDPOINT);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(
            &metadata,
            serde_json::to_vec(&json!({
                "address": address.to_string(), "token": "test-secret"
            }))
            .unwrap(),
        )
        .unwrap();

        let server = thread::spawn(move || {
            for (expected, response) in [
                ("GET /api/v1/status", b"{\"phase\":\"stopped\"}".as_slice()),
                ("POST /api/v1/start", b"{\"ok\":true}".as_slice()),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                loop {
                    let n = stream.read(&mut chunk).unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..n]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                assert!(text.contains(expected));
                assert!(text.contains("Authorization: Bearer test-secret"));
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                )
                .unwrap();
                stream.write_all(response).unwrap();
            }
        });

        assert!(HorizonClient::start_server_from_dir(dir.path()).unwrap());
        server.join().unwrap();
    }

    #[test]
    fn restarts_a_running_horizon_game_through_its_authenticated_api() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join(ENDPOINT);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(
            &metadata,
            serde_json::to_vec(&json!({
                "address": address.to_string(), "token": "test-secret"
            }))
            .unwrap(),
        )
        .unwrap();

        let server = thread::spawn(move || {
            for (expected, response) in [
                ("GET /api/v1/status", b"{\"phase\":\"running\"}".as_slice()),
                ("POST /api/v1/restart", b"{\"ok\":true}".as_slice()),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                loop {
                    let n = stream.read(&mut chunk).unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..n]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                assert!(text.contains(expected));
                assert!(text.contains("Authorization: Bearer test-secret"));
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                )
                .unwrap();
                stream.write_all(response).unwrap();
            }
        });

        assert!(HorizonClient::restart_server_from_dir(dir.path()).unwrap());
        server.join().unwrap();
    }

    #[test]
    fn stops_the_horizon_supervisor_through_its_authenticated_api() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join(ENDPOINT);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(
            &metadata,
            serde_json::to_vec(&json!({
                "address": address.to_string(), "token": "test-secret"
            }))
            .unwrap(),
        )
        .unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.contains("Authorization: Bearer test-secret"));
            assert!(text.contains("POST /api/v1/stop"));
            stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
            )
            .unwrap();
        });

        HorizonClient::stop_server_from_dir(dir.path()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn sends_commands_to_the_authenticated_horizon_api() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join(ENDPOINT);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(
            &metadata,
            serde_json::to_vec(&json!({
                "address": address.to_string(), "token": "test-secret"
            }))
            .unwrap(),
        )
        .unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
                if let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.contains("Authorization: Bearer test-secret"));
            assert!(text.contains("POST /api/v1/command"));
            assert!(text.contains("{\"line\":\"say hello\"}"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").unwrap();
        });

        HorizonClient::send_command_from_dir(dir.path(), "say hello").unwrap();
        server.join().unwrap();
    }
}
