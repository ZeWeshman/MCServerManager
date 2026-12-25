#![cfg(unix)]
//! The CLI front-end: command parsing and handlers against real temp
//! directories, plus the real binary driven over a pipe.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mcmanager::cli::{hex_to_ansi_fg, CliApp, Cmd, Output};
use mcmanager::core::{save_config, Config, CoreEvent, ServerEntry};

const SERVER_SCRIPT: &str = r#"#!/bin/bash
echo "Done (1.0s)! ready"
while read -r line; do
  echo "ran: $line"
  [ "$line" = "stop" ] && exit 0
  [ "$line" = "crash" ] && exit 5
done
"#;

fn world(names: &[&str]) -> (tempfile::TempDir, Config) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        base_dir: dir.path().to_string_lossy().into_owned(),
        servers: vec![],
        ..Config::default()
    };
    for name in names {
        let server_dir = dir.path().join(name);
        fs::create_dir_all(&server_dir).unwrap();
        let script = server_dir.join("run.sh");
        fs::write(&script, SERVER_SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut entry = ServerEntry::new(name, &["bash", "./run.sh"], name);
        entry.color = Some("#57C15A".into());
        cfg.servers.push(entry);
    }
    (dir, cfg)
}

fn app(cfg: &Config) -> (Arc<CliApp>, Output) {
    let out = Output::capture();
    let (app, rx) = CliApp::new(cfg, out.clone());
    app.spawn_router(rx);
    (app, out)
}

fn run(app: &CliApp, line: &str) {
    app.execute(app.parse_command(line));
}

