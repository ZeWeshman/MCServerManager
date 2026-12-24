//! Entry point for `mcmanager-cli`.

mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;

    use mcmanager::cli::{CliApp, Output};
    use mcmanager::core::{load_config, maybe_reexec_in_tmux, resolve_config_path};

    const USAGE: &str = "\
    mcmanager-cli - Minecraft server manager (line-based prompt)

    USAGE:
        mcmanager-cli [--config <path>]

    OPTIONS:
        -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                              ./server_manager_gui_config.json, then next to
                              the executable; created if missing)
        -h, --help            Show this help
        -V, --version         Show the version

    Nothing starts automatically: use `start <server>` once the prompt is up.";

    pub fn run() -> ExitCode {
        let mut explicit: Option<PathBuf> = None;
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
        let cfg = match load_config(&resolve_config_path(explicit)) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        };
        maybe_reexec_in_tmux(&cfg);

        let (app, rx) = CliApp::new(&cfg, Output::stdout());
        app.spawn_router(rx);
        ExitCode::from(app.run().clamp(0, 255) as u8)
    }
}

fn main() -> std::process::ExitCode {
    app::run()
}
