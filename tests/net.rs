#![cfg(unix)]
//! The network front-end, tested through a real WebSocket client.

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mcmanager::cli::{CliApp, Output};
use mcmanager::core::ServerControl;
use mcmanager::core::{servers_from_config, Config, CoreEvent, ServerEntry};
#[cfg(feature = "gui")]
use mcmanager::gui::{panel::PanelEvent, GuiApp};
use mcmanager::net::client::{NetworkClient, RemoteServerManager};
use mcmanager::net::NetworkFrontend;
use mcmanager::tui::App;
use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const SERVER_SCRIPT: &str = r#"#!/bin/bash
echo "Done (1.0s)! ready"
while read -r line; do
  echo "ran: $line"
  [ "$line" = "stop" ] && exit 0
  [ "$line" = "crash" ] && exit 9
done
"#;

type RawWs = WebSocket<MaybeTlsStream<TcpStream>>;

/// A client connection. Pushed events that arrive while we're waiting for
/// a response are kept in `backlog` instead of being thrown away.
struct Ws {
    ws: RawWs,
    backlog: VecDeque<Value>,
}

impl Ws {
    fn new(ws: RawWs) -> Self {
        set_timeout(&ws);
        Ws {
            ws,
            backlog: VecDeque::new(),
        }
    }
}

struct Rig {
    dir: tempfile::TempDir,
    frontend: Arc<NetworkFrontend>,
    port: u16,
}

impl Rig {
    fn new(token: Option<&str>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config {
            base_dir: dir.path().to_string_lossy().into_owned(),
            servers: vec![],
            ..Config::default()
        };
        for name in ["ALPHA", "BETA"] {
            let server_dir = dir.path().join(name);
            fs::create_dir_all(&server_dir).unwrap();
            let script = server_dir.join("run.sh");
            fs::write(&script, SERVER_SCRIPT).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            let mut entry = ServerEntry::new(name, &["bash", "./run.sh"], name);
            entry.color = Some("#57C15A".into());
            cfg.servers.push(entry);
        }
        fs::create_dir(dir.path().join("ALPHA/mods")).unwrap();
        fs::write(dir.path().join("ALPHA/mods/sodium.jar"), "x").unwrap();
        let (frontend, rx) = NetworkFrontend::new(
            servers_from_config(&cfg),
            "127.0.0.1",
            token.map(String::from),
        );
        let port = frontend.serve(0, rx).unwrap().port();
        Rig {
            dir,
            frontend,
            port,
        }
    }

    fn connect(&self) -> Ws {
        let (ws, _) = tungstenite::connect(format!("ws://127.0.0.1:{}", self.port)).unwrap();
        Ws::new(ws)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.frontend.manager.force_kill_all();
        self.frontend.shutdown();
    }
}

fn set_timeout(ws: &RawWs) {
    if let MaybeTlsStream::Plain(stream) = ws.get_ref() {
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
    }
}

fn send(ws: &mut Ws, value: Value) {
    ws.ws.send(Message::text(value.to_string())).unwrap();
}

/// Next JSON frame (backlog first), or None once `within` has passed.
fn recv(ws: &mut Ws, within: Duration) -> Option<Value> {
    if let Some(msg) = ws.backlog.pop_front() {
        return Some(msg);
    }
    recv_raw(&mut ws.ws, within)
}

fn recv_raw(ws: &mut RawWs, within: Duration) -> Option<Value> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        match ws.read() {
            Ok(Message::Text(text)) => return Some(serde_json::from_str(text.as_str()).unwrap()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return None
            }
            Err(err) => panic!("websocket error while waiting for a frame: {err:?}"),
        }
    }
    None
}

fn request(ws: &mut Ws, id: &str, method: &str, params: Value) -> Value {
    send(
        ws,
        json!({"type": "request", "id": id, "method": method, "params": params}),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(msg) = recv_raw(&mut ws.ws, Duration::from_millis(500)) {
            if msg["type"] == "response" && msg["id"] == id {
                return msg;
            }
            ws.backlog.push_back(msg); // an event that beat the response: keep it
        }
    }
    panic!("response never arrived");
}

