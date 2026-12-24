//! Best-effort desktop notifications, e.g. so a crash is visible even when
//! not looking at the terminal. Never fails loudly - a notification not
//! showing is not worth taking the app down over.

use std::process::{Command, Stdio};

use super::util::which;

fn spawn_quietly(program: &str, args: &[&str]) {
    let _ = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|mut child| {
            // Reap it in the background so we don't leave zombies behind.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        });
}

pub fn notify(title: &str, message: &str) {
    if cfg!(target_os = "macos") {
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let script = format!(
            "display notification {} with title {}",
            quote(message),
            quote(title)
        );
        spawn_quietly("osascript", &["-e", &script]);
    } else if which("termux-notification").is_some() {
        // Termux (Android): needs the Termux:API app + package installed.
        spawn_quietly(
            "termux-notification",
            &["--title", title, "--content", message],
        );
    } else if which("notify-send").is_some() {
        spawn_quietly("notify-send", &["--", title, message]);
    }
}
