//! Drives the real GUI app through egui's accessibility tree (`egui_kittest`),
//! with real server subprocesses behind it - the same approach as the TUI tests.
#![cfg(all(feature = "gui", unix))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use mcmanager::core::{load_config, save_config, Config, ServerEntry};
use mcmanager::gui::app::Tab;
use mcmanager::gui::dialogs::{Dialog, EditDialog, Outcome};
use mcmanager::gui::GuiApp;

const SERVER_SCRIPT: &str = r#"#!/bin/bash
echo "[12:00:01] [main/INFO]: Starting"
echo "[12:00:04] [Server thread/INFO]: Done (3.4s)! For help, type \"help\""
while read -r line; do
  echo "ran: $line"
  [ "$line" = "stop" ] && exit 0
  if [ "$line" = "crash" ]; then
    mkdir -p crash-reports
    printf 'Crash Report\nline two\n' > crash-reports/crash-test.txt
    exit 7
  fi
done
"#;

struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
}

fn rig(names: &[&str]) -> (World, Harness<'static, GuiApp>) {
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
        cfg.servers
            .push(ServerEntry::new(name, &["bash", "./run.sh"], name));
    }
    let cfg_path = dir.path().join("config.json");
    save_config(&cfg_path, &cfg).unwrap();
    let harness = Harness::builder()
        .with_size(egui::vec2(1100.0, 700.0))
        .build_eframe(move |cc| GuiApp::new(&cc.egui_ctx, cfg_path, cfg));
    (World { dir }, harness)
}

/// Step the app until `cond` holds (background events need a few frames).
fn settle(h: &mut Harness<'static, GuiApp>, what: &str, cond: impl Fn(&GuiApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        h.step();
        if cond(h.state()) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(20));
    }
}

/// Click a control, then let the UI settle. Three frames, because a freshly
/// opened egui `Modal` lays itself out invisibly on its first frame - the
/// positions the harness reads only become accurate one frame later.
fn click(h: &mut Harness<'static, GuiApp>, label: &str) {
    h.get_by_label(label).click();
    h.step();
    h.step();
    h.step();
}

fn open_server_tab(h: &mut Harness<'static, GuiApp>, name: &str) {
    click(h, name);
}

fn start_and_wait(h: &mut Harness<'static, GuiApp>) {
    click(h, "Start");
    settle(h, "the server to become ready", |app| {
        app.panels.iter().any(|p| p.running && p.ready)
    });
    // the widgets show the new state one frame after the app learns it
    h.step();
    h.step();
}

fn shutdown(h: &mut Harness<'static, GuiApp>) {
    h.state().manager.force_kill_all();
}

#[test]
fn opens_on_the_playit_tab_with_the_toolbar_and_every_server_tab() {
    let (_w, mut h) = rig(&["ALPHA", "BETA"]);
    h.run();
    assert_eq!(h.state().active, Tab::Playit);
    for label in [
        "Manage servers...",
        "Start all",
        "Stop all",
        "Force kill all",
        "Send",
        "ALPHA",
        "BETA",
        "playit",
    ] {
        assert!(h.query_by_label(label).is_some(), "missing {label:?}");
    }
    for label in ["Attach (live)", "Detach", "Open in terminal", "Ready."] {
        assert!(
            h.query_by_label(label).is_some(),
            "playit tab is missing {label:?}"
        );
    }
}

#[test]
fn tabs_switch_and_show_the_server_controls() {
    let (_w, mut h) = rig(&["ALPHA", "BETA"]);
    open_server_tab(&mut h, "BETA");
    assert_eq!(h.state().active, Tab::Server(1));
    for label in [
        "Start",
        "Stop",
        "Restart",
        "Reload",
        "Force kill",
        "Open server folder",
        "Prev",
        "Next",
        "stopped",
    ] {
        assert!(
            h.query_by_label(label).is_some(),
            "server tab is missing {label:?}"
        );
    }
    click(&mut h, "playit");
    assert_eq!(h.state().active, Tab::Playit);
}

