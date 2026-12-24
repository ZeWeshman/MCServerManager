//! Wraps the `playit` CLI. Reports its output as [`CoreEvent::PlayitLog`].

#[cfg(unix)]
use std::io::Write;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(unix)]
use nix::sys::signal::{kill, Signal};
#[cfg(unix)]
use nix::unistd::Pid;

use super::events::CoreEvent;
use super::util::{hide_window, lock};

#[derive(Clone)]
pub struct PlayitManager {
    tx: Sender<CoreEvent>,
    attached: Arc<Mutex<Option<Child>>>,
}

impl PlayitManager {
    pub fn new(tx: Sender<CoreEvent>) -> Self {
        Self {
            tx,
            attached: Arc::new(Mutex::new(None)),
        }
    }

    fn output(&self, line: impl Into<String>) {
        let _ = self.tx.send(CoreEvent::PlayitLog(line.into()));
    }

    /// Forward every line of `stream` as output (trailing whitespace trimmed).
    fn pump<R: Read + Send + 'static>(&self, stream: R) -> thread::JoinHandle<()> {
        let this = self.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                this.output(line.trim_end());
            }
        })
    }

    /// Run `playit <args>` to completion, streaming its output (stdout and
    /// stderr both). `feed_yes` answers the one confirmation prompt
    /// `playit start` can raise.
    #[cfg(unix)]
    fn run(&self, args: &[&str], feed_yes: bool) {
        let mut command = Command::new("playit");
        command
            .args(args)
            .stdin(if feed_yes {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut command);
        let spawned = command.spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.output("[playit not found on PATH]");
                return;
            }
            Err(err) => {
                self.output(format!("[failed to run playit: {err}]"));
                return;
            }
        };
        if feed_yes {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"y\n");
            }
        }
        let readers: Vec<_> = [
            child.stdout.take().map(|s| self.pump(s)),
            child.stderr.take().map(|s| self.pump(s)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for reader in readers {
            let _ = reader.join();
        }
        let _ = child.wait();
    }

    fn in_background(&self, job: impl FnOnce(PlayitManager) + Send + 'static) {
        let this = self.clone();
        thread::spawn(move || job(this));
    }

    /// Linux installs playitd as a service; Windows runs the agent as a
    /// foreground process owned by MCServerManager.
    #[cfg(unix)]
    pub fn start(&self) {
        self.in_background(|p| p.run(&["start"], true));
    }

    #[cfg(windows)]
    pub fn start(&self) {
        if self.is_attached() {
            self.output("[playit agent is already running]");
            return;
        }
        self.in_background(|p| p.start_windows_agent());
    }

    #[cfg(unix)]
    pub fn stop(&self) {
        self.in_background(|p| p.run(&["stop"], false));
    }

    #[cfg(windows)]
    pub fn stop(&self) {
        let stopped = {
            let mut guard = lock(&self.attached);
            match guard.as_mut() {
                Some(child) => {
                    if matches!(child.try_wait(), Ok(None)) {
                        let _ = child.kill();
                        true
                    } else {
                        false
                    }
                }
                None => false,
            }
        };
        self.output(if stopped {
            "[stopping playit agent]"
        } else {
            "[playit agent is not running]"
        });
    }

    #[cfg(unix)]
    pub fn status(&self) {
        self.in_background(|p| p.run(&["status"], false));
    }

    #[cfg(windows)]
    pub fn status(&self) {
        let running = self.is_attached();
        self.output(if running {
            "[playit agent is running (managed by MCServerManager)]"
        } else {
            "[playit agent is not running (managed by MCServerManager)]"
        });
    }

    #[cfg(unix)]
    pub fn restart(&self) {
        self.in_background(|p| {
            p.run(&["stop"], false);
            p.run(&["start"], true);
        });
    }

    #[cfg(windows)]
    pub fn restart(&self) {
        self.in_background(|p| {
            {
                let mut guard = lock(&p.attached);
                if let Some(child) = guard.as_mut() {
                    if matches!(child.try_wait(), Ok(None)) {
                        let _ = child.kill();
                    }
                }
            }
            // Wait for the output worker to observe process exit before
            // replacing the tracked child with the restarted agent.
            while p.is_attached() {
                thread::sleep(Duration::from_millis(50));
            }
            p.start_windows_agent();
        });
    }

    #[cfg(windows)]
    fn start_windows_agent(&self) {
        let mut command = Command::new("playit");
        command
            .args(["--stdout", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut command);
        let spawned = command.spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.output("[playit not found on PATH]");
                return;
            }
            Err(err) => {
                self.output(format!("[failed to start playit agent: {err}]"));
                return;
            }
        };
        let readers: Vec<_> = [
            child.stdout.take().map(|s| self.pump(s)),
            child.stderr.take().map(|s| self.pump(s)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let child_id = child.id();
        *lock(&self.attached) = Some(child);
        self.output("[playit agent started - streaming live logs]");
        for reader in readers {
            let _ = reader.join();
        }
        let mut guard = lock(&self.attached);
        if guard.as_ref().is_some_and(|child| child.id() == child_id) {
            if let Some(mut child) = guard.take() {
                let _ = child.wait();
            }
        }
        self.output("[playit agent exited]");
    }

    /// Stream `playit attach --stdout` into the log instead of spawning a
    /// graphical terminal - which has nowhere to open a window over SSH.
    pub fn attach(&self) {
        #[cfg(unix)]
        {
            if self.is_attached() {
                self.output("[already attached]");
                return;
            }
            self.in_background(|p| p.attach_loop());
        }
        #[cfg(windows)]
        {
            self.output(if self.is_attached() {
                "[the Windows agent is already running; its logs are streamed automatically]"
            } else {
                "[Windows has no attach command; use Start to launch the foreground agent]"
            });
        }
    }

    #[cfg(unix)]
    fn attach_loop(&self) {
        let mut command = Command::new("playit");
        command
            .args(["attach", "--stdout"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut command);
        let spawned = command.spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.output("[playit not found on PATH]");
                return;
            }
            Err(err) => {
                self.output(format!("[failed to run playit: {err}]"));
                return;
            }
        };
        let readers: Vec<_> = [
            child.stdout.take().map(|s| self.pump(s)),
            child.stderr.take().map(|s| self.pump(s)),
        ]
        .into_iter()
        .flatten()
        .collect();
        *lock(&self.attached) = Some(child);
        self.output("[attached - live status streaming]");

        for reader in readers {
            let _ = reader.join();
        }
        // The streams are closed; reap the child.
        loop {
            let finished = lock(&self.attached)
                .as_mut()
                .is_none_or(|child| !matches!(child.try_wait(), Ok(None)));
            if finished {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        *lock(&self.attached) = None;
        self.output("[detached]");
    }

    /// Best-effort terminal launcher. The streamed Attach action remains
    /// the portable path (and works over SSH); this opens a separate
    /// interactive terminal on desktop platforms.
    pub fn open_terminal(&self) {
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new("cmd");
            command.args(["/C", "start", "", "cmd", "/K", "playit --stdout start"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = Command::new("gnome-terminal");
            command.args(["--", "playit", "attach"]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_window(&mut command);
        match command.spawn() {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(_) => self.output("[no terminal launcher found - use the Attach button instead]"),
        }
    }

    pub fn detach(&self) {
        let detaching = {
            let mut guard = lock(&self.attached);
            match guard.as_mut() {
                Some(child) => {
                    let running = matches!(child.try_wait(), Ok(None));
                    if running {
                        terminate(child);
                    }
                    running
                }
                None => false,
            }
        };
        self.output(if detaching {
            "[detaching...]"
        } else {
            "[not attached]"
        });
    }

    pub fn is_attached(&self) -> bool {
        lock(&self.attached)
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
}

#[cfg(unix)]
fn terminate(child: &mut Child) {
    let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
}

#[cfg(not(unix))]
fn terminate(child: &mut Child) {
    let _ = child.kill();
}