/// Subscribe, then round-trip on the same connection: frames are handled in
/// order, so once the reply is back the subscription is certainly active.
fn subscribe(ws: &mut Ws, servers: &[&str]) {
    send(ws, json!({"type": "subscribe", "servers": servers}));
    assert_eq!(request(ws, "sync", "list_servers", json!({}))["ok"], true);
}

fn unsubscribe(ws: &mut Ws, servers: &[&str]) {
    send(ws, json!({"type": "unsubscribe", "servers": servers}));
    assert_eq!(request(ws, "sync", "list_servers", json!({}))["ok"], true);
}

fn wait_event(ws: &mut Ws, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut seen: Vec<Value> = Vec::new();
    while Instant::now() < deadline {
        if let Some(msg) = recv(ws, Duration::from_millis(500)) {
            if msg["type"] == "event" && pred(&msg) {
                return msg;
            }
            seen.push(msg);
        }
    }
    panic!(
        "expected event never arrived; saw {} other frames: {seen:#?}",
        seen.len()
    );
}

#[test]
fn frontend_shutdown_releases_the_router_and_backend() {
    let (frontend, rx) = NetworkFrontend::new(Vec::new(), "127.0.0.1", None);
    frontend.serve(0, rx).unwrap();
    let weak = Arc::downgrade(&frontend);

    frontend.shutdown();
    drop(frontend);

    let deadline = Instant::now() + Duration::from_secs(2);
    while weak.upgrade().is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        weak.upgrade().is_none(),
        "network worker threads must not retain the frontend after shutdown"
    );
}

#[test]
fn list_servers_describes_every_server() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    let resp = request(&mut ws, "1", "list_servers", json!({}));
    assert_eq!(resp["ok"], true);
    assert_eq!(
        resp["result"],
        json!([
            {"name": "ALPHA", "status": "stopped", "color": "#57C15A", "has_mods": true, "has_plugins": false},
            {"name": "BETA", "status": "stopped", "color": "#57C15A", "has_mods": false, "has_plugins": false},
        ])
    );
}

