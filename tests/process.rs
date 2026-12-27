#![cfg(unix)]
//! Real-subprocess tests for the process manager (no mocks), mirroring the
//! approach of the Python suite.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use mcmanager::core::{CoreEvent, ServerManager, ServerSpec, ServerType};
use nix::sys::signal::kill;
use nix::unistd::Pid;

const WAIT: Duration = Duration::from_secs(10);

fn script(dir: &Path, body: &str) {
    let path = dir.join("run.sh");
    fs::write(&path, format!("#!/bin/bash\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup(body: &str) -> (tempfile::TempDir, ServerManager, Receiver<CoreEvent>) {
    let dir = tempfile::tempdir().unwrap();
    script(dir.path(), body);
    let (tx, rx) = channel();
    let manager = ServerManager::new(tx);
    manager.load(vec![ServerSpec::new(
        "T",
        &["bash", "./run.sh"],
        dir.path().to_str().unwrap(),
    )]);
    (dir, manager, rx)
}

/// Collect events until `pred` says we're done (returns everything seen).
fn collect_until(rx: &Receiver<CoreEvent>, pred: impl Fn(&CoreEvent) -> bool) -> Vec<CoreEvent> {
    let deadline = Instant::now() + WAIT;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
            let done = pred(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
    }
    panic!("timed out; saw: {seen:#?}");
}

fn is_log(event: &CoreEvent, needle: &str) -> bool {
    matches!(event, CoreEvent::Log { line, .. } if line.contains(needle))
}

fn logs(events: &[CoreEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::Log { line, .. } => Some(line.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn starts_detects_ready_echoes_commands_and_stops_gracefully() {
    let (_dir, manager, rx) = setup(
        r#"echo "booting"
echo "[12:00:00] [Server thread/INFO]: Done (1.234s)! For help, type \"help\""
while read -r line; do
  echo "got: $line"
  [ "$line" = "stop" ] && exit 0
done"#,
    );
    manager.start("T");
    collect_until(&rx, |e| is_log(e, "Done (1.234s)"));

    // The ready flag flips (and a Status event announces it).
    collect_until(&rx, |e| matches!(e, CoreEvent::Status { .. }));
    let info = manager.info("T").unwrap();
    assert!(info.running && info.ready, "{info:?}");

    manager.send("T", "say hello");
    collect_until(&rx, |e| is_log(e, "got: say hello"));

    manager.stop("T", Duration::from_secs(10));
    let info = manager.info("T").unwrap();
    assert!(!info.running);
    assert_eq!(
        info.pending_exit_code, None,
        "a requested stop is not a crash"
    );
    assert!(!manager.any_running());
}

#[test]
fn bare_processes_ignore_readiness_and_stop_without_stdin() {
    let dir = tempfile::tempdir().unwrap();
    script(dir.path(), "echo 'Done (0.1s)!'\nsleep 30");
    let (tx, rx) = channel();
    let manager = ServerManager::new(tx);
    let mut spec = ServerSpec::new("T", &["bash", "./run.sh"], dir.path().to_str().unwrap());
    spec.server_type = ServerType::Bare;
    manager.load(vec![spec]);

    manager.start("T");
    collect_until(&rx, |event| is_log(event, "Done (0.1s)"));
    assert!(
        !manager.info("T").unwrap().ready,
        "Bare must never become ready"
    );

    manager.send("T", "stop");
    collect_until(&rx, |event| is_log(event, "Bare processes do not accept"));
    manager.stop("T", Duration::from_secs(2));
    assert!(
        !manager.any_running(),
        "Bare stop must kill the process tree"
    );
}

#[test]
fn unexpected_nonzero_exit_is_reported_as_a_crash() {
    let (_dir, manager, rx) = setup("echo about to die\nexit 3");
    manager.start("T");
    let events = collect_until(&rx, |e| matches!(e, CoreEvent::Crash { .. }));
    assert!(matches!(
        events.last(),
        Some(CoreEvent::Crash { code: 3, .. })
    ));
    let info = manager.info("T").unwrap();
    assert_eq!(info.pending_exit_code, Some(3));

    // Clearing the pending state works, and Status announces it.
    manager.clear_pending("T");
    assert_eq!(manager.info("T").unwrap().pending_exit_code, None);
}

#[test]
fn clean_exit_zero_is_not_a_crash() {
    let (_dir, manager, rx) = setup("echo bye\nexit 0");
    manager.start("T");
    let events = collect_until(&rx, |e| is_log(e, "exited cleanly"));
    assert!(!events.iter().any(|e| matches!(e, CoreEvent::Crash { .. })));
    assert_eq!(manager.info("T").unwrap().pending_exit_code, None);
}

#[test]
fn killed_by_signal_reports_a_negative_code() {
    let (_dir, manager, rx) = setup("kill -9 $$");
    manager.start("T");
    let events = collect_until(&rx, |e| matches!(e, CoreEvent::Crash { .. }));
    assert!(matches!(
        events.last(),
        Some(CoreEvent::Crash { code: -9, .. })
    ));
}

#[test]
fn force_kill_takes_out_the_whole_process_tree() {
    // The wrapper ignores `stop` and spawns a long-lived grandchild.
    let (_dir, manager, rx) = setup(
        r#"trap '' TERM HUP
sleep 300 &
echo "child $!"
wait"#,
    );
    manager.start("T");
    let events = collect_until(&rx, |e| is_log(e, "child "));
    let child_pid: i32 = logs(&events)
        .iter()
        .find_map(|l| l.strip_prefix("child "))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        kill(Pid::from_raw(child_pid), None).is_ok(),
        "grandchild should be alive"
    );

    manager.kill("T");
    assert!(!manager.info("T").unwrap().running);
    assert_eq!(
        manager.info("T").unwrap().pending_exit_code,
        None,
        "kill is deliberate, not a crash"
    );

    // Give the kernel a moment to reap, then the grandchild must be gone.
    let deadline = Instant::now() + WAIT;
    while kill(Pid::from_raw(child_pid), None).is_ok() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    // (A zombie reparented to init can briefly still answer signal 0.)
    let stat = fs::read_to_string(format!("/proc/{child_pid}/stat")).unwrap_or_default();
    assert!(
        stat.is_empty() || stat.contains(") Z "),
        "grandchild still alive: {stat}"
    );
}

#[test]
fn graceful_stop_timeout_is_reported_and_kill_still_works() {
    let (_dir, manager, rx) = setup("while true; do read -r line; done");
    manager.start("T");
    std::thread::sleep(Duration::from_millis(200));
    manager.stop("T", Duration::from_millis(300));
    let events = collect_until(&rx, |e| is_log(e, "did not stop in time"));
    assert!(logs(&events).iter().any(|l| l == "[stopping...]"));
    assert!(manager.info("T").unwrap().running);
    manager.kill("T");
    assert!(!manager.any_running());
}

#[test]
fn restart_gets_a_fresh_run_and_old_output_cannot_mark_it_ready() {
    let (_dir, manager, rx) = setup(
        r#"echo "gen $$"
while read -r line; do [ "$line" = "stop" ] && exit 0; done"#,
    );
    manager.start("T");
    collect_until(&rx, |e| is_log(e, "gen "));
    manager.restart("T");
    let events = collect_until(&rx, |e| is_log(e, "gen "));
    assert!(logs(&events).iter().any(|l| l == "[stopped cleanly]"));
    assert!(manager.info("T").unwrap().running);
    assert!(!manager.info("T").unwrap().ready);
    manager.stop_all(Duration::from_secs(5));
    assert!(!manager.any_running());
}

#[test]
fn custom_ready_pattern_is_honoured() {
    let dir = tempfile::tempdir().unwrap();
    script(dir.path(), "echo 'Proxy listening on :25565'\nread -r x");
    let (tx, rx) = channel();
    let manager = ServerManager::new(tx);
    let mut spec = ServerSpec::new("P", &["bash", "./run.sh"], dir.path().to_str().unwrap());
    spec.ready_pattern = r"listening on :\d+".into();
    manager.load(vec![spec]);
    manager.start("P");
    collect_until(&rx, |e| {
        matches!(e, CoreEvent::Status { .. }) && manager.info("P").is_some_and(|i| i.ready)
    });
    manager.force_kill_all();
}

#[test]
fn problems_are_reported_as_log_lines() {
    let (tx, rx) = channel();
    let manager = ServerManager::new(tx);
    manager.load(vec![ServerSpec::new(
        "T",
        &["bash", "./run.sh"],
        "/definitely/not/here",
    )]);

    manager.start("T");
    manager.start("NOPE");
    manager.send("T", "hello");
    manager.stop("T", Duration::from_secs(1));
    manager.kill("T");

    let lines: Vec<String> = rx
        .try_iter()
        .filter_map(|e| {
            if let CoreEvent::Log { line, .. } = e {
                Some(line)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        lines,
        [
            "[cwd not found: /definitely/not/here]",
            "[unknown server]",
            "[not responding]",
            "[not running]",
            "[not running]",
        ]
    );
}

#[test]
fn removing_a_running_server_from_the_config_keeps_it_supervised() {
    let (_dir, manager, rx) =
        setup("echo up\nwhile read -r line; do [ \"$line\" = stop ] && exit 0; done");
    manager.start("T");
    collect_until(&rx, |e| is_log(e, "up"));
    manager.load(Vec::new());
    assert!(manager.any_running(), "orphan must still count as running");
    manager.stop_all(Duration::from_secs(5));
    assert!(!manager.any_running());
}

#[test]
fn output_arrives_line_by_line_with_ansi_intact_and_crlf_trimmed() {
    let (_dir, manager, rx) =
        setup(r#"printf '\033[31mred\033[0m text\n'; printf 'no newline at end'"#);
    manager.start("T");
    let events = collect_until(&rx, |e| is_log(e, "no newline at end"));
    let lines = logs(&events);
    assert_eq!(lines[0], "\u{1b}[31mred\u{1b}[0m text");
    assert_eq!(lines[1], "no newline at end");
}

#[cfg(unix)]
#[test]
fn running_server_changes_are_staged_and_applied_after_stop() {
    use mcmanager::core::{ServerManager, ServerSpec};
    use std::thread;
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("server.properties"), "motd=before\n").unwrap();
    std::fs::create_dir(dir.path().join("mods")).unwrap();
    std::fs::write(dir.path().join("mods/example.jar"), b"mod").unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let manager = ServerManager::new(tx);
    let command = "while IFS= read -r line; do [ \"$line\" = stop ] && exit 0; done";
    manager.load(vec![ServerSpec::new(
        "TEST",
        &["bash", "-c", command],
        dir.path().to_str().unwrap(),
    )]);
    manager.start("TEST");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !manager.info("TEST").is_some_and(|info| info.running) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(manager.info("TEST").is_some_and(|info| info.running));
    assert!(manager
        .save_properties("TEST", &[("motd".into(), "after".into())])
        .unwrap());
    assert!(manager
        .toggle_mod("TEST", "mods", "example.jar", false)
        .unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("server.properties")).unwrap(),
        "motd=before\n"
    );
    assert!(dir.path().join("mods/example.jar").exists());
    manager.stop("TEST", Duration::from_secs(2));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("server.properties")).unwrap(),
        "motd=after\n"
    );
    assert!(dir.path().join("mods/example.jar.disabled").exists());
    assert!(!dir.path().join("mods/example.jar").exists());
}
