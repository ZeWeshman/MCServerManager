//! UI-agnostic core, shared by any front-end. Nothing in here knows about
//! terminals or widgets - everything is reported back as [`CoreEvent`]s on
//! an `mpsc` channel handed in at construction time.

pub mod backend;
pub mod companion;
pub mod config;
pub mod crash;
pub mod events;
pub mod folder;
pub mod history;
pub mod horizon;
pub mod mods;
pub mod notify;
pub mod playit;
pub mod process;
pub mod properties;
pub mod resources;
pub mod sparkline;
pub mod tmux;
pub mod util;

pub use backend::Backend;
pub use companion::{CompanionClient, CompletionBroker};
pub use config::{
    load_config, resolve_config_path, save_config, servers_from_config, Config, ConfigError,
    ServerEntry, ServerType, CONFIG_FILE_NAME,
};
pub use crash::find_latest_crash_report;
pub use events::CoreEvent;
pub use folder::{open_or_copy_server_folder, FolderAction};
pub use history::TickHistory;
pub use horizon::HorizonClient;
pub use mods::{
    has_folder as has_mod_folder, list_entries as list_mod_entries,
    toggle_entry as toggle_mod_entry, ModEntry,
};
pub use notify::notify;
pub use playit::PlayitManager;
pub use process::{
    ServerControl, ServerInfo, ServerManager, ServerSpec, DEFAULT_READY_PATTERN, STOP_ALL_TIMEOUT,
    STOP_TIMEOUT,
};
pub use properties::{read_properties, write_properties};
pub use resources::{ResourceMonitor, Usage};
pub use sparkline::{render_sparkline, render_tps_sparkline};
pub use tmux::maybe_reexec_in_tmux;
