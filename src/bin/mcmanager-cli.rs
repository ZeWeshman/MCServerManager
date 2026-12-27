//! Entry point for `mcmanager-cli`.

mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::Arc;

    use mcmanager::cli::{CliApp, Output};
    use mcmanager::core::{load_config, maybe_reexec_in_tmux, resolve_config_path};
    use mcmanager::net::client::NetworkClient;

    const USAGE: &str = "\
    mcmanager-cli - Minecraft server manager (line-based prompt)

    USAGE:
        mcmanager-cli [--config <path>] [--connect <ws-url>] [--local]

    OPTIONS:
        -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                              ./mcservermanager.json (legacy name migrated), then next to
                              the executable; created if missing)
        --connect <ws-url>    Connect to an existing mcmanager-net backend
        --local               Run a standalone backend in this process
        -h, --help            Show this help
        -V, --version         Show the version

    The shared backend starts automatically on first launch; use `start <server>` to start a server.";

    pub fn run() -> ExitCode {
        let mut explicit: Option<PathBuf> = None;
        let mut connect: Option<String> = None;
        let mut local = false;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return ExitCode::SUCCESS;
                }
                "-V" | "--version" => {
                    println!("mcmanager-cli {}", env!("CARGO_PKG_VERSION"));
                    return ExitCode::SUCCESS;
                }
                "--local" => local = true,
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

        let output = Output::stdout();
        let (app, rx) = if local {
            CliApp::new(&cfg, output)
        } else if let Some(url) = connect {
            let client = match NetworkClient::connect(&url, cfg.network.token.as_deref()) {
                Ok(client) => Arc::new(client),
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match CliApp::new_remote_client(client, output) {
                Ok(result) => result,
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            let client = match NetworkClient::connect_or_start(&cfg_path, &cfg) {
                Ok(client) => client,
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match CliApp::new_remote_client(client, output) {
                Ok(result) => result,
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            }
        };
        app.spawn_router(rx);
        ExitCode::from(app.run().clamp(0, 255) as u8)
    }
}

fn main() -> std::process::ExitCode {
    app::run()
}