#[test]
fn existing_tui_can_attach_to_the_shared_backend() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in ["ALPHA", "BETA"] {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        cfg.servers
            .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
    }
    fs::write(
        dir.path().join("ALPHA/server.properties"),
        "motd=remote test\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("ALPHA/mods")).unwrap();
    fs::write(dir.path().join("ALPHA/mods/example.jar"), "mod").unwrap();
    let config_path = dir.path().join("config.json");
    let (frontend, rx) =
        NetworkFrontend::new_with_config(&cfg, config_path.clone(), "127.0.0.1", None);
    let port = frontend.serve(0, rx).unwrap().port();
    cfg.network.port = port;
    fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let client = NetworkClient::connect_or_start(&config_path, &cfg).unwrap();
    let mut app = App::new_remote_client(config_path, client).unwrap();
    assert_eq!(app.panes.len(), 2);
    assert!(app.panes[0].props.is_some());
    assert!(app.panes[0].mods.is_some());
    assert_eq!(
        app.panes[0].mods.as_ref().unwrap().entries[0].name,
        "example.jar"
    );

    app.panes[0].reload_properties();
    assert_eq!(
        app.panes[0].props.as_ref().unwrap().rows[0],
        ("motd".into(), "remote test".into())
    );
    app.panes[0].reload_mod_list(mcmanager::tui::action::Section::Mods);
    assert_eq!(
        app.panes[0].mods.as_ref().unwrap().entries[0].name,
        "example.jar"
    );
    app.panes[0].set_props_cell(0, 1, "updated remotely".into());
    app.panes[0].save_properties(app.manager.as_ref(), &mut app.toasts);
    assert!(
        fs::read_to_string(dir.path().join("ALPHA/server.properties"))
            .unwrap()
            .contains("motd=updated remotely")
    );
    app.panes[0].toggle_mod(
        mcmanager::tui::action::Section::Mods,
        0,
        app.manager.as_ref(),
        &mut app.toasts,
    );
    assert!(dir.path().join("ALPHA/mods/example.jar.disabled").exists());

    app.active = 1;
    app.dispatch(mcmanager::tui::action::Action::Start);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_log = false;
    while Instant::now() < deadline {
        app.pump();
        saw_log |= app.panes[0]
            .log
            .lines
            .iter()
            .any(|line| line.plain == "Done (1.0s)! ready");
        if saw_log && app.manager.info("ALPHA").is_some_and(|info| info.ready) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_log, "remote TUI should receive the backend log stream");
    assert!(app.manager.info("ALPHA").unwrap().ready);

    app.manager.stop("ALPHA", Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && app.manager.info("ALPHA").is_some_and(|info| info.running) {
        app.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    frontend.manager.force_kill_all();
    frontend.shutdown();
}

#[test]
fn existing_cli_can_attach_to_the_shared_backend() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in ["ALPHA", "BETA"] {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        if name != "GAMMA" {
            cfg.servers
                .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
        }
    }
    let config_path = dir.path().join("config.json");
    let (frontend, rx) =
        NetworkFrontend::new_with_config(&cfg, config_path.clone(), "127.0.0.1", None);
    let port = frontend.serve(0, rx).unwrap().port();
    cfg.network.port = port;
    fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let client = NetworkClient::connect_or_start(&config_path, &cfg).unwrap();
    let (app, _events) = CliApp::new_remote_client(client, Output::capture()).unwrap();
    assert_eq!(app.manager.names(), vec!["ALPHA", "BETA"]);

    app.manager.start("ALPHA");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !app.manager.info("ALPHA").is_some_and(|info| info.ready) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.manager.info("ALPHA").unwrap().ready);
    app.manager.stop("ALPHA", Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && app.manager.info("ALPHA").is_some_and(|info| info.running) {
        std::thread::sleep(Duration::from_millis(20));
    }
    frontend.manager.force_kill_all();
    frontend.shutdown();
}

#[cfg(feature = "gui")]
#[test]
fn existing_gui_can_attach_to_the_shared_backend() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in ["ALPHA", "BETA"] {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        cfg.servers
            .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
    }
    fs::write(
        dir.path().join("ALPHA/server.properties"),
        "motd=gui remote\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("ALPHA/mods")).unwrap();
    fs::write(dir.path().join("ALPHA/mods/example.jar"), "mod").unwrap();
    let config_path = dir.path().join("config.json");
    let (frontend, rx) =
        NetworkFrontend::new_with_config(&cfg, config_path.clone(), "127.0.0.1", None);
    let port = frontend.serve(0, rx).unwrap().port();
    cfg.network.port = port;
    fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let client = NetworkClient::connect_or_start(&config_path, &cfg).unwrap();
    let ctx = eframe::egui::Context::default();
    let mut app = GuiApp::new_remote_client(&ctx, config_path, client, true).unwrap();
    assert_eq!(app.panels.len(), 2);
    assert!(app.panels[0].props.is_some());
    assert!(app.panels[0].mods.is_some());
    assert_eq!(app.panels[0].mods.as_ref().unwrap()[0].name, "example.jar");

    app.panels[0].reload_properties();
    assert_eq!(
        app.panels[0].props.as_ref().unwrap()[0],
        ("motd".into(), "gui remote".into())
    );
    app.panels[0].props.as_mut().unwrap()[0].1 = "saved remotely".into();
    assert!(
        matches!(app.panels[0].save_properties(app.manager.as_ref()), PanelEvent::Message { title, .. } if title == "Saved")
    );
    assert!(
        fs::read_to_string(dir.path().join("ALPHA/server.properties"))
            .unwrap()
            .contains("motd=saved remotely")
    );
    assert!(app.panels[0]
        .toggle_mod("mods", "example.jar", false, app.manager.as_ref())
        .is_none());
    assert!(dir.path().join("ALPHA/mods/example.jar.disabled").exists());

    app.manager.start("ALPHA");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.panels[0].ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        app.panels[0].ready,
        "GUI should receive backend status updates"
    );
    app.manager.stop("ALPHA", Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && app.panels[0].running {
        app.drain_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    frontend.manager.force_kill_all();
    frontend.shutdown();
}

#[test]
fn auto_start_refuses_an_unauthenticated_non_loopback_listener() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.network.host = "0.0.0.0".into();
    cfg.network.token = None;
    let error = match NetworkClient::connect_or_start(&dir.path().join("config.json"), &cfg) {
        Ok(_) => panic!("expected the unauthenticated external listener to be rejected"),
        Err(error) => error,
    };
    assert!(error.contains("without an authentication token"));
}

#[test]
fn two_frontends_share_server_state_events_and_config_updates() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in ["ALPHA", "BETA", "GAMMA"] {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        if name != "GAMMA" {
            cfg.servers
                .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
        }
    }
    let config_path = dir.path().join("config.json");
    fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let (frontend, rx) = NetworkFrontend::new_with_config(&cfg, config_path, "127.0.0.1", None);
    let port = frontend.serve(0, rx).unwrap().port();
    let url = format!("ws://127.0.0.1:{port}");
    let first_client = Arc::new(NetworkClient::connect(&url, None).unwrap());
    let second_client = Arc::new(NetworkClient::connect(&url, None).unwrap());
    let (first_tx, first_rx) = std::sync::mpsc::channel();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    let first = RemoteServerManager::new(first_client.clone(), cfg.clone(), first_tx);
    let second = RemoteServerManager::new(second_client.clone(), cfg.clone(), second_tx);

    first.start("ALPHA");
    let deadline = Instant::now() + Duration::from_secs(3);
    let (mut first_saw_log, mut second_saw_log) = (false, false);
    while Instant::now() < deadline && !(first_saw_log && second_saw_log) {
        if let Ok(event) = first_rx.recv_timeout(Duration::from_millis(50)) {
            if let CoreEvent::Log { line, .. } = event {
                first_saw_log |= line == "Done (1.0s)! ready";
            }
        }
        if let Ok(event) = second_rx.recv_timeout(Duration::from_millis(50)) {
            if let CoreEvent::Log { line, .. } = event {
                second_saw_log |= line == "Done (1.0s)! ready";
            }
        }
    }
    assert!(
        first_saw_log && second_saw_log,
        "both remote managers should receive the same log"
    );
    assert!(first.info("ALPHA").unwrap().ready);
    assert!(second.info("ALPHA").unwrap().ready);

    second.send("ALPHA", "hello from frontend two");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut first_saw_command = false;
    while Instant::now() < deadline {
        if let Ok(CoreEvent::Log { line, .. }) = first_rx.recv_timeout(Duration::from_millis(100)) {
            if line == "ran: hello from frontend two" {
                first_saw_command = true;
                break;
            }
        }
    }
    assert!(
        first_saw_command,
        "frontend one should see commands sent by frontend two"
    );

    let mut updated = cfg.clone();
    updated
        .servers
        .push(ServerEntry::new("GAMMA", &["bash", "./run.sh"], "GAMMA"));
    first.save_config(&updated).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !second.names().contains(&"GAMMA".to_string()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        second.names().contains(&"GAMMA".to_string()),
        "config updates should reach every frontend"
    );

    first.stop("ALPHA", Duration::from_secs(2));
    frontend.manager.force_kill_all();
    frontend.shutdown();
}

