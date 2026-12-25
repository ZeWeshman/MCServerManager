#![cfg(unix)]
//! Drives the real `App` (real subprocesses behind it) through ratatui's
//! `TestBackend`, the way the Python suite drove Textual's offscreen pilot.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use mcmanager::core::{load_config, Config, ServerEntry};
use mcmanager::tui::{ui, App};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;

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
    fn new(names: &[&str]) -> (Self, App) {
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
        let path = dir.path().join("config.json");
        mcmanager::core::save_config(&path, &cfg).unwrap();
        let app = App::new(path, cfg);
        (Self { dir }, app)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn ctrl(app: &mut App, c: char) {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn click(app: &mut App, column: u16, row: u16) {
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

fn render_sized(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render(app: &mut App) -> String {
    render_sized(app, 100, 32)
}

/// Pump background events until the rendered screen satisfies `pred`.
fn wait_for(app: &mut App, what: &str, pred: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.pump();
        let screen = render(app);
        if pred(&screen) {
            return screen;
        }
        if Instant::now() > deadline {
            panic!("timed out waiting for {what}; last screen:\n{screen}");
        }
        sleep(Duration::from_millis(25));
    }
}

/// Wait until some server is running *and* has printed its ready line.
/// (Don't wait on the word "running" on screen: it's also in the
/// broadcast bar's placeholder text.)
fn wait_ready(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.panes.iter().any(|p| p.running && p.ready) {
        app.pump();
        assert!(
            Instant::now() < deadline,
            "server never became ready:\n{}",
            render(app)
        );
        sleep(Duration::from_millis(20));
    }
    app.pump();
}

fn shutdown(app: &mut App) {
    app.manager.force_kill_all();
}

#[test]
fn initial_screen_has_header_tabs_playit_controls_and_footer() {
    let (_w, mut app) = World::new(&["ALPHA", "BETA"]);
    let screen = render(&mut app);
    assert!(screen.contains("Minecraft Server Manager"), "{screen}");
    assert!(screen.contains("Ready"));
    assert!(screen.contains("playit") && screen.contains("ALPHA") && screen.contains("BETA"));
    assert!(screen.contains("Attach (live)") && screen.contains("Detach"));
    assert!(screen.contains("F1 Help") && screen.contains("^Q Quit"));
    assert_eq!(
        app.active, 0,
        "starts on the playit tab, like the Python app"
    );
}

#[test]
fn tabs_switch_by_keyboard_and_by_mouse() {
    let (_w, mut app) = World::new(&["ALPHA", "BETA"]);
    ctrl(&mut app, 'n');
    assert!(
        render(&mut app).contains("Force kill"),
        "server tab shows its controls"
    );
    ctrl(&mut app, 'n');
    assert_eq!(app.active, 2);
    ctrl(&mut app, 'n');
    assert_eq!(app.active, 0, "wraps around");
    ctrl(&mut app, 'p');
    assert_eq!(app.active, 2, "and backwards");

    render(&mut app);
    // Click the ALPHA tab label (second tab, after " playit ").
    let hit = app
        .hits
        .iter()
        .find(|h| h.action == mcmanager::tui::action::Action::SelectTab(1))
        .unwrap()
        .rect;
    click(&mut app, hit.x + 2, hit.y);
    assert_eq!(app.active, 1);
}

#[test]
fn start_shows_output_ready_status_and_console_round_trips() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_for(&mut app, "ready", |s| {
        s.contains("Done (3.4s)") && s.contains("running")
    });
    type_text(&mut app, "say hello");
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "echoed command", |s| {
        s.contains("> say hello") && s.contains("ran: say hello")
    });
    assert!(
        render(&mut app).contains("● ALPHA"),
        "tab dot shows it's running"
    );

    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "stop", |s| {
        s.contains("[stopped cleanly]") && s.contains("stopped")
    });
    assert_eq!(app.subtitle, "Ready");
}