#[test]
fn start_shows_output_status_and_the_console_round_trips() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    assert!(h.query_by_label("running").is_some());
    assert!(h.state().panels[0]
        .log
        .iter()
        .any(|l| l.plain.contains("Done (3.4s)")));

    // the console box is the third text input (broadcast, search, console)
    let inputs: Vec<_> = h
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .collect();
    let console = inputs.last().unwrap();
    console.focus();
    console.type_text("say hello");
    h.step();
    h.key_press(egui::Key::Enter);
    settle(&mut h, "the echoed command", |app| {
        let log = &app.panels[0].log;
        log.iter().any(|l| l.plain == "> say hello")
            && log.iter().any(|l| l.plain == "ran: say hello")
    });
    shutdown(&mut h);
}

#[test]
fn stop_stops_cleanly_and_is_not_a_crash() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    click(&mut h, "Stop");
    settle(&mut h, "a clean stop", |app| {
        !app.panels[0].running
            && app.panels[0]
                .log
                .iter()
                .any(|l| l.plain == "[stopped cleanly]")
    });
    assert_eq!(h.state().panels[0].pending_exit, None);
    assert_eq!(h.state().status_line().0, "Ready.");
}

#[test]
fn crash_flags_the_status_bar_and_offers_the_report() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    h.state().manager.send("ALPHA", "crash");
    settle(&mut h, "the crash report", |app| {
        app.panels[0].pending_exit == Some(7) && app.panels[0].crash_report.is_some()
    });
    h.run();
    assert!(h.query_by_label("CRASHED (code 7)").is_some());
    assert!(
        h.state()
            .status_line()
            .0
            .contains("ALPHA exited with code 7"),
        "{}",
        h.state().status_line().0
    );

    click(&mut h, "View crash report");
    assert!(
        matches!(h.state().dialogs.last(), Some(Dialog::Crash { title, text }) if title == "crash-test.txt" && text.contains("line two"))
    );
    assert!(h.query_by_label("Crash report: crash-test.txt").is_some());
    click(&mut h, "Close");
    assert!(h.state().dialogs.is_empty());

    // starting again clears the crash state
    click(&mut h, "Start");
    settle(&mut h, "a clean restart", |app| {
        app.panels[0].running && app.panels[0].pending_exit.is_none()
    });
    assert!(h.state().panels[0].crash_report.is_none());
    shutdown(&mut h);
}

#[test]
fn force_kill_asks_first_and_cancel_leaves_the_server_alone() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);

    click(&mut h, "Force kill");
    assert!(h
        .query_by_label_contains("Force-kill ALPHA without a graceful stop?")
        .is_some());
    click(&mut h, "Cancel");
    assert!(h.state().dialogs.is_empty() && h.state().manager.any_running());

    click(&mut h, "Force kill");
    // two buttons carry this label now (the panel's, disabled behind the dialog, and the dialog's)
    h.get_all_by_label("Force kill").last().unwrap().click();
    h.step();
    settle(&mut h, "the kill to be logged", |app| {
        app.panels[0].log.iter().any(|l| l.plain == "[killed]")
    });
    assert!(!h.state().manager.any_running());
    assert!(h.state().panels[0]
        .log
        .iter()
        .any(|l| l.plain == "[killed]"));
}

#[test]
fn search_finds_lines_and_reports_the_count() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    let search = h
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .nth(1)
        .unwrap();
    search.focus();
    search.type_text("INFO");
    h.step();
    h.key_press(egui::Key::Enter);
    h.run();
    assert_eq!(h.state().panels[0].search_status, "1 of 2");
    assert!(h.query_by_label("1 of 2").is_some());
    click(&mut h, "Next");
    assert_eq!(h.state().panels[0].search_status, "2 of 2");
    click(&mut h, "Next");
    assert_eq!(h.state().panels[0].search_status, "1 of 2", "wraps around");
    shutdown(&mut h);
}

