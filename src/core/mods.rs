//! Mod/plugin listing and enable/disable via the standard `.jar.disabled`
//! rename convention - the same one Modrinth App, CurseForge and friends
//! already use, so files toggled here stay recognised if someone switches
//! tools (and vice versa).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DISABLED_SUFFIX: &str = ".disabled";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    /// Always the enabled-form filename, e.g. `somemod.jar`.
    pub name: String,
    pub enabled: bool,
}

fn folder(cwd: &Path, kind: &str) -> PathBuf {
    cwd.join(kind)
}

/// `kind` is `"mods"` or `"plugins"`.
pub fn has_folder(cwd: &Path, kind: &str) -> bool {
    folder(cwd, kind).is_dir()
}

pub fn list_entries(cwd: &Path, kind: &str) -> Vec<ModEntry> {
    let Ok(read_dir) = fs::read_dir(folder(cwd, kind)) else {
        return Vec::new();
    };
    let mut entries: Vec<ModEntry> = Vec::new();
    for item in read_dir.flatten() {
        if !item.path().is_file() {
            continue;
        }
        let filename = item.file_name().to_string_lossy().into_owned();
        if let Some(base) = filename
            .strip_suffix(DISABLED_SUFFIX)
            .filter(|b| b.ends_with(".jar"))
        {
            // A disabled copy always wins over an enabled one with the same name.
            match entries.iter_mut().find(|e| e.name == base) {
                Some(existing) => existing.enabled = false,
                None => entries.push(ModEntry {
                    name: base.to_string(),
                    enabled: false,
                }),
            }
        } else if filename.ends_with(".jar") && !entries.iter().any(|e| e.name == filename) {
            entries.push(ModEntry {
                name: filename,
                enabled: true,
            });
        }
    }
    entries.sort_by_key(|e| e.name.to_lowercase());
    entries
}

/// `name` is always the enabled-form filename, regardless of its current
/// on-disk state.
pub fn toggle_entry(cwd: &Path, kind: &str, name: &str, enable: bool) -> io::Result<()> {
    if !name.ends_with(".jar") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a .jar file: {name:?}"),
        ));
    }
    let enabled_path = folder(cwd, kind).join(name);
    let disabled_path = folder(cwd, kind).join(format!("{name}{DISABLED_SUFFIX}"));
    if enable {
        if disabled_path.is_file() {
            fs::rename(disabled_path, enabled_path)?;
        }
    } else if enabled_path.is_file() {
        fs::rename(enabled_path, disabled_path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir(&mods).unwrap();
        for f in ["b.jar", "A.jar", "c.jar.disabled", "readme.txt"] {
            fs::write(mods.join(f), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn lists_sorted_case_insensitively_with_enabled_state() {
        let dir = setup();
        assert!(has_folder(dir.path(), "mods"));
        assert!(!has_folder(dir.path(), "plugins"));
        let entries = list_entries(dir.path(), "mods");
        let view: Vec<_> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.enabled))
            .collect();
        assert_eq!(view, [("A.jar", true), ("b.jar", true), ("c.jar", false)]);
    }

    #[test]
    fn toggles_by_renaming_and_rejects_non_jars() {
        let dir = setup();
        toggle_entry(dir.path(), "mods", "b.jar", false).unwrap();
        assert!(dir.path().join("mods/b.jar.disabled").is_file());
        toggle_entry(dir.path(), "mods", "c.jar", true).unwrap();
        assert!(dir.path().join("mods/c.jar").is_file());
        assert!(toggle_entry(dir.path(), "mods", "readme.txt", false).is_err());
    }

    #[test]
    fn disabled_copy_wins_when_both_exist() {
        let dir = setup();
        fs::write(dir.path().join("mods/c.jar"), b"x").unwrap();
        let entries = list_entries(dir.path(), "mods");
        assert!(!entries.iter().find(|e| e.name == "c.jar").unwrap().enabled);
    }
}