#[test]
fn crash_marks_the_ui_offers_the_report_and_clears_on_restart() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    type_text(&mut app, "crash");
    press(&mut app, KeyCode::Enter);
    let screen = wait_for(&mut app, "crash UI", |s| {
        s.contains("CRASHED (code 7)") && s.contains("View crash report")
    });
    assert!(screen.contains("ATTENTION: ALPHA (code 7)"), "{screen}");
    assert!(screen.contains("exited with code 7"), "toast shown");

    ctrl(&mut app, 'e');
    let modal = render(&mut app);
    assert!(
        modal.contains("Crash report: crash-test.txt") && modal.contains("line two"),
        "{modal}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(!render(&mut app).contains("line two"));

    press(&mut app, KeyCode::F(5));
    wait_for(&mut app, "restart clears the crash", |s| {
        s.contains("running") && !s.contains("CRASHED") && !s.contains("ATTENTION")
    });
    shutdown(&mut app);
}

#[test]
fn search_finds_and_reports_matches() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    ctrl(&mut app, 'f');
    type_text(&mut app, "INFO");
    press(&mut app, KeyCode::Enter);
    assert!(render(&mut app).contains("1/2"));
    press(&mut app, KeyCode::Enter);
    assert!(render(&mut app).contains("2/2"));
    press(&mut app, KeyCode::Down);
    assert!(render(&mut app).contains("1/2"), "wraps");
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "zzz");
    press(&mut app, KeyCode::Enter);
    assert!(render(&mut app).contains("no matches"));
    shutdown(&mut app);
}

#[test]
fn force_kill_asks_first_and_defaults_to_cancel() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);

    press(&mut app, KeyCode::F(9));
    let screen = render(&mut app);
    assert!(
        screen.contains("Force-kill ALPHA without a graceful stop?"),
        "{screen}"
    );
    press(&mut app, KeyCode::Enter); // default selection is Cancel
    assert!(
        app.manager.any_running(),
        "Enter on the default must not kill"
    );
    assert!(!render(&mut app).contains("Force-kill"));

    press(&mut app, KeyCode::F(9));
    press(&mut app, KeyCode::Char('y'));
    wait_for(&mut app, "kill", |s| {
        s.contains("[killed]") && s.contains("stopped")
    });
    assert!(!app.manager.any_running());
}

#[test]
fn properties_edit_save_flow_when_stopped() {
    let (w, mut app) = World::new(&["ALPHA"]);
    fs::write(
        w.path("ALPHA/server.properties"),
        "# comment\npvp=true\nmax-players=20\nmotd=Hi\n",
    )
    .unwrap();
    app.rebuild_panes();
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(4));
    let screen = render(&mut app);
    assert!(
        screen.contains("▼ server.properties") && screen.contains("max-players"),
        "{screen}"
    );

    press(&mut app, KeyCode::Right); // value column
    press(&mut app, KeyCode::Enter); // pvp: true -> false
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // max-players: numeric mode
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter); // confirm 22
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // motd: opens the text editor
    assert!(render(&mut app).contains("Edit motd"));
    for _ in 0..2 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "Welcome!");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('s'));

    let saved = fs::read_to_string(w.path("ALPHA/server.properties")).unwrap();
    assert_eq!(
        saved,
        "# comment\npvp=false\nmax-players=22\nmotd=Welcome!\n"
    );
    assert!(render(&mut app).contains("server.properties saved."));
}

#[test]
fn mods_toggle_schedules_changes_while_running() {
    let (w, mut app) = World::new(&["ALPHA"]);
    fs::create_dir(w.path("ALPHA/mods")).unwrap();
    fs::write(w.path("ALPHA/mods/a.jar"), "x").unwrap();
    app.rebuild_panes();
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Char(' '));
    assert!(w.path("ALPHA/mods/a.jar.disabled").is_file());
    assert!(render(&mut app).contains("[ ] a.jar"));
    press(&mut app, KeyCode::Char(' '));
    assert!(w.path("ALPHA/mods/a.jar").is_file());

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Char(' '));
    assert!(
        w.path("ALPHA/mods/a.jar").is_file(),
        "must not rename under a running server"
    );
    assert!(
        render(&mut app).contains("scheduled for next stop"),
        "toast explains the scheduled change"
    );
    shutdown(&mut app);
    assert!(
        w.path("ALPHA/mods/a.jar.disabled").is_file(),
        "queued change is applied on shutdown"
    );
}

