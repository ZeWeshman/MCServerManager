//! CPU%/RAM sampling for a running server's whole process tree.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};

use sysinfo::{Pid, System};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Usage {
    Sample {
        cpu_percent: f32,
        mem_mb: f64,
    },
    /// The platform won't let us look (some Android/Termux setups block
    /// enough of `/proc`). Reported once instead of retrying forever.
    Unavailable,
}

/// CPU%/RAM for a server's whole process tree (not just the immediate
/// `bash ./run.sh` wrapper - java is usually its child, or replaces it
/// entirely if the launch script `exec`s), summed over root + descendants.
///
/// CPU percentages are only meaningful relative to the previous refresh, so
/// one `System` is kept alive across samples.
pub struct ResourceMonitor {
    sys: System,
    unavailable: bool,
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceMonitor {
    pub fn new() -> Self {
        Self {
            sys: System::new(),
            unavailable: false,
        }
    }

    /// `None` if the process is gone.
    pub fn sample(&mut self, root_pid: u32) -> Option<Usage> {
        if self.unavailable {
            return Some(Usage::Unavailable);
        }
        // sysinfo shouldn't panic on a locked-down /proc, but "monitoring is
        // a nicety" is a good reason to be paranoid about it.
        let refreshed = catch_unwind(AssertUnwindSafe(|| self.sys.refresh_processes()));
        if refreshed.is_err() || self.sys.processes().is_empty() {
            self.unavailable = true;
            return Some(Usage::Unavailable);
        }
        self.sys.process(Pid::from_u32(root_pid))?;
        let tree = descendants_of(&self.sys, root_pid);
        let (mut cpu, mut mem) = (0.0f32, 0u64);
        for pid in tree.iter().chain(std::iter::once(&root_pid)) {
            if let Some(process) = self.sys.process(Pid::from_u32(*pid)) {
                cpu += process.cpu_usage();
                // On Linux, sysinfo exposes individual threads in the process
                // table as well as process leaders. Every thread reports the
                // same address-space RSS, so summing them multiplies RAM by
                // the JVM's thread count. Only count each thread group's leader.
                if is_process_leader(*pid) {
                    mem += process.memory();
                }
            }
        }
        Some(Usage::Sample {
            cpu_percent: cpu,
            mem_mb: mem as f64 / (1024.0 * 1024.0),
        })
    }

    /// Kept for API parity with the per-server cache the Python version
    /// needed; sysinfo prunes dead processes itself.
    pub fn forget(&mut self, _server: &str) {}
}

/// Linux `/proc` exposes each thread as a task with its own PID. `sysinfo`
/// consequently reports the same process RSS for every thread. The Tgid
/// field identifies the thread-group (process) leader; only that entry owns
/// the memory figure we want to count.
#[cfg(target_os = "linux")]
fn is_process_leader(pid: u32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("Tgid:")?.trim().parse::<u32>().ok())
        == Some(pid)
}

#[cfg(not(target_os = "linux"))]
fn is_process_leader(_pid: u32) -> bool {
    true
}

fn descendants_of(sys: &System, root: u32) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, process) in sys.processes() {
        if let Some(parent) = process.parent() {
            children
                .entry(parent.as_u32())
                .or_default()
                .push(pid.as_u32());
        }
    }
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack = vec![root];
    let mut out = Vec::new();
    while let Some(pid) = stack.pop() {
        for &child in children.get(&pid).into_iter().flatten() {
            if seen.insert(child) {
                out.push(child);
                stack.push(child);
            }
        }
    }
    out
}

/// Every live descendant of `root`, from a fresh look at the process table.
/// Empty (not an error) if the platform doesn't let us look.
pub fn descendant_pids(root: u32) -> Vec<u32> {
    catch_unwind(|| {
        let mut sys = System::new();
        sys.refresh_processes();
        descendants_of(&sys, root)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn samples_own_process_tree_including_a_child() {
        let mut child = Command::new("sleep").arg("5").spawn().unwrap();
        let me = std::process::id();
        assert!(descendant_pids(me).contains(&child.id()));

        let mut monitor = ResourceMonitor::new();
        match monitor.sample(me) {
            Some(Usage::Sample { mem_mb, .. }) => assert!(mem_mb > 0.0),
            Some(Usage::Unavailable) => {} // locked-down /proc: acceptable
            None => panic!("our own process must exist"),
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