#[test]
fn remote_server_manager_implements_cached_control_and_event_updates() {
    let rig = Rig::new(None);
    let url = format!("ws://127.0.0.1:{}", rig.port);
    let client = Arc::new(NetworkClient::connect(&url, None).unwrap());
    let cfg = Config {
        base_dir: rig.dir.path().to_string_lossy().into_owned(),
        servers: ["ALPHA", "BETA"]
            .into_iter()
            .map(|name| ServerEntry::new(name, &["bash", "./run.sh"], name))
            .collect(),
        ..Config::default()
    };
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let manager = RemoteServerManager::new(client, cfg, events_tx);
    assert_eq!(manager.names(), vec!["ALPHA", "BETA"]);
    assert_eq!(manager.info("ALPHA").unwrap().running, false);

    manager.start("ALPHA");
    let mut saw_ready_log = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(CoreEvent::Log { line, .. }) = events_rx.recv_timeout(Duration::from_millis(100))
        {
            if line == "Done (1.0s)! ready" {
                saw_ready_log = true;
                break;
            }
        }
    }
    assert!(saw_ready_log, "remote manager should forward server logs");
    assert!(manager.info("ALPHA").unwrap().running);
    manager.stop("ALPHA", Duration::from_secs(2));
}

#[test]
fn network_client_multiplexes_requests_and_receives_pushed_events() {
    let rig = Rig::new(None);
    let url = format!("ws://127.0.0.1:{}", rig.port);
    let client = NetworkClient::connect(&url, None).unwrap();

    let pending = client.request_async("list_servers", json!({})).unwrap();
    let listed = pending
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);

    client.subscribe(["ALPHA".to_string()]).unwrap();
    // This request is ordered after the subscription on the same connection.
    client
        .request("list_servers", json!({}), Duration::from_secs(2))
        .unwrap();
    client
        .request("start", json!({"server": "ALPHA"}), Duration::from_secs(2))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_log = false;
    while Instant::now() < deadline {
        if let Some(event) = client
            .recv_event_timeout(Duration::from_millis(100))
            .unwrap()
        {
            if event["event"] == "log" && event["line"] == "Done (1.0s)! ready" {
                saw_log = true;
                break;
            }
        }
    }
    assert!(saw_log, "client should receive pushed server logs");
    client
        .request(
            "stop",
            json!({"server": "ALPHA", "timeout": 2.0}),
            Duration::from_secs(3),
        )
        .unwrap();
}