#[test]
fn manage_servers_adds_edits_removes_and_persists_the_config() {
    let (w, mut app) = World::new(&["ALPHA"]);
    press(&mut app, KeyCode::F(2));
    assert!(render(&mut app).contains("Manage servers"));

    // add
    press(&mut app, KeyCode::Char('a'));
    type_text(&mut app, "gamma");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "GAMMA-dir");
    ctrl(&mut app, 's');
    assert_eq!(app.cfg.servers.len(), 2);
    assert_eq!(
        app.cfg.servers[1].name, "GAMMA",
        "names are upper-cased like the Python app"
    );
    assert_eq!(app.cfg.servers[1].command, ["bash", "./run.sh"]);

    // validation: duplicates are refused and the form stays open
    press(&mut app, KeyCode::Char('a'));
    type_text(&mut app, "alpha");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "x");
    ctrl(&mut app, 's');
    let screen = render(&mut app);
    assert!(
        screen.contains("ALPHA already exists.") && screen.contains("Add server"),
        "{screen}"
    );
    press(&mut app, KeyCode::Esc);

    // remove the first and close: config is written and tabs rebuilt
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Esc);
    let on_disk: Config = load_config(&w.path("config.json")).unwrap();
    assert_eq!(
        on_disk
            .servers
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["GAMMA"]
    );
    let screen = render(&mut app);
    let tab_bar = screen.lines().nth(1).unwrap();
    assert!(
        tab_bar.contains("GAMMA") && !tab_bar.contains("ALPHA"),
        "{screen}"
    );
}

#[test]
fn editing_a_server_keeps_unknown_fields_like_ready_pattern() {
    let (w, mut app) = World::new(&["ALPHA"]);
    app.cfg.servers[0].ready_pattern = Some("listening".into());
    app.cfg.servers[0]
        .extra
        .insert("future".into(), serde_json::json!(1));
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "quit");
    ctrl(&mut app, 's');
    press(&mut app, KeyCode::Esc);
    let on_disk: Config = load_config(&w.path("config.json")).unwrap();
    assert_eq!(on_disk.servers[0].stop_command.as_deref(), Some("quit"));
    assert_eq!(
        on_disk.servers[0].ready_pattern.as_deref(),
        Some("listening")
    );
    assert_eq!(on_disk.servers[0].extra["future"], serde_json::json!(1));
}

#[test]
fn broadcast_reaches_only_running_servers() {
    let (_w, mut app) = World::new(&["ALPHA", "BETA"]);
    ctrl(&mut app, 't');
    type_text(&mut app, "say nobody home");
    press(&mut app, KeyCode::Enter);
    assert!(render(&mut app).contains("No servers are running."));

    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    ctrl(&mut app, 't');
    type_text(&mut app, "ping");
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "broadcast arrival", |s| {
        s.contains("ran: ping") && s.contains("Sent to 1 server.")
    });
    ctrl(&mut app, 'n');
    assert!(
        !render(&mut app).contains("ran: ping"),
        "BETA never received it"
    );
    shutdown(&mut app);
}

#[test]
fn quit_with_nothing_running_exits_and_with_servers_stops_them_first() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'q');
    assert!(app.should_quit);

    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    ctrl(&mut app, 'q');
    assert!(!app.should_quit && app.quitting);
    assert!(render(&mut app).contains("Stopping servers..."));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !app.should_quit && Instant::now() < deadline {
        app.pump();
        sleep(Duration::from_millis(25));
    }
    assert!(
        app.should_quit,
        "graceful stop completes, then the app exits"
    );
    assert!(!app.manager.any_running());
}

#[test]
fn help_modal_opens_and_closes_and_ctrl_c_only_hints() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    press(&mut app, KeyCode::F(1));
    assert!(render(&mut app).contains("manage servers"));
    press(&mut app, KeyCode::Esc);
    assert!(!render(&mut app).contains("manage servers"));
    ctrl(&mut app, 'c');
    assert!(!app.should_quit);
    assert!(render(&mut app).contains("Press Ctrl+Q to quit."));
}

