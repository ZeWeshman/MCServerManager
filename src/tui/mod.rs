//! The ratatui front-end: `run` owns the terminal and the event loop.

pub mod action;
pub mod ansi;
pub mod app;
pub mod input;
pub mod log;
pub mod modal;
pub mod pane;
pub mod theme;
pub mod toast;
pub mod ui;

use std::io::{self, stdout};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::sys::termios::tcgetattr;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::Terminal;
#[cfg(unix)]
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

pub use app::App;

use crate::core::Config;
use crate::net::client::NetworkClient;

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
}

/// Run the TUI until the user quits. Blocks.
pub fn run(cfg_path: PathBuf, cfg: Config) -> io::Result<()> {
    run_app(App::new(cfg_path, cfg))
}

/// Start or attach to the per-user backend daemon, then run the TUI as a
/// network client. This is the normal multi-frontend entry point.
pub fn run_shared(cfg_path: PathBuf, cfg: Config) -> io::Result<()> {
    let client = NetworkClient::connect_or_start(&cfg_path, &cfg).map_err(io::Error::other)?;
    let app = App::new_remote_client(cfg_path, client).map_err(io::Error::other)?;
    run_app(app)
}

/// Run the same TUI against an explicitly supplied backend URL.
pub fn run_remote(cfg_path: PathBuf, url: &str, token: Option<&str>) -> io::Result<()> {
    let app = App::new_remote(cfg_path, url, token).map_err(io::Error::other)?;
    run_app(app)
}

fn run_app(mut app: App) -> io::Result<()> {
    app.manager.start_resource_poller(Duration::from_secs(2));
    // A `kill` (or the terminal going away) should shut servers down
    // gracefully rather than leave them orphaned.
    #[cfg(unix)]
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, app.term_flag.clone())?;
    }
    #[cfg(not(unix))]
    ctrlc::set_handler({
        let term_flag = app.term_flag.clone();
        move || term_flag.store(true, std::sync::atomic::Ordering::SeqCst)
    })
    .map_err(|err| io::Error::other(format!("could not install Ctrl+C handler: {err}")))?;

    // Never leave the user's terminal in raw mode, even on a panic.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));

    enable_raw_mode()?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let result = event_loop(&mut terminal, &mut app);
    restore_terminal();
    app.manager.stop_resource_poller();
    result
}

/// What the dedicated input thread reports.
enum Input {
    Event(Event),
    /// Reading from the terminal failed - it's gone (SSH dropped, window closed...).
    Gone,
}

/// Terminal input is read on its own thread. If the terminal hangs up,
/// Linux returns EOF forever and crossterm's reader spins on it; keeping
/// that on a side thread means the main loop stays alive to notice, stop
/// the servers gracefully and exit (which also ends the spinning thread).
fn spawn_input_thread() -> mpsc::Receiver<Input> {
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("input".into())
        .spawn(move || loop {
            match event::read() {
                Ok(event) => {
                    if tx.send(Input::Event(event)).is_err() {
                        return;
                    }
                }
                Err(_) => {
                    let _ = tx.send(Input::Gone);
                    return;
                }
            }
        });
    drop(spawned);
    rx
}

/// A hung-up terminal fails `tcgetattr` (EIO) even though it still "exists".
#[cfg(unix)]
fn terminal_is_gone() -> bool {
    tcgetattr(std::io::stdin()).is_err()
}

// Windows consoles do not expose the Unix termios hangup test. Crossterm
// read/draw errors remain the portable indication that the console vanished.
#[cfg(not(unix))]
fn terminal_is_gone() -> bool {
    false
}

fn handle_input(app: &mut App, input: Input) {
    match input {
        Input::Event(Event::Key(key)) => app.on_key(key),
        Input::Event(Event::Mouse(mouse)) => app.on_mouse(mouse),
        Input::Event(Event::Paste(text)) => app.on_paste(&text),
        Input::Event(Event::Resize(..)) => app.dirty = true,
        Input::Event(_) => {}
        Input::Gone => app.terminal_lost(),
    }
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<()> {
    let input = spawn_input_thread();
    let mut last_second = 0;
    let mut last_health_check = Instant::now();
    while !app.should_quit {
        app.pump();
        let second = chrono::Local::now().timestamp();
        if second != last_second {
            last_second = second; // the header clock ticks
            app.dirty = true;
        }
        if app.dirty && !app.terminal_gone {
            if let Err(err) = terminal.draw(|frame| ui::draw(frame, app)) {
                if !terminal_is_gone() {
                    return Err(err);
                }
                app.terminal_lost();
            }
            app.dirty = false;
        }
        if last_health_check.elapsed() >= Duration::from_secs(1) {
            last_health_check = Instant::now();
            if !app.terminal_gone && terminal_is_gone() {
                app.terminal_lost();
            }
        }
        match input.recv_timeout(Duration::from_millis(40)) {
            Ok(first) => {
                handle_input(app, first);
                while let Ok(more) = input.try_recv() {
                    handle_input(app, more);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => app.terminal_lost(),
        }
    }
    Ok(())
}