#[test]
fn config_can_be_read_saved_and_applied_to_the_shared_backend() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in ["ALPHA", "BETA", "GAMMA"] {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        if name != "GAMMA" {
            cfg.servers
                .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
        }
    }
    let config_path = dir.path().join("config.json");
    fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let (frontend, rx) =
        NetworkFrontend::new_with_config(&cfg, config_path.clone(), "127.0.0.1", None);
    let port = frontend.serve(0, rx).unwrap().port();
    let mut ws = {
        let (ws, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}")).unwrap();
        Ws::new(ws)
    };

    subscribe(&mut ws, &["ALPHA"]);
    let fetched = request(&mut ws, "get", "get_config", json!({}));
    assert_eq!(fetched["ok"], true);
    let mut updated = fetched["result"].clone();
    updated["servers"] = json!([
        {"name": "BETA", "command": ["bash", "./run.sh"], "cwd": "BETA"},
        {"name": "GAMMA", "command": ["bash", "./run.sh"], "cwd": "GAMMA"}
    ]);
    let saved = request(&mut ws, "save", "save_config", json!({"config": updated}));
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(saved["result"]["server_count"], 2);
    let changed = recv(&mut ws, Duration::from_secs(1)).expect("config_changed event");
    assert_eq!(changed["event"], "config_changed");

    let listed = request(&mut ws, "list", "list_servers", json!({}));
    assert_eq!(listed["ok"], true);
    assert_eq!(
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|server| server["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["BETA", "GAMMA"]
    );
    let persisted: Config = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(persisted.servers.len(), 2);
    assert_eq!(persisted.servers[1].name, "GAMMA");

    frontend.manager.force_kill_all();
    frontend.shutdown();
}

