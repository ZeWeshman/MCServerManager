// A double-clicked GUI app on Windows shouldn't open a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use mcmanager::core::{load_config, resolve_config_path};

const USAGE: &str = "\
mcmanager-gui - Minecraft server manager (graphical)

USAGE:
    mcmanager-gui [--config <path>] [--connect <ws-url>]

OPTIONS:
    -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                          ./mcservermanager.json (legacy name migrated), then next to
                          the executable; created if missing)
    --connect <ws-url>    Connect to an existing mcmanager-net backend
    -h, --help            Show this help
    -V, --version         Show the version";

fn main() -> ExitCode {
    let mut explicit: Option<PathBuf> = None;
    let mut connect: Option<String> = None;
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
            "--connect" => match args.next() {
                Some(url) => connect = Some(url),
                None => {
                    eprintln!("error: {arg} needs a WebSocket URL\n\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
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
        Ok(cfg) => {
            if let Some(url) = connect {
                mcmanager::gui::run_remote(cfg_path, &url, cfg.network.token.as_deref())
            } else {
                mcmanager::gui::run_shared(cfg_path, cfg)
            }
        }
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
