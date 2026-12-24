//! Finds the crash report (if any) produced by a server's most recent
//! unexpected exit, so it can be shown right in the tab.

use std::fs;
use std::path::{Path, PathBuf};

use super::util::system_time_to_secs;

/// Newest `.txt` under `cwd/crash-reports` modified at/after `since` (the
/// server's last start time, in Unix seconds) - so an old crash report from
/// a previous session isn't mistaken for this one.
pub fn find_latest_crash_report(cwd: &Path, since: f64) -> Option<PathBuf> {
    let read_dir = fs::read_dir(cwd.join("crash-reports")).ok()?;
    read_dir
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "txt"))
        .filter_map(|e| {
            let mtime = system_time_to_secs(e.metadata().ok()?.modified().ok()?);
            (mtime >= since).then(|| (mtime, e.path()))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn picks_newest_report_since_start_and_ignores_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let crashes = dir.path().join("crash-reports");
        fs::create_dir(&crashes).unwrap();
        let now = SystemTime::now();
        let write = |name: &str, age_secs: u64| {
            let path = crashes.join(name);
            let file = fs::File::create(&path).unwrap();
            file.set_modified(now - Duration::from_secs(age_secs))
                .unwrap();
        };
        write("old.txt", 3600);
        write("recent-a.txt", 20);
        write("recent-b.txt", 10);
        write("not-a-report.log", 1);

        let since = system_time_to_secs(now) - 60.0;
        assert_eq!(
            find_latest_crash_report(dir.path(), since).unwrap(),
            crashes.join("recent-b.txt")
        );
        assert!(find_latest_crash_report(dir.path(), system_time_to_secs(now) + 5.0).is_none());
        assert!(find_latest_crash_report(&dir.path().join("nope"), 0.0).is_none());
    }
}