#[test]
fn modal_swallows_clicks_aimed_at_the_screen_behind_it() {
    let (_w, mut app) = World::new(&["ALPHA", "BETA"]);
    press(&mut app, KeyCode::F(1));
    render(&mut app);
    let tab = app
        .hits
        .iter()
        .find(|h| h.action == mcmanager::tui::action::Action::SelectTab(2))
        .unwrap()
        .rect;
    click(&mut app, tab.x, tab.y);
    assert_eq!(
        app.active, 0,
        "the click must not reach the BETA tab behind the modal"
    );
}

#[test]
fn small_terminals_get_a_message_instead_of_a_panic() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    assert!(render_sized(&mut app, 20, 6).contains("Terminal too small"));
}

#[test]
fn narrow_phone_sized_terminal_wraps_controls_and_keeps_everything_reachable() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    let screen = render_sized(&mut app, 42, 28);
    assert!(
        screen.contains("Force kill") && screen.contains("stopped"),
        "{screen}"
    );
    assert!(screen.contains("Prev") && screen.contains("Next"));
    assert!(screen.contains("Quit"));
}

#[test]
fn log_scrolls_with_keys_and_wheel_and_follows_again_on_ctrl_end() {
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    press(&mut app, KeyCode::F(5));
    wait_ready(&mut app);
    for i in 0..60 {
        type_text(&mut app, &format!("n{i}"));
        press(&mut app, KeyCode::Enter);
    }
    wait_for(&mut app, "last echo", |s| s.contains("ran: n59"));
    press(&mut app, KeyCode::PageUp);
    let scrolled = render(&mut app);
    assert!(scrolled.contains("lines below"), "{scrolled}");
    assert!(!scrolled.contains("ran: n59"));
    app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
    let followed = render(&mut app);
    assert!(followed.contains("ran: n59") && !followed.contains("lines below"));
    shutdown(&mut app);
}

#[allow(dead_code)]
fn unused(_: &Path) {}

#[test]
fn main_buttons_are_touch_sized_only_when_the_terminal_is_tall() {
    use mcmanager::tui::action::Action;
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');

    let start_height = |app: &mut App, h: u16| {
        render_sized(app, 100, h);
        app.hits
            .iter()
            .find(|hit| hit.action == Action::Start)
            .unwrap()
            .rect
            .height
    };
    assert_eq!(
        start_height(&mut app, 32),
        1,
        "short terminal keeps the compact button"
    );
    assert_eq!(
        start_height(&mut app, 44),
        3,
        "tall terminal gets the 3-row button"
    );

    // The whole 3-row button is clickable, not just its middle line.
    render_sized(&mut app, 100, 44);
    let rect = app
        .hits
        .iter()
        .find(|hit| hit.action == Action::Start)
        .unwrap()
        .rect;
    click(&mut app, rect.x + 1, rect.y); // top edge row
    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.panes[0].running && Instant::now() < deadline {
        app.pump();
        sleep(Duration::from_millis(20));
    }
    assert!(
        app.panes[0].running,
        "clicking the top row of a tall button starts the server"
    );
    shutdown(&mut app);

    // and the playit tab's buttons grow too
    ctrl(&mut app, 'p');
    render_sized(&mut app, 100, 44);
    assert_eq!(
        app.hits
            .iter()
            .find(|h| h.action == Action::PlayitStart)
            .unwrap()
            .rect
            .height,
        3
    );
}

/// The footer row: every hint is clickable and does what its key does.
fn footer_click(app: &mut App, action: mcmanager::tui::action::Action) {
    render(app);
    let footer_row = 31; // render() draws 32 rows
    let rect = app
        .hits
        .iter()
        .find(|h| h.action == action && h.rect.y == footer_row)
        .unwrap_or_else(|| panic!("no footer hint for {action:?}"))
        .rect;
    click(app, rect.x, rect.y);
}

