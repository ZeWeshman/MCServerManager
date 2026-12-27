//! Entry point for `mcmanager-net`.

mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use mcmanager::core::{
        load_config, maybe_reexec_in_tmux, resolve_config_path, STOP_ALL_TIMEOUT,
    };
    use mcmanager::net::NetworkFrontend;
    #[cfg(unix)]
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

    const USAGE: &str = "\
    mcmanager-net - Minecraft server manager (WebSocket network front-end)

    USAGE:
        mcmanager-net [--config <path>]

    OPTIONS:
        -c, --config <path>   Config file (default: $MCMANAGER_CONFIG, then
                              ./mcservermanager.json (legacy name migrated), then next to
                              the executable; created if missing)
        -h, --help            Show this help
        -V, --version         Show the version

    Host, port and token come from the \"network\" section of the config. Run
    this instead of the CLI/TUI, not alongside them.";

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
                    println!("mcmanager-net {}", env!("CARGO_PKG_VERSION"));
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
        let config_path = resolve_config_path(explicit);
        let cfg = match load_config(&config_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        };
        maybe_reexec_in_tmux(&cfg);

        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            if let Err(err) = signal_hook::flag::register(signal, stop.clone()) {
                eprintln!("warning: couldn't install a handler for signal {signal}: {err}");
            }
        }
        #[cfg(not(unix))]
        if let Err(err) = ctrlc::set_handler({
            let stop = stop.clone();
            move || stop.store(true, Ordering::SeqCst)
        }) {
            eprintln!("warning: couldn't install Ctrl+C handler: {err}");
        }

        if cfg.network.token.is_none()
            && !matches!(cfg.network.host.as_str(), "127.0.0.1" | "localhost" | "::1")
        {
            eprintln!("warning: the backend is listening on a non-loopback address without an authentication token");
        }

        let (frontend, rx) = NetworkFrontend::new_with_config(
            &cfg,
            config_path,
            &cfg.network.host,
            cfg.network.token.clone(),
        );
        let addr = match frontend.serve(cfg.network.port, rx) {
            Ok(addr) => addr,
            Err(err) => {
                eprintln!(
                    "error: can't listen on {}:{}: {err}",
                    cfg.network.host, cfg.network.port
                );
                return ExitCode::FAILURE;
            }
        };
        println!(
            "[net] listening on {}:{}{}",
            cfg.network.host,
            addr.port(),
            if cfg.network.token.is_none() {
                " (no auth)"
            } else {
                ""
            }
        );

        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }

        // Like the TUI's Ctrl+Q: closing this stops every managed server
        // gracefully rather than leaving them orphaned.
        println!("\n[net] shutting down -- stopping all servers...");
        frontend.shutdown();
        frontend.manager.stop_all(STOP_ALL_TIMEOUT);
        ExitCode::SUCCESS
    }
}

fn main() -> std::process::ExitCode {
    app::run()
}
