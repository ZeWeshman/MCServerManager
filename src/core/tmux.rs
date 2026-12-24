//! Optional: if this app is launched directly in a plain terminal (not
//! already inside tmux) and tmux is installed, re-exec inside a tmux
//! session and hand the terminal off to `tmux attach`. That way the
//! manager keeps running - and is reattachable from anywhere - even after
//! the terminal closes.
//!
//! Off by default (see `tmux.auto_wrap` in the config): it changes how the
//! app behaves on launch, so it's opt-in, not a surprise.

use super::config::Config;
#[cfg(unix)]
use super::util::which;
#[cfg(unix)]
use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::process::{Command, Stdio};

/// Replaces the current process with `tmux attach` to a session running
/// this same app, creating that session first if needed. Never returns if
/// it actually wraps; a normal return means "keep running in this terminal".
#[cfg(unix)]
pub fn maybe_reexec_in_tmux(cfg: &Config) {
    if !cfg.tmux.auto_wrap
        || std::env::var_os("TMUX").is_some()
        || !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    {
        return;
    }
    let Some(tmux) = which("tmux") else { return };
    let session = if cfg.tmux.session_name.is_empty() {
        "mcmanager"
    } else {
        cfg.tmux.session_name.as_str()
    };

    let exists = Command::new(&tmux)
        .args(["has-session", "-t", session])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());

    if !exists {
        // Rebuild the exact command that launched us so the new session
        // runs the same app the same way.
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
        let created = Command::new(&tmux)
            .args(["new-session", "-d", "-s", session, "-c"])
            .arg(cwd)
            .arg(exe)
            .args(std::env::args_os().skip(1))
            .status();
        if !created.is_ok_and(|s| s.success()) {
            eprintln!("[mcmanager] couldn't create tmux session '{session}', starting normally in this terminal instead.");
            return;
        }
    }

    // exec() only returns if it failed.
    let err = Command::new(&tmux).args(["attach", "-t", session]).exec();
    eprintln!("[mcmanager] failed to attach to tmux session '{session}': {err}");
}

/// tmux isn't a thing on Windows: nothing to wrap.
#[cfg(not(unix))]
pub fn maybe_reexec_in_tmux(_cfg: &Config) {}