#[test]
fn properties_save_flow_schedules_changes_while_running() {
    let (w, mut h) = rig(&["ALPHA"]);
    fs::write(
        w.path("ALPHA/server.properties"),
        "# c\npvp=true\nmotd=Hi\n",
    )
    .unwrap();
    h.state_mut().rebuild_panels();
    open_server_tab(&mut h, "ALPHA");
    assert!(h.query_by_label("server.properties").is_some());

    h.state_mut().panels[0].props.as_mut().unwrap()[0].1 = "false".into();
    click(&mut h, "Save server.properties");
    assert!(h.query_by_label("server.properties updated.").is_some());
    assert_eq!(
        fs::read_to_string(w.path("ALPHA/server.properties")).unwrap(),
        "# c\npvp=false\nmotd=Hi\n"
    );
    click(&mut h, "OK");

    start_and_wait(&mut h);
    h.state_mut().panels[0].props.as_mut().unwrap()[0].1 = "true".into();
    click(&mut h, "Save server.properties");
    assert!(h
        .query_by_label("server.properties changes will be applied when the server stops.")
        .is_some());
    click(&mut h, "OK");
    assert!(fs::read_to_string(w.path("ALPHA/server.properties"))
        .unwrap()
        .contains("pvp=false"));
    shutdown(&mut h);
    assert!(fs::read_to_string(w.path("ALPHA/server.properties"))
        .unwrap()
        .contains("pvp=true"));
}

#[test]
fn mods_checkbox_schedules_changes_while_running() {
    let (w, mut h) = rig(&["ALPHA"]);
    fs::create_dir(w.path("ALPHA/mods")).unwrap();
    fs::write(w.path("ALPHA/mods/sodium.jar"), "x").unwrap();
    h.state_mut().rebuild_panels();
    open_server_tab(&mut h, "ALPHA");

    click(&mut h, "sodium.jar");
    assert!(
        w.path("ALPHA/mods/sodium.jar.disabled").is_file(),
        "unchecking disables the mod on disk"
    );
    click(&mut h, "sodium.jar");
    assert!(w.path("ALPHA/mods/sodium.jar").is_file());

    start_and_wait(&mut h);
    h.get_by_label("sodium.jar").click();
    h.step();
    h.step();
    assert!(
        w.path("ALPHA/mods/sodium.jar").is_file(),
        "the running process keeps using the current mod file until it stops"
    );
    shutdown(&mut h);
    assert!(
        w.path("ALPHA/mods/sodium.jar.disabled").is_file(),
        "the queued change is applied after shutdown"
    );
}