#[test]
fn server_details_properties_and_crash_reports_are_available_over_the_api() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    let server_dir = rig.dir.path().join("ALPHA");
    fs::write(
        server_dir.join("server.properties"),
        "# keep me\nmotd=hello\nmax-players=20\n",
    )
    .unwrap();
    fs::create_dir_all(server_dir.join("crash-reports")).unwrap();
    fs::write(
        server_dir.join("crash-reports/crash-2026-12-25.txt"),
        "Example crash report",
    )
    .unwrap();

    let details = request(&mut ws, "details", "get_server", json!({"server": "ALPHA"}));
    assert_eq!(details["ok"], true);
    assert_eq!(details["result"]["name"], "ALPHA");
    assert_eq!(details["result"]["status"], "stopped");
    assert_eq!(details["result"]["has_properties"], true);

    let properties = request(
        &mut ws,
        "props",
        "get_properties",
        json!({"server": "ALPHA"}),
    );
    assert_eq!(properties["ok"], true);
    assert_eq!(
        properties["result"],
        json!([["motd", "hello"], ["max-players", "20"]])
    );

    let saved = request(
        &mut ws,
        "save",
        "save_properties",
        json!({
            "server": "ALPHA",
            "properties": [["motd", "Updated"], ["view-distance", "12"]]
        }),
    );
    assert_eq!(saved["ok"], true);
    let written = fs::read_to_string(server_dir.join("server.properties")).unwrap();
    assert!(written.contains("# keep me"));
    assert!(written.contains("motd=Updated"));
    assert!(written.contains("view-distance=12"));

    let crash = request(
        &mut ws,
        "crash",
        "get_crash_report",
        json!({"server": "ALPHA"}),
    );
    assert_eq!(crash["ok"], true);
    assert_eq!(crash["result"]["content"], "Example crash report");
}

#[test]
fn subscribed_clients_get_logs_and_status_pushes_others_do_not() {
    let rig = Rig::new(None);
    let mut watcher = rig.connect();
    let mut bystander = rig.connect();
    let mut driver = rig.connect();
    subscribe(&mut watcher, &["ALPHA"]);
    subscribe(&mut bystander, &["BETA"]);

    assert_eq!(
        request(&mut driver, "s", "start", json!({"server": "ALPHA"}))["ok"],
        true
    );
    let log = wait_event(&mut watcher, |m| {
        m["event"] == "log" && m["line"].as_str() == Some("Done (1.0s)! ready")
    });
    assert_eq!(log["server"], "ALPHA");
    let status = wait_event(&mut watcher, |m| {
        m["event"] == "status" && m["status"] == "running"
    });
    assert_eq!(status["server"], "ALPHA");

    assert_eq!(
        request(
            &mut driver,
            "l",
            "send",
            json!({"server": "ALPHA", "text": "hello"})
        )["ok"],
        true
    );
    wait_event(&mut watcher, |m| {
        m["event"] == "log" && m["line"].as_str() == Some("ran: hello")
    });
    assert!(
        recv(&mut bystander, Duration::from_millis(500)).is_none(),
        "BETA subscriber must hear nothing about ALPHA"
    );

    // unsubscribe takes effect
    unsubscribe(&mut watcher, &["ALPHA"]);
    request(
        &mut driver,
        "m",
        "send",
        json!({"server": "ALPHA", "text": "after"}),
    );
    assert!(recv(&mut watcher, Duration::from_millis(600)).is_none());

    let resources = request(
        &mut driver,
        "r",
        "get_resources",
        json!({"server": "ALPHA"}),
    );
    assert_eq!(resources["ok"], true);
    let result = &resources["result"];
    assert!(
        result["unavailable"] == true || result["mem_mb"].as_f64().is_some_and(|m| m > 0.0),
        "{result}"
    );

    assert_eq!(
        request(
            &mut driver,
            "t",
            "stop",
            json!({"server": "ALPHA", "timeout": 10})
        )["ok"],
        true
    );
    assert_eq!(
        request(&mut driver, "u", "list_servers", json!({}))["result"][0]["status"],
        "stopped"
    );
}

#[test]
fn crash_events_carry_the_exit_code_and_status_says_crashed() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    subscribe(&mut ws, &["BETA"]);
    request(&mut ws, "1", "start", json!({"server": "BETA"}));
    wait_event(&mut ws, |m| {
        m["event"] == "log" && m["line"].as_str() == Some("Done (1.0s)! ready")
    });
    request(
        &mut ws,
        "2",
        "send",
        json!({"server": "BETA", "text": "crash"}),
    );
    let crash = wait_event(&mut ws, |m| m["event"] == "crash");
    assert_eq!(
        (crash["server"].as_str(), crash["exit_code"].as_i64()),
        (Some("BETA"), Some(9))
    );
    let list = request(&mut ws, "3", "list_servers", json!({}));
    assert_eq!(list["result"][1]["status"], "CRASHED (code 9)");
    request(&mut ws, "4", "clear_pending", json!({"server": "BETA"}));
    assert_eq!(
        request(&mut ws, "5", "list_servers", json!({}))["result"][1]["status"],
        "stopped"
    );
}

