//! Entry point for `mcmanager-tui`.

mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;

    use mcmanager::core::{load_config, maybe_reexec_in_tmux, resolve_config_path};

    const USAGE: &str = "\
    mcmanager-tui - Minecraft server manager (terminal UI)

    USAGE:
        mcmanager-tui [--config <path>] [--connect <ws-url>]

    OPTIONS:
        -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                              ./mcservermanager.json (legacy name migrated), then next to
                              the executable; created if missing)
        --connect <ws-url>    Connect to an existing mcmanager-net backend
        -h, --help            Show this help
        -V, --version         Show the version

    Press F1 inside the app for the key bindings.";

    pub fn run() -> ExitCode {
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
                    println!("mcmanager-tui {}", env!("CARGO_PKG_VERSION"));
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
        let cfg = match load_config(&cfg_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        };

        maybe_reexec_in_tmux(&cfg);

        let result = if let Some(url) = connect {
            mcmanager::tui::run_remote(cfg_path, &url, cfg.network.token.as_deref())
        } else {
            mcmanager::tui::run_shared(cfg_path, cfg)
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        }
    }
}

fn main() -> std::process::ExitCode {
    app::run()
}
