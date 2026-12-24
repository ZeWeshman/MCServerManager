// A double-clicked GUI app on Windows shouldn't open a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use mcmanager::core::{load_config, resolve_config_path};

const USAGE: &str = "\
mcmanager-gui - Minecraft server manager (graphical)

USAGE:
    mcmanager-gui [--config <path>]

OPTIONS:
    -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                          ./server_manager_gui_config.json, then next to
                          the executable; created if missing)
    -h, --help            Show this help
    -V, --version         Show the version";

fn main() -> ExitCode {
    let mut explicit: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("mcmanager-gui {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-c" | "--config" => match args.next() {
                Some(path) => explicit = Some(PathBuf::from(path)),
                None => {
                    eprintln!("error: {arg} needs a path\n\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("error: unrecognised argument {other:?}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    let cfg_path = resolve_config_path(explicit);
    let result = match load_config(&cfg_path) {
        Ok(cfg) => mcmanager::gui::run(cfg_path, cfg),
        Err(err) => {
            eprintln!("error: {err}");
            mcmanager::gui::run_error(err.to_string())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
