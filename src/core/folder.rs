//! Frontend-side helpers for acting on server paths.
//!
//! Paths belong to the backend. A frontend may only use them as local paths
//! when it is connected to a backend on the same machine.
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderAction {
    OpenedTmuxPane,
    CopiedPath,
}

/// Open a local server directory in a new tmux pane when possible; otherwise
/// copy the path to the frontend machine's clipboard. Remote paths are never
/// passed to the local tmux process.
pub fn open_or_copy_server_folder(
    path: &Path,
    backend_is_local: bool,
) -> Result<FolderAction, String> {
    if backend_is_local && std::env::var_os("TMUX").is_some() {
        let result = Command::new("tmux")
            .arg("split-window")
            .arg("-c")
            .arg(path)
            .status();
        if matches!(result, Ok(status) if status.success()) {
            return Ok(FolderAction::OpenedTmuxPane);
        }
        // If tmux is no longer reachable, copying the path is still useful.
    }

    copy_path(path)?;
    Ok(FolderAction::CopiedPath)
}

fn copy_path(path: &Path) -> Result<(), String> {
    let value = path.to_string_lossy();
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("clip", &[])];
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    for (program, args) in candidates {
        let Ok(mut child) = Command::new(program)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(value.as_bytes()).is_err() {
                let _ = child.kill();
                continue;
            }
        }
        if matches!(child.wait(), Ok(status) if status.success()) {
            return Ok(());
        }
    }

    // OSC 52 lets terminal emulators copy to the user's local clipboard even
    // when the frontend itself is running over SSH. Terminals may restrict it.
    if std::io::stdout().is_terminal() {
        let encoded = base64(value.as_bytes());
        let mut stdout = std::io::stdout().lock();
        if write!(stdout, "\x1b]52;c;{encoded}\x07").is_ok() && stdout.flush().is_ok() {
            return Ok(());
        }
    }

    Err(format!(
        "Couldn't copy the server path to the clipboard. Path: {}",
        path.display()
    ))
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (a << 16) | (b << 8) | c;
        output.push(TABLE[((value >> 18) & 63) as usize] as char);
        output.push(TABLE[((value >> 12) & 63) as usize] as char);
        output.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 63) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            TABLE[(value & 63) as usize] as char
        } else {
            '='
        });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn osc52_payload_uses_standard_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"/home/user/server"), "L2hvbWUvdXNlci9zZXJ2ZXI=");
    }
}
