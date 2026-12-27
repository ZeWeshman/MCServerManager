//! App config: where servers live and how to launch them.
//!
//! The JSON file is shared with the Python front-ends (cli/tui/gui/net), so
//! unknown keys are preserved on save and every optional field keeps its
//! "absent" state instead of being silently filled in.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::process::{ServerSpec, DEFAULT_READY_PATTERN};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerType {
    #[default]
    Auto,
    Bare,
    Horizon,
    Server,
    Proxy,
}

impl ServerType {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Bare,
        Self::Horizon,
        Self::Server,
        Self::Proxy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Bare => "Bare",
            Self::Horizon => "Horizon",
            Self::Server => "Server",
            Self::Proxy => "Proxy",
        }
    }

    pub fn parse_label(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "bare" => Some(Self::Bare),
            "horizon" => Some(Self::Horizon),
            "server" => Some(Self::Server),
            "proxy" => Some(Self::Proxy),
            _ => None,
        }
    }
}

pub const CONFIG_FILE_NAME: &str = "mcservermanager.json";
pub const LEGACY_CONFIG_FILE_NAME: &str = "server_manager_gui_config.json";

fn default_base_dir() -> String {
    ".".to_string()
}
fn default_session_name() -> String {
    "mcmanager".to_string()
}
fn default_host() -> String {
    // The backend exposes process-control operations, so local-only is the
    // safe default. Users can opt into LAN access with an explicit host and
    // authentication token.
    "127.0.0.1".to_string()
}
fn default_port() -> u16 {
    8765
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TmuxConfig {
    #[serde(default)]
    pub auto_wrap: bool,
    #[serde(default = "default_session_name")]
    pub session_name: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for TmuxConfig {
    fn default() -> Self {
        Self {
            auto_wrap: false,
            session_name: default_session_name(),
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowsConfig {
    #[serde(default)]
    pub use_conpty: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            token: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerEntry {
    pub name: String,
    pub command: Vec<String>,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_pattern: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "is_auto_server_type")]
    pub server_type: ServerType,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_auto_server_type(value: &ServerType) -> bool {
    *value == ServerType::Auto
}

impl ServerEntry {
    pub fn new(name: &str, command: &[&str], cwd: &str) -> Self {
        Self {
            name: name.to_string(),
            command: command.iter().map(|s| s.to_string()).collect(),
            cwd: cwd.to_string(),
            color: None,
            stop_command: None,
            ready_pattern: None,
            server_type: ServerType::Auto,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_base_dir")]
    pub base_dir: String,
    #[serde(default)]
    pub tmux: TmuxConfig,
    #[serde(default)]
    pub windows: WindowsConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub servers: Vec<ServerEntry>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".to_string());
        let example = |name: &str, script: &str, cwd: &str, color: &str| ServerEntry {
            color: Some(color.to_string()),
            stop_command: Some("stop".to_string()),
            ..ServerEntry::new(name, &["bash", script], cwd)
        };
        Self {
            base_dir: Path::new(&home)
                .join("Documents")
                .to_string_lossy()
                .into_owned(),
            tmux: TmuxConfig::default(),
            windows: WindowsConfig::default(),
            network: NetworkConfig::default(),
            servers: vec![
                example(
                    "FABRIC",
                    "./Start.sh",
                    "Vanilla (Fabric 1.21.10)",
                    "#57C15A",
                ),
                example("VELOCITY", "./Start.sh", "Velocity Proxy", "#E05561"),
                example("NEOFORGE", "./run.sh", "NeoForge Server", "#5599FF"),
            ],
            extra: Map::new(),
        }
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(PathBuf, io::Error),
    Parse(PathBuf, serde_json::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(path, err) => write!(f, "{}: {err}", path.display()),
            ConfigError::Parse(path, err) => {
                write!(f, "{} is not valid config JSON: {err}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Where the config lives. Precedence: explicit path, `$MCMANAGER_CONFIG`,
/// an existing new or legacy config in the current directory, an existing
/// new or legacy config next to the executable, and finally a new config in
/// the current directory. Legacy files are migrated by `load_config`.
pub fn resolve_config_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    if let Some(path) = std::env::var_os("MCMANAGER_CONFIG").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    let in_cwd = PathBuf::from(CONFIG_FILE_NAME);
    let legacy_in_cwd = PathBuf::from(LEGACY_CONFIG_FILE_NAME);
    if in_cwd.is_file() || legacy_in_cwd.is_file() {
        return in_cwd;
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let next_to_exe = exe_dir.join(CONFIG_FILE_NAME);
        let legacy_next_to_exe = exe_dir.join(LEGACY_CONFIG_FILE_NAME);
        if next_to_exe.is_file() || legacy_next_to_exe.is_file() {
            return next_to_exe;
        }
    }
    in_cwd
}

/// Load the config, creating a default one if the file doesn't exist.
///
/// Unlike the Python version, a file that exists but can't be parsed is an
/// *error* rather than something to silently overwrite with the defaults.
pub fn load_config(path: &Path) -> Result<Config, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Migrate the old GUI-named config in place: preserve its contents,
            // write the new filename, and leave the legacy file untouched as a
            // safety net. Explicit/custom config paths are not redirected.
            if path
                .file_name()
                .is_some_and(|name| name == CONFIG_FILE_NAME)
            {
                let legacy_path = path.with_file_name(LEGACY_CONFIG_FILE_NAME);
                match fs::read_to_string(&legacy_path) {
                    Ok(text) => {
                        let cfg: Config = serde_json::from_str(&text)
                            .map_err(|e| ConfigError::Parse(legacy_path.clone(), e))?;
                        save_config(path, &cfg)
                            .map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
                        return Ok(cfg);
                    }
                    Err(legacy_err) if legacy_err.kind() == io::ErrorKind::NotFound => {}
                    Err(legacy_err) => return Err(ConfigError::Io(legacy_path, legacy_err)),
                }
            }
            let cfg = Config::default();
            save_config(path, &cfg).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
            Ok(cfg)
        }
        Err(err) => Err(ConfigError::Io(path.to_path_buf(), err)),
    }
}

/// Write the config atomically (temp file + rename) so a crash mid-write
/// can't leave a half-written file behind.
pub fn save_config(path: &Path, cfg: &Config) -> io::Result<()> {
    let json = serde_json::to_string_pretty(cfg).map_err(io::Error::other)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)
}

pub fn servers_from_config(cfg: &Config) -> Vec<ServerSpec> {
    cfg.servers
        .iter()
        .map(|entry| {
            let cwd = Path::new(&cfg.base_dir).join(&entry.cwd);
            ServerSpec {
                name: entry.name.clone(),
                command: entry.command.clone(),
                cwd: cwd.to_string_lossy().into_owned(),
                color: entry.color.clone().unwrap_or_else(|| "#DDDDDD".to_string()),
                stop_command: entry
                    .stop_command
                    .clone()
                    .unwrap_or_else(|| "stop".to_string()),
                ready_pattern: entry
                    .ready_pattern
                    .clone()
                    .unwrap_or_else(|| DEFAULT_READY_PATTERN.to_string()),
                server_type: entry.server_type,
                use_conpty: cfg.windows.use_conpty,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_the_real_python_written_config() {
        let original = r##"{
  "base_dir": "/home/example/Servers/",
  "servers": [
    {"name": "FABRIC", "command": ["bash", "./Start.sh"], "cwd": "Vanilla (Fabric 1.21.10)", "color": "#57C15A", "stop_command": "stop"},
    {"name": "NEOFORGE", "command": ["bash", "./run.sh"], "cwd": "NeoForge Server", "stop_command": "stop", "color": "#5599FF", "future_key": [1, 2]}
  ],
  "tmux": {"auto_wrap": true, "session_name": "mcmanager"},
  "something_new": {"a": 1}
}"##;
        let cfg: Config = serde_json::from_str(original).unwrap();
        assert!(cfg.tmux.auto_wrap);
        assert_eq!(
            cfg.network.port, 8765,
            "missing sections get their defaults"
        );
        assert_eq!(
            cfg.servers[1].extra["future_key"],
            serde_json::json!([1, 2])
        );

        let again: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg, again);
        assert_eq!(again.extra["something_new"], serde_json::json!({"a": 1}));
    }

    #[test]
    fn server_type_defaults_to_auto_and_persists_explicit_overrides() {
        let mut cfg: Config = serde_json::from_str(
            r#"{ "base_dir": ".", "servers": [
                { "name": "OLD", "command": ["java"], "cwd": "old" },
                { "name": "PROXY", "command": ["java"], "cwd": "proxy", "type": "proxy" }
            ] }"#,
        )
        .unwrap();
        assert_eq!(cfg.servers[0].server_type, ServerType::Auto);
        assert_eq!(cfg.servers[1].server_type, ServerType::Proxy);
        let value = serde_json::to_value(&cfg).unwrap();
        assert!(value["servers"][0].get("type").is_none());
        assert_eq!(value["servers"][1]["type"], "proxy");
        cfg.servers[0].server_type = ServerType::Bare;
        assert_eq!(
            serde_json::to_value(&cfg).unwrap()["servers"][0]["type"],
            "bare"
        );
    }

    #[test]
    fn network_backend_defaults_to_loopback_only() {
        assert_eq!(Config::default().network.host, "127.0.0.1");
    }

    #[test]
    fn relative_cwd_joins_base_dir_and_absolute_wins() {
        let base_dir = std::env::temp_dir().join("mcmanager-base");
        let absolute_cwd = std::env::temp_dir().join("mcmanager-absolute");
        let mut cfg = Config {
            base_dir: base_dir.to_string_lossy().into_owned(),
            servers: vec![],
            ..Config::default()
        };
        cfg.servers
            .push(ServerEntry::new("A", &["bash", "x"], "world"));
        cfg.servers.push(ServerEntry::new(
            "B",
            &["bash", "x"],
            &absolute_cwd.to_string_lossy(),
        ));
        let specs = servers_from_config(&cfg);
        assert_eq!(Path::new(&specs[0].cwd), base_dir.join("world").as_path());
        assert_eq!(Path::new(&specs[1].cwd), absolute_cwd.as_path());
        assert_eq!(specs[0].stop_command, "stop");
        assert_eq!(specs[0].ready_pattern, DEFAULT_READY_PATTERN);
        assert_eq!(specs[0].server_type, ServerType::Auto);
    }

    #[test]
    fn windows_conpty_is_disabled_when_omitted_from_config() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "base_dir": ".",
                "servers": [
                    {"name": "TEST", "command": ["java", "-jar", "server.jar"], "cwd": "server"}
                ]
            }"#,
        )
        .unwrap();

        assert!(!cfg.windows.use_conpty);
        let specs = servers_from_config(&cfg);
        assert_eq!(specs.len(), 1);
        assert!(!specs[0].use_conpty);
    }

    #[test]
    fn windows_conpty_setting_is_propagated_to_server_specs() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "base_dir": ".",
                "windows": {"use_conpty": true},
                "servers": [
                    {"name": "TEST", "command": ["java", "-jar", "server.jar"], "cwd": "server"}
                ]
            }"#,
        )
        .unwrap();

        let specs = servers_from_config(&cfg);
        assert_eq!(specs.len(), 1);
        assert!(specs[0].use_conpty);
    }

    #[test]
    fn migrates_legacy_config_to_new_name_without_removing_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join(LEGACY_CONFIG_FILE_NAME);
        let new_path = dir.path().join(CONFIG_FILE_NAME);
        let original = r#"{ "base_dir": "/servers", "servers": [], "custom": {"keep": true} }"#;
        fs::write(&old_path, original).unwrap();

        let cfg = load_config(&new_path).unwrap();
        assert_eq!(cfg.base_dir, "/servers");
        assert_eq!(cfg.extra["custom"]["keep"], true);
        assert!(new_path.is_file());
        assert_eq!(fs::read_to_string(&old_path).unwrap(), original);
        assert_eq!(load_config(&new_path).unwrap(), cfg);
    }

    #[test]
    fn invalid_legacy_config_is_not_replaced_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join(LEGACY_CONFIG_FILE_NAME);
        let new_path = dir.path().join(CONFIG_FILE_NAME);
        fs::write(&old_path, "{ broken").unwrap();
        assert!(matches!(
            load_config(&new_path),
            Err(ConfigError::Parse(..))
        ));
        assert!(!new_path.exists());
        assert_eq!(fs::read_to_string(old_path).unwrap(), "{ broken");
    }

    #[test]
    fn missing_file_creates_defaults_but_bad_json_is_an_error_not_an_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE_NAME);

        let cfg = load_config(&path).unwrap();
        assert_eq!(cfg.servers.len(), 3);
        assert!(path.is_file());

        fs::write(&path, "{ not json").unwrap();
        assert!(matches!(load_config(&path), Err(ConfigError::Parse(..))));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{ not json",
            "must not clobber the user's file"
        );
    }
}