#[test]
fn footer_hints_are_clickable_and_match_their_keys() {
    use mcmanager::tui::action::Action;
    let (w, mut app) = World::new(&["ALPHA"]);
    fs::write(w.path("ALPHA/server.properties"), "a=1\n").unwrap();
    app.rebuild_panes();

    // global hints work from any tab
    footer_click(&mut app, Action::Help);
    assert!(
        render(&mut app).contains("manage servers"),
        "F1 hint opens the help"
    );
    press(&mut app, KeyCode::Esc);
    footer_click(&mut app, Action::Quit);
    assert!(app.should_quit, "^Q hint quits (nothing running)");
    app.should_quit = false;

    // playit tab hints
    footer_click(&mut app, Action::PlayitStatus);
    wait_for(&mut app, "playit output", |s| {
        s.contains("playit not found") || s.contains("status")
    });

    // server tab hints
    ctrl(&mut app, 'n');
    footer_click(&mut app, Action::FocusSearch);
    type_text(&mut app, "needle");
    assert_eq!(
        app.panes[0].search.value(),
        "needle",
        "^F hint focuses the search box"
    );
    app.dispatch(Action::CycleSections); // no room for this hint at 100 columns (see the wide-footer test)
    assert!(
        render(&mut app).contains("▼ server.properties"),
        "F4 hint opens the first section"
    );
    // (^T Broadcast has no room in a 100-column footer; the bar itself is the click target)
    render(&mut app);
    let bar = app
        .hits
        .iter()
        .find(|h| h.action == Action::FocusBroadcast)
        .unwrap()
        .rect;
    click(&mut app, bar.x + 10, bar.y);
    type_text(&mut app, "hi");
    assert_eq!(
        app.broadcast.value(),
        "hi",
        "clicking the broadcast bar focuses it"
    );
    footer_click(&mut app, Action::Manage);
    assert!(
        render(&mut app).contains("Manage servers"),
        "F2 hint opens manage servers"
    );
    press(&mut app, KeyCode::Esc);

    footer_click(&mut app, Action::Start);
    wait_ready(&mut app);
    footer_click(&mut app, Action::Kill);
    assert!(
        render(&mut app).contains("Force-kill ALPHA"),
        "F9 hint asks before killing"
    );
    press(&mut app, KeyCode::Char('y'));
    wait_for(&mut app, "kill", |s| s.contains("[killed]"));
}

#[test]
fn footer_hint_hit_areas_cover_the_text_not_the_gaps() {
    use mcmanager::tui::action::Action;
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    let screen = render(&mut app);
    let footer = screen.lines().last().unwrap().to_string();
    let start = app
        .hits
        .iter()
        .find(|h| h.action == Action::Start && h.rect.y == 31)
        .unwrap()
        .rect;
    let covered: String = footer
        .chars()
        .skip(start.x as usize)
        .take(start.width as usize)
        .collect();
    assert_eq!(covered, "F5 Start");
}

#[test]
fn tall_buttons_have_extra_horizontal_padding() {
    use mcmanager::tui::action::Action;
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    let screen = render_sized(&mut app, 100, 44);
    let hit = app
        .hits
        .iter()
        .find(|h| h.action == Action::Start)
        .unwrap()
        .rect;
    assert_eq!(hit.width, "Start".len() as u16 + 4);
    let middle: String = screen
        .lines()
        .nth(hit.y as usize + 1)
        .unwrap()
        .chars()
        .skip(hit.x as usize)
        .take(hit.width as usize)
        .collect();
    assert_eq!(
        middle, "  Start  ",
        "two spaces of padding each side of the label"
    );
}

#[test]
fn a_wide_footer_has_a_clickable_hint_for_every_server_tab_key() {
    use mcmanager::tui::action::Action;
    let (_w, mut app) = World::new(&["ALPHA"]);
    ctrl(&mut app, 'n');
    render_sized(&mut app, 160, 32);
    let on_footer: Vec<Action> = app
        .hits
        .iter()
        .filter(|h| h.rect.y == 31)
        .map(|h| h.action.clone())
        .collect();
    for expected in [
        Action::Start,
        Action::Stop,
        Action::Restart,
        Action::McReload,
        Action::Kill,
        Action::FocusSearch,
        Action::CycleSections,
        Action::FocusBroadcast,
        Action::Help,
        Action::Manage,
        Action::Quit,
    ] {
        assert!(
            on_footer.contains(&expected),
            "missing footer hint for {expected:?}"
        );
    }
}