fn wait_for_output(out: &Output, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !out.captured().iter().any(|l| l.contains(needle)) {
        assert!(
            Instant::now() < deadline,
            "never saw {needle:?}; got {:#?}",
            out.captured()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn shortcuts_follow_the_reserved_and_ambiguous_rules() {
    let (_d, cfg) = world(&["ALPHA", "BETA", "FABRIC", "FOO"]);
    let (app, out) = app(&cfg);
    // a = broadcast (reserved), f is claimed twice -> nobody gets it, b is free
    assert_eq!(app.by_shortcut.get("b").map(String::as_str), Some("BETA"));
    assert!(!app.by_shortcut.contains_key("a") && !app.by_shortcut.contains_key("f"));
    assert_eq!(app.by_fullname["alpha"], "ALPHA");
    assert!(out
        .captured()
        .iter()
        .any(|l| l.contains("'f' is ambiguous between FABRIC and FOO")));

    app.print_help();
    let help = out.captured().pop().unwrap();
    assert!(help.contains("b/beta <cmd> -> BETA"), "{help}");
    assert!(
        help.contains("alpha <cmd> -> ALPHA (no free single-letter shortcut)"),
        "{help}"
    );
    assert!(
        help.contains("playit <attach|detach|open|restart|start|status|stop>"),
        "{help}"
    );
}

#[test]
fn parse_command_matches_the_original_grammar() {
    let (_d, cfg) = world(&["ALPHA", "BETA"]);
    let (app, _out) = app(&cfg);
    let p = |s: &str| app.parse_command(s);
    assert_eq!(p(""), Cmd::Empty);
    assert_eq!(p("   "), Cmd::Empty);
    assert_eq!(p("stop"), Cmd::StopAll);
    assert_eq!(p("stop beta"), Cmd::Stop("beta".into()));
    assert_eq!(p("start  beta "), Cmd::Start("beta".into()));
    assert_eq!(
        p("start"),
        Cmd::Unknown,
        "no argument: falls through to help, like the original"
    );
    assert_eq!(p("kill beta"), Cmd::Kill("beta".into()));
    assert_eq!(p("r beta"), Cmd::Restart("beta".into()));
    assert_eq!(p("playit status"), Cmd::Playit("status".into()));
    assert_eq!(p("playit nonsense"), Cmd::Unknown);
    assert_eq!(p("props"), Cmd::Props(None));
    assert_eq!(
        p("props beta motd hi there"),
        Cmd::Props(Some("beta motd hi there".into()))
    );
    assert_eq!(p("mods"), Cmd::Mods(None));
    assert_eq!(p("plugins beta"), Cmd::Plugins(Some("beta".into())));
    assert_eq!(p("stats beta"), Cmd::Stats(Some("beta".into())));
    assert_eq!(p("a say hi"), Cmd::Broadcast("say hi".into()));
    assert_eq!(
        p("beta say hi"),
        Cmd::Send {
            server: "BETA".into(),
            text: "say hi".into()
        }
    );
    assert_eq!(
        p("b say hi"),
        Cmd::Send {
            server: "BETA".into(),
            text: "say hi".into()
        }
    );
    assert_eq!(
        p("BETA say hi"),
        Cmd::Send {
            server: "BETA".into(),
            text: "say hi".into()
        },
        "case-insensitive"
    );
    assert_eq!(
        p("alpha list"),
        Cmd::Send {
            server: "ALPHA".into(),
            text: "list".into()
        }
    );
    assert_eq!(p("nonsense words"), Cmd::Unknown);
}

#[test]
fn colours_come_from_the_config_and_bad_hex_means_none() {
    assert_eq!(hex_to_ansi_fg("#57C15A"), "\x1b[38;2;87;193;90m");
    assert_eq!(hex_to_ansi_fg(""), "");
    assert_eq!(hex_to_ansi_fg("#12"), "");
    assert_eq!(hex_to_ansi_fg("#GGGGGG"), "");
}

#[test]
fn start_send_stop_round_trip_with_tagged_coloured_output() {
    let (_d, cfg) = world(&["ALPHA"]);
    let (app, out) = app(&cfg);
    run(&app, "start alpha");
    wait_for_output(&out, "Done (1.0s)! ready");
    let line = out
        .captured()
        .into_iter()
        .find(|l| l.contains("Done (1.0s)"))
        .unwrap();
    assert_eq!(
        line,
        "\x1b[38;2;87;193;90m[ALPHA]\x1b[0m Done (1.0s)! ready"
    );

    run(&app, "alpha hello world");
    wait_for_output(&out, "ran: hello world");
    run(&app, "a broadcast!");
    wait_for_output(&out, "ran: broadcast!");

    assert_eq!(
        app.execute(app.parse_command("stop")),
        Some(0),
        "plain `stop` stops everything and exits"
    );
    assert!(!app.manager.any_running());
}

#[test]
fn crash_prints_guidance_and_puts_attention_in_the_prompt() {
    let (_d, cfg) = world(&["ALPHA"]);
    let (app, out) = app(&cfg);
    assert_eq!(app.prompt(), "> ");
    run(&app, "start alpha");
    wait_for_output(&out, "ready");
    run(&app, "alpha crash");
    wait_for_output(&out, "exited with code 5!");
    let text = out.captured().join("\n");
    assert!(
        text.contains("Type 'stop' to stop all servers or 'r ALPHA' to restart it."),
        "{text}"
    );
    assert_eq!(app.prompt(), "[ATTENTION: ALPHA(5)] > ");
    app.manager.force_kill_all();
}

#[test]
fn usage_unknown_and_empty_input_behave_like_the_original() {
    let (_d, cfg) = world(&["ALPHA"]);
    let (app, out) = app(&cfg);
    run(&app, "start nope");
    run(&app, "kill");
    run(&app, "props");
    run(&app, "stats");
    run(&app, "");
    run(&app, "start");
    let lines = out.captured();
    assert!(
        lines.iter().any(|l| l.contains("Unknown server: \"NOPE\"")),
        "{lines:#?}"
    );
    assert!(lines
        .iter()
        .any(|l| l.contains("Usage: props <server> [key] [value]")));
    assert!(lines.iter().any(|l| l.contains("Usage: stats <server>")));
    assert_eq!(
        lines.iter().filter(|l| l.contains("Commands:")).count(),
        3,
        "bare `kill`, empty input and bare `start` all fall through to the help, like the original"
    );
}

#[test]
fn props_read_set_and_schedule_while_running() {
    let (d, cfg) = world(&["ALPHA", "BETA"]);
    fs::write(
        d.path().join("ALPHA/server.properties"),
        "#c\nmotd=Hi\nmax-players=20\n",
    )
    .unwrap();
    let (app, out) = app(&cfg);
    run(&app, "props alpha");
    run(&app, "props alpha motd");
    run(&app, "props alpha nothing");
    run(&app, "props alpha motd Hello there");
    run(&app, "props beta");
    let text = out.captured().join("\n");
    assert!(
        text.contains("ALPHA motd=Hi") && text.contains("ALPHA max-players=20"),
        "{text}"
    );
    assert!(text.contains("ALPHA nothing is not set"));
    assert!(text.contains("ALPHA set motd=Hello there"));
    assert!(text.contains("BETA has no server.properties file"));
    assert_eq!(
        fs::read_to_string(d.path().join("ALPHA/server.properties")).unwrap(),
        "#c\nmotd=Hello there\nmax-players=20\n"
    );

    run(&app, "start alpha");
    wait_for_output(&out, "ready");
    run(&app, "props alpha motd Nope");
    wait_for_output(&out, "ALPHA scheduled motd=Nope for next stop");
    assert!(fs::read_to_string(d.path().join("ALPHA/server.properties"))
        .unwrap()
        .contains("motd=Hello there"));
    app.execute(app.parse_command("stop"));
    assert!(fs::read_to_string(d.path().join("ALPHA/server.properties"))
        .unwrap()
        .contains("motd=Nope"));
}

#[test]
fn mods_list_query_and_toggle_with_jar_suffix_optional() {
    let (d, cfg) = world(&["ALPHA"]);
    fs::create_dir(d.path().join("ALPHA/mods")).unwrap();
    fs::write(d.path().join("ALPHA/mods/sodium.jar"), "x").unwrap();
    fs::write(d.path().join("ALPHA/mods/iris.jar.disabled"), "x").unwrap();
    let (app, out) = app(&cfg);
    run(&app, "mods alpha");
    run(&app, "mods alpha sodium");
    run(&app, "mods alpha sodium off");
    run(&app, "mods alpha iris.jar on");
    run(&app, "mods alpha ghost");
    run(&app, "mods alpha sodium maybe");
    run(&app, "plugins alpha");
    let text = out.captured().join("\n");
    assert!(
        text.contains("ALPHA iris.jar [disabled]") && text.contains("ALPHA sodium.jar [enabled]"),
        "{text}"
    );
    assert!(text.contains("ALPHA sodium.jar disabled") && text.contains("ALPHA iris.jar enabled"));
    assert!(text.contains("has no mods entry named \"ghost.jar\""));
    assert!(text.contains("Usage: mods <server> <n> on|off"));
    assert!(text.contains("ALPHA has no plugins folder"));
    assert!(
        d.path().join("ALPHA/mods/sodium.jar.disabled").is_file()
            && d.path().join("ALPHA/mods/iris.jar").is_file()
    );
}

#[test]
fn stats_reports_live_companion_data_or_says_there_is_none() {
    let (d, cfg) = world(&["ALPHA"]);
    let (app, out) = app(&cfg);
    run(&app, "stats alpha");
    assert!(out
        .captured()
        .iter()
        .any(|l| l.contains("No live stats for ALPHA (companion mod not connected)")));

    // a fake mod on a real socket
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        d.path().join("ALPHA/.mcmanager-companion-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let mod_thread = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        for _ in 0..40 {
            writeln!(sock, r#"{{"type":"tick","mspt":12.5,"tps":19.5}}"#).unwrap();
        }
        writeln!(
            sock,
            r#"{{"type":"players","online":["Steve"],"count":1,"max":20}}"#
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(3));
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        run(&app, "stats alpha");
        if out
            .captured()
            .iter()
            .any(|l| l.contains("Players 1/20: Steve"))
            || Instant::now() > deadline
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let line = out
        .captured()
        .into_iter()
        .rev()
        .find(|l| l.contains("ALPHA:"))
        .unwrap();
    assert!(
        line.contains("MSPT 12.5  TPS 19.5")
            && line.contains("TPS trend ")
            && line.contains("Players 1/20: Steve"),
        "{line}"
    );
    app.stop_companions();
    mod_thread.join().unwrap();
}

#[test]
fn completion_menus_for_commands_servers_and_playit() {
    let (_d, cfg) = world(&["ALPHA", "BETA"]);
    let (app, _out) = app(&cfg);
    assert_eq!(
        app.complete_line("st"),
        (0, vec!["start".to_string(), "stats".into(), "stop".into()])
    );
    assert_eq!(app.complete_line("pl").1, ["playit", "plugins"]);
    assert_eq!(app.complete_line("start b"), (6, vec!["beta".to_string()]));
    assert_eq!(app.complete_line("stop ").1, ["alpha", "beta"]);
    assert_eq!(
        app.complete_line("playit st"),
        (7, vec!["start".to_string(), "status".into(), "stop".into()])
    );
    assert!(
        app.complete_line("start beta extra").1.is_empty(),
        "only two levels, like the original"
    );
    assert!(
        app.complete_line("beta /gam").1.is_empty(),
        "no companion connected: no suggestions, no hang"
    );
}

#[test]
fn companion_completion_round_trips_through_the_broker() {
    let (d, cfg) = world(&["ALPHA"]);
    let (app, _out) = app(&cfg);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        d.path().join("ALPHA/.mcmanager-companion-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let mod_thread = std::thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let mut writer = sock.try_clone().unwrap();
        let mut reader = BufReader::new(sock);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        let id = request["id"].as_str().unwrap();
        writeln!(
            writer,
            r#"{{"type":"complete_response","id":"{id}","suggestions":["/gamemode","/gamerule"]}}"#
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(500));
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let (start, options) = loop {
        let result = app.complete_line("alpha /gam");
        if !result.1.is_empty() || Instant::now() > deadline {
            break result;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    assert_eq!(
        (start, options),
        (6, vec!["/gamemode".to_string(), "/gamerule".into()])
    );
    app.stop_companions();
    mod_thread.join().unwrap();
    let _ = CoreEvent::PlayitLog(String::new());
}

// ------------------------------------------------------- the real binary
fn spawn_cli(cfg_path: &std::path::Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_mcmanager-cli"))
        .arg("--local")
        .arg("--config")
        .arg(cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn binary_runs_a_scripted_session_over_a_pipe_and_exits_cleanly() {
    let (d, cfg) = world(&["ALPHA"]);
    let path = d.path().join("config.json");
    save_config(&path, &cfg).unwrap();
    let mut child = spawn_cli(&path);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let wait_line = |stdout: &mut BufReader<std::process::ChildStdout>, needle: &str| {
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            line.clear();
            if stdout.read_line(&mut line).unwrap() == 0 {
                break;
            }
            if line.contains(needle) {
                return;
            }
        }
        panic!("never saw {needle:?}");
    };
    wait_line(&mut stdout, "Commands:");
    writeln!(stdin, "start alpha").unwrap();
    wait_line(&mut stdout, "Done (1.0s)");
    writeln!(stdin, "alpha ping").unwrap();
    wait_line(&mut stdout, "ran: ping");
    writeln!(stdin, "stop").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "exit status {status:?}");
}

#[test]
fn binary_stops_servers_when_its_input_ends() {
    let (d, cfg) = world(&["ALPHA"]);
    let path = d.path().join("config.json");
    save_config(&path, &cfg).unwrap();
    let mut child = spawn_cli(&path);
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "start alpha").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    drop(stdin); // EOF with nobody left to type `stop`
    let status = child.wait().unwrap();
    assert!(status.success());
    let leftovers = Command::new("pgrep")
        .args(["-f", &format!("{}/ALPHA", d.path().display())])
        .output()
        .unwrap();
    assert!(leftovers.stdout.is_empty(), "server must not be orphaned");
}

#[test]
fn binary_rejects_bad_arguments_and_bad_config() {
    let bin = env!("CARGO_BIN_EXE_mcmanager-cli");
    let out = Command::new(bin).arg("--wat").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("c.json");
    fs::write(&bad, "{ nope").unwrap();
    let out = Command::new(bin).arg("-c").arg(&bad).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(&bad).unwrap(),
        "{ nope",
        "never clobbers the user's file"
    );
}
