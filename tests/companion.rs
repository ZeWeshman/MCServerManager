//! The companion client against a fake mod speaking the line protocol.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use mcmanager::core::{CompanionClient, CoreEvent};

fn next(rx: &Receiver<CoreEvent>) -> CoreEvent {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("expected an event")
}

#[test]
fn connects_via_port_file_and_relays_ticks_players_and_completions() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.path().join(".mcmanager-companion-port"),
        format!("{port}\n"),
    )
    .unwrap();

    let fake_mod = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        writeln!(socket, r#"{{"type":"hello","version":1}}"#).unwrap();
        writeln!(socket, r#"{{"type":"tick","mspt":12.5,"tps":19.9}}"#).unwrap();
        writeln!(
            socket,
            r#"{{"type":"players","online":["Steve","Alex"],"count":2,"max":20}}"#
        )
        .unwrap();
        writeln!(socket, "garbage that is not json").unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        let request: serde_json::Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request["type"], "complete_request");
        assert_eq!(request["text"], "/gam");
        let id = request["id"].as_str().unwrap().to_string();
        writeln!(
            socket,
            r#"{{"type":"complete_response","id":"{id}","suggestions":["/gamemode","/gamerule"]}}"#
        )
        .unwrap();
        // Then hang up: the client must report the disconnect.
    });

    let (tx, rx) = channel();
    let client = CompanionClient::with_timing(
        "S",
        dir.path().to_path_buf(),
        tx,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    client.start();

    assert!(matches!(next(&rx), CoreEvent::CompanionConnected { .. }));
    assert!(client.connected());
    match next(&rx) {
        CoreEvent::Tick { mspt, tps, .. } => assert_eq!((mspt, tps), (12.5, 19.9)),
        other => panic!("{other:?}"),
    }
    match next(&rx) {
        CoreEvent::Players {
            online, count, max, ..
        } => {
            assert_eq!(
                (online, count, max),
                (vec!["Steve".to_string(), "Alex".to_string()], 2, 20)
            );
        }
        other => panic!("{other:?}"),
    }

    client.request_completions("/gam", 7);
    match next(&rx) {
        CoreEvent::Completions {
            request_id,
            suggestions,
            ..
        } => {
            assert_eq!(request_id, 7);
            assert_eq!(suggestions, ["/gamemode", "/gamerule"]);
        }
        other => panic!("{other:?}"),
    }
    fake_mod.join().unwrap();
    assert!(matches!(next(&rx), CoreEvent::CompanionDisconnected { .. }));
    client.stop();
}

#[test]
fn stays_idle_without_a_port_file_and_answers_completions_with_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = channel();
    let client = CompanionClient::with_timing(
        "S",
        dir.path().to_path_buf(),
        tx,
        Duration::from_millis(20),
        Duration::from_millis(20),
    );
    client.start();
    assert!(!client.connected());
    client.request_completions("x", 1);
    assert!(
        matches!(next(&rx), CoreEvent::Completions { request_id: 1, ref suggestions, .. } if suggestions.is_empty())
    );
    client.stop();
}

#[test]
fn stop_unblocks_a_connected_reader_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(
        dir.path().join(".mcmanager-companion-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let (tx, rx) = channel();
    let client = CompanionClient::with_timing(
        "S",
        dir.path().to_path_buf(),
        tx,
        Duration::from_millis(20),
        Duration::from_millis(20),
    );
    client.start();
    let (_socket, _) = listener.accept().unwrap(); // hold the connection open, say nothing
    assert!(matches!(next(&rx), CoreEvent::CompanionConnected { .. }));

    let started = Instant::now();
    client.stop();
    assert!(matches!(next(&rx), CoreEvent::CompanionDisconnected { .. }));
    assert!(started.elapsed() < Duration::from_secs(2));
}