#[test]
fn broadcast_reaches_only_running_servers() {
    let (_w, mut h) = rig(&["ALPHA", "BETA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    let broadcast = h
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .next()
        .unwrap();
    broadcast.focus();
    broadcast.type_text("ping");
    h.step();
    click(&mut h, "Send");
    settle(&mut h, "the broadcast", |app| {
        app.panels[0].log.iter().any(|l| l.plain == "ran: ping")
    });
    assert!(!h.state().panels[1]
        .log
        .iter()
        .any(|l| l.plain.contains("ping")));
    assert_eq!(h.state().broadcast, "", "the box clears after sending");
    shutdown(&mut h);
}

#[test]
fn manage_servers_adds_edits_and_removes_and_persists_the_config() {
    let (w, mut h) = rig(&["ALPHA"]);
    click(&mut h, "Manage servers...");
    assert!(h.query_by_label("Manage servers").is_some());
    click(&mut h, "Add");
    assert!(h.query_by_label("Add server").is_some());

    // fill the form through the app (typing into five boxes is the toolkit's job)
    if let Some(Dialog::Edit(edit)) = h.state_mut().dialogs.last_mut() {
        edit.name = "gamma".into();
        edit.cwd = "GAMMA-dir".into();
    }
    click(&mut h, "OK");
    let names: Vec<_> = h
        .state()
        .cfg
        .servers
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(
        names,
        ["ALPHA", "GAMMA"],
        "names are upper-cased like the Python app"
    );
    assert!(h.query_by_label("GAMMA").is_some(), "the new tab appears");
    let saved: Config = load_config(&w.path("config.json")).unwrap();
    assert_eq!(saved.servers[1].command, ["bash", "./run.sh"]);

    // duplicate names stay in the form with an error
    click(&mut h, "Add");
    if let Some(Dialog::Edit(edit)) = h.state_mut().dialogs.last_mut() {
        edit.name = "alpha".into();
        edit.cwd = "x".into();
    }
    click(&mut h, "OK");
    assert!(h.query_by_label("ALPHA already exists.").is_some());
    click(&mut h, "Cancel");

    // select GAMMA in the list and remove it
    h.get_all_by_label_contains("GAMMA").last().unwrap().click();
    h.step();
    click(&mut h, "Remove");
    assert_eq!(h.state().cfg.servers.len(), 1);
    assert_eq!(
        load_config(&w.path("config.json")).unwrap().servers.len(),
        1
    );
    click(&mut h, "Close");
    assert!(h.state().dialogs.is_empty());
}

#[test]
fn editing_keeps_fields_the_form_does_not_show() {
    let (w, mut h) = rig(&["ALPHA"]);
    h.state_mut().cfg.servers[0].ready_pattern = Some("listening".into());
    h.state_mut().cfg.servers[0]
        .extra
        .insert("future".into(), serde_json::json!(1));
    let entry = h.state().cfg.servers[0].clone();
    h.state_mut()
        .dialogs
        .push(Dialog::Manage { selected: Some(0) });
    h.state_mut()
        .dialogs
        .push(Dialog::Edit(Box::new(EditDialog::edit(0, &entry))));
    if let Some(Dialog::Edit(edit)) = h.state_mut().dialogs.last_mut() {
        edit.stop = "quit".into();
    }
    h.step();
    h.step();
    h.step();
    click(&mut h, "OK");
    let saved: Config = load_config(&w.path("config.json")).unwrap();
    assert_eq!(saved.servers[0].stop_command.as_deref(), Some("quit"));
    assert_eq!(saved.servers[0].ready_pattern.as_deref(), Some("listening"));
    assert_eq!(saved.servers[0].extra["future"], serde_json::json!(1));
}

#[test]
fn rebuilding_tabs_keeps_logs_of_unchanged_servers() {
    let (_w, mut h) = rig(&["ALPHA", "BETA"]);
    h.state_mut().panels[0].append_log("keep me");
    h.state_mut().cfg.servers.remove(1);
    h.state_mut().rebuild_panels();
    assert_eq!(h.state().panels.len(), 1);
    assert!(h.state().panels[0].log.iter().any(|l| l.plain == "keep me"));
}

#[test]
fn closing_with_servers_running_asks_and_stopping_gracefully_then_allows_close() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);

    h.state_mut().dialogs.push(Dialog::CloseRunning);
    h.step();
    assert!(h.query_by_label("Servers are still running").is_some());
    click(&mut h, "Cancel");
    assert!(h.state().dialogs.is_empty() && !h.state().is_closing());

    h.state_mut().dialogs.push(Dialog::CloseRunning);
    h.step();
    click(&mut h, "Stop servers and quit");
    assert!(h.state().is_closing());
    settle(&mut h, "the graceful shutdown to finish", |app| {
        app.close_allowed()
    });
    assert!(!h.state().manager.any_running());
}

#[test]
fn force_quit_kills_instead_of_waiting() {
    let (_w, mut h) = rig(&["ALPHA"]);
    open_server_tab(&mut h, "ALPHA");
    start_and_wait(&mut h);
    h.state_mut().apply_outcome_for_test(Outcome::QuitKilling);
    settle(&mut h, "the forced shutdown", |app| app.close_allowed());
    assert!(!h.state().manager.any_running());
}

#[test]
fn closing_with_nothing_running_is_immediate() {
    let (_w, mut h) = rig(&["ALPHA"]);
    h.run();
    assert!(!h.state().close_allowed());
    h.state_mut().request_close_for_test();
    h.step();
    h.step();
    assert!(h.state().close_allowed());
}
