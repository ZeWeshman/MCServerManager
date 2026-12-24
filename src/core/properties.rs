//! Reading/writing `server.properties` files. Pure file I/O.

use std::fs;
use std::path::Path;

fn read_lossy(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// `key=value` pairs in file order. Blank lines, comments and lines without
/// an `=` are skipped.
pub fn read_properties(path: &Path) -> Vec<(String, String)> {
    let Some(text) = read_lossy(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let stripped = line.trim();
            if stripped.is_empty() || stripped.starts_with('#') {
                return None;
            }
            let (key, value) = stripped.split_once('=')?;
            Some((key.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

/// Rewrite only the lines whose key is in `updates`, leaving comments,
/// blank lines and ordering alone. Keys not already in the file are
/// appended at the end.
pub fn write_properties(path: &Path, updates: &[(String, String)]) -> std::io::Result<()> {
    // Later duplicates win but keep the position of the first occurrence,
    // like assigning into a dict does.
    let mut remaining: Vec<(String, String)> = Vec::new();
    for (key, value) in updates {
        match remaining.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value.clone(),
            None => remaining.push((key.clone(), value.clone())),
        }
    }

    let existing = read_lossy(path).unwrap_or_default();
    let mut out = String::with_capacity(existing.len() + 64);
    for line in existing.split_inclusive('\n') {
        let stripped = line.trim();
        let key = (!stripped.is_empty() && !stripped.starts_with('#'))
            .then(|| stripped.split_once('=').map(|(k, _)| k.trim().to_string()))
            .flatten();
        match key.and_then(|k| remaining.iter().position(|(rk, _)| *rk == k)) {
            Some(idx) => {
                let (k, v) = remaining.remove(idx);
                out.push_str(&format!("{k}={v}\n"));
            }
            None => out.push_str(line),
        }
    }
    if !remaining.is_empty() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for (k, v) in remaining {
        out.push_str(&format!("{k}={v}\n"));
    }
    fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn reads_pairs_and_skips_noise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.properties");
        fs::write(
            &path,
            "#Minecraft server properties\n\nmotd = A=B server \nmax-players=20\nnonsense\n",
        )
        .unwrap();
        assert_eq!(
            read_properties(&path),
            pairs(&[("motd", "A=B server"), ("max-players", "20")])
        );
        assert!(read_properties(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn write_keeps_comments_and_order_and_appends_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.properties");
        fs::write(&path, "#comment\nmotd=old\n\nmax-players=20\nlast=1").unwrap();
        write_properties(
            &path,
            &pairs(&[("max-players", "50"), ("brand-new", "yes"), ("motd", "new")]),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "#comment\nmotd=new\n\nmax-players=50\nlast=1\nbrand-new=yes\n"
        );
    }

    #[test]
    fn write_creates_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.properties");
        write_properties(&path, &pairs(&[("a", "1")])).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a=1\n");
    }
}