#[test]
fn mods_listing_and_toggling_can_be_scheduled_while_running() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    let listed = request(
        &mut ws,
        "1",
        "list_mods",
        json!({"server": "ALPHA", "kind": "mods"}),
    );
    assert_eq!(
        listed["result"],
        json!([{"name": "sodium.jar", "enabled": true}])
    );

    let off = request(
        &mut ws,
        "2",
        "toggle_mod",
        json!({"server": "ALPHA", "kind": "mods", "mod": "sodium.jar", "enabled": false}),
    );
    assert_eq!(off["ok"], true);
    assert!(rig
        .dir
        .path()
        .join("ALPHA/mods/sodium.jar.disabled")
        .is_file());

    request(&mut ws, "3", "start", json!({"server": "ALPHA"}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rig.frontend.manager.info("ALPHA").unwrap().running && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let scheduled = request(
        &mut ws,
        "4",
        "toggle_mod",
        json!({"server": "ALPHA", "kind": "mods", "mod": "sodium.jar", "enabled": true}),
    );
    assert_eq!(scheduled["ok"], true);
    assert_eq!(scheduled["result"]["scheduled"], true);
    assert!(rig
        .dir
        .path()
        .join("ALPHA/mods/sodium.jar.disabled")
        .is_file());
    request(&mut ws, "5", "stop", json!({"server": "ALPHA"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rig.dir.path().join("ALPHA/mods/sodium.jar").is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(rig.dir.path().join("ALPHA/mods/sodium.jar").is_file());
}

#[test]
fn errors_come_back_as_ok_false_and_the_connection_survives() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    let unknown = request(&mut ws, "1", "teleport", json!({}));
    assert_eq!(
        (unknown["ok"].clone(), unknown["error"].as_str()),
        (json!(false), Some("unknown method: 'teleport'"))
    );
    let missing = request(&mut ws, "2", "start", json!({}));
    assert_eq!(
        (missing["ok"].clone(), missing["error"].as_str()),
        (json!(false), Some("'server'"))
    );
    let no_server = request(
        &mut ws,
        "3",
        "list_mods",
        json!({"server": "NOPE", "kind": "mods"}),
    );
    assert_eq!(no_server["ok"], false);
    // garbage frames are ignored, and a request without an id gets a generated one
    ws.ws.send(Message::text("this is not json")).unwrap();
    send(
        &mut ws,
        json!({"type": "request", "method": "list_servers"}),
    );
    let reply = recv(&mut ws, Duration::from_secs(5)).unwrap();
    assert_eq!(reply["type"], "response");
    assert!(reply["id"].as_str().is_some_and(|id| !id.is_empty()));
}

#[test]
fn token_auth_accepts_the_right_token_and_closes_wrong_ones_with_4001() {
    let rig = Rig::new(Some("s3cret"));

    let mut good = rig.connect();
    send(&mut good, json!({"type": "auth", "token": "s3cret"}));
    assert_eq!(
        request(&mut good, "1", "list_servers", json!({}))["ok"],
        true
    );

    let mut bad = rig.connect();
    send(&mut bad, json!({"type": "auth", "token": "wrong"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut close_code = None;
    while Instant::now() < deadline {
        match bad.ws.read() {
            Ok(Message::Close(frame)) => {
                close_code = frame.map(|f| u16::from(f.code));
                break;
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(_)) => {}
            Err(_) => break,
        }
    }
    assert_eq!(close_code, Some(4001));

    // not authenticating at all: anything but an auth frame is refused too
    let mut sneaky = rig.connect();
    send(
        &mut sneaky,
        json!({"type": "request", "id": "x", "method": "list_servers"}),
    );
    assert!(
        recv(&mut sneaky, Duration::from_secs(3)).is_none(),
        "no data for unauthenticated clients"
    );
}

#[test]
fn complete_asks_the_companion_mod_and_degrades_to_empty() {
    let rig = Rig::new(None);
    let mut ws = rig.connect();
    let none = request(
        &mut ws,
        "1",
        "complete",
        json!({"server": "ALPHA", "text": "/gam"}),
    );
    assert_eq!(
        none["result"],
        json!([]),
        "no companion: empty, not an error"
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        rig.dir.path().join("ALPHA/.mcmanager-companion-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let fake_mod = std::thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let mut writer = sock.try_clone().unwrap();
        let mut reader = BufReader::new(sock);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["text"], "/gam");
        let id = request["id"].as_str().unwrap();
        writeln!(
            writer,
            r#"{{"type":"complete_response","id":"{id}","suggestions":["/gamemode","/gamerule"]}}"#
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(500));
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut result = json!([]);
    while result == json!([]) && Instant::now() < deadline {
        result = request(
            &mut ws,
            "2",
            "complete",
            json!({"server": "ALPHA", "text": "/gam"}),
        )["result"]
            .clone();
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(result, json!(["/gamemode", "/gamerule"]));
    fake_mod.join().unwrap();
}

#[test]
fn companion_stats_and_players_are_pushed_to_subscribers() {
    let rig = Rig::new(None);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        rig.dir.path().join("BETA/.mcmanager-companion-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let mut ws = rig.connect();
    subscribe(&mut ws, &["BETA"]);
    let (mut sock, _) = listener.accept().unwrap();
    writeln!(sock, r#"{{"type":"tick","mspt":11.5,"tps":19.9}}"#).unwrap();
    writeln!(
        sock,
        r#"{{"type":"players","online":["Steve","Alex"],"count":2,"max":20}}"#
    )
    .unwrap();
    let stats = wait_event(&mut ws, |m| m["event"] == "stats" && m["tps"].is_number());
    assert_eq!(
        (stats["mspt"].as_f64(), stats["tps"].as_f64()),
        (Some(11.5), Some(19.9))
    );
    let players = wait_event(&mut ws, |m| m["event"] == "players");
    assert_eq!(
        (
            players["names"].clone(),
            players["count"].clone(),
            players["max"].clone()
        ),
        (json!(["Steve", "Alex"]), json!(2), json!(20))
    );
    drop(sock);
    let gone = wait_event(&mut ws, |m| {
        m["event"] == "stats" && m["connected"] == false
    });
    assert_eq!(gone["server"], "BETA");
}

#[test]
fn binary_listens_serves_requests_and_stops_servers_on_sigterm() {
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    let server_dir = dir.path().join("ALPHA");
    fs::create_dir_all(&server_dir).unwrap();
    fs::write(server_dir.join("run.sh"), SERVER_SCRIPT).unwrap();
    fs::set_permissions(server_dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    cfg.servers
        .push(ServerEntry::new("ALPHA", &["bash", "./run.sh"], "ALPHA"));
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.network.host = "127.0.0.1".into();
    cfg.network.port = probe.local_addr().unwrap().port();
    drop(probe);
    let path = dir.path().join("config.json");
    mcmanager::core::save_config(&path, &cfg).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_mcmanager-net"))
        .arg("--config")
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(
        line.trim(),
        format!(
            "[net] listening on 127.0.0.1:{} (no auth)",
            cfg.network.port
        )
    );

    let (raw, _) = tungstenite::connect(format!("ws://127.0.0.1:{}", cfg.network.port)).unwrap();
    let mut ws = Ws::new(raw);
    assert_eq!(
        request(&mut ws, "1", "start", json!({"server": "ALPHA"}))["ok"],
        true
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status =
            request(&mut ws, "2", "list_servers", json!({}))["result"][0]["status"].clone();
        if status == "running" || Instant::now() > deadline {
            assert_eq!(status, "running");
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    let leftovers = Command::new("pgrep")
        .args(["-f", &format!("{}/ALPHA", dir.path().display())])
        .output()
        .unwrap();
    assert!(
        leftovers.stdout.is_empty(),
        "the managed server must be stopped with it"
    );
}
