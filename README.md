# MCServerManager

A cross-platform Minecraft server manager with graphical, terminal, command-line, and WebSocket frontends. Manage multiple server processes from one place, monitor their output and resource usage, and work with common server files without constantly switching terminals.

## Features

- **Multiple server profiles** — configure each server's launch command, working directory, display colour, stop command, readiness pattern, and server type.
- **Server type detection** — automatically identify regular servers, proxies, Horizon instances, and bare processes, or choose a type manually.
- **Live console** — view server output and send commands.
- **Process control** — start, stop, restart, and force-stop servers, with graceful shutdown handling.
- **Server tools** — browse and edit `server.properties`, manage mods and plugins, and inspect crash reports.
- **Companion integration** — optional in-game companion support for command completion, player lists, and server statistics.
- **Resource monitoring** — view CPU and memory usage while servers are running.
- **Several interfaces** — choose a desktop GUI, full-screen TUI, interactive CLI, or WebSocket frontend.
- **Portable configuration** — JSON configuration with unknown fields preserved when the file is edited.

## Frontends

| Application | Description |
|---|---|
| `mcmanager-gui` | Desktop application with tabs and graphical server management. |
| `mcmanager-tui` | Full-screen terminal interface. Starts or attaches to the shared backend automatically. Press `F1` in the app to see its key bindings. |
| `mcmanager-cli` | Interactive line-based prompt with command completion. |
| `mcmanager-net` | WebSocket server for network-connected clients. |

The GUI, TUI and CLI use a shared `mcmanager-net` backend daemon. The first instance starts it automatically; later frontend instances attach to the same server processes and receive the same live events. The daemon stays alive after a frontend exits, so another frontend can reconnect later.

## Getting started

### Downloads

Prebuilt packages are produced by GitHub Actions for tagged releases. Check the [Releases page](https://github.com/ZeWeshman/MCServerManager/releases) for available downloads:

- Linux x86-64: `.tar.gz`
- Windows x86-64: `.zip` (GUI application)

Extract the package and launch the frontend you want to use. The GUI package is the simplest option for desktop use. Each tagged release publishes ready-to-run packages for Linux and Windows.

### Build from source

Requirements:

- Rust 1.91 or newer, with Cargo
- A working C/C++ build environment supported by Rust
- On Linux, the system libraries required by the desktop windowing backend when building the GUI

Clone the repository and build the terminal applications:

```sh
git clone https://github.com/ZeWeshman/MCServerManager.git
cd MCServerManager
cargo build --release
```

Build all applications, including the GUI:

```sh
cargo build --release --features gui
```

The executables are placed in `target/release/`:

```sh
./target/release/mcmanager-tui
./target/release/mcmanager-cli
./target/release/mcmanager-net
./target/release/mcmanager-gui  # built with --features gui
```

On Windows, use the corresponding `.exe` files. The GUI feature is optional so terminal-only or headless builds do not need to compile the desktop windowing stack.

## Configuration

MCServerManager uses `mcservermanager.json` by default. It looks for the file in this order:

1. A path passed with `--config` / `-c`
2. The path in the `MCMANAGER_CONFIG` environment variable
3. `mcservermanager.json` in the current working directory
4. `mcservermanager.json` next to the executable

For upgrades, if the new filename is not present, MCServerManager checks for the previous `server_manager_gui_config.json` in the same location. When found, it loads that configuration and writes `mcservermanager.json` with the same settings. The old file is left untouched as a backup. If neither filename exists, a default configuration is created. You can also pass a custom path:

```sh
mcmanager-tui --config /path/to/config.json
```

A minimal server entry looks like this:

```json
{
  "base_dir": "/path/to/servers",
  "servers": [
    {
      "name": "Survival",
      "command": ["java", "-Xms2G", "-Xmx4G", "-jar", "server.jar", "nogui"],
      "cwd": "/path/to/servers/survival",
      "stop_command": "stop"
    }
  ]
}
```

`command` is an argument array, not a shell command string. `cwd` is the working directory used to launch that server. Additional optional settings include `color`, `ready_pattern`, and `type`. The application can create and edit server entries through its management interface as well.

### Server types

Each server entry can specify a `type`:

| Value | Behaviour |
|---|---|
| `auto` (default) | Detect the type automatically when the server starts. This is also used when `type` is omitted. |
| `server` | A regular server process, using the configured readiness pattern and console handling. |
| `proxy` | A proxy such as Velocity, BungeeCord, or Waterfall. |
| `horizon` | A Horizon server, using Horizon's API for status, logs, commands, and lifecycle operations. |
| `bare` | A process without a readiness marker or console input. It is stopped by terminating its process tree. |

For example, set `"type": "proxy"` in a server entry to override automatic detection. You can also choose the type when creating or editing a server in the GUI or TUI.

Automatic detection checks for Horizon indicators (`.horizon/` or the `horizon-server` executable), then proxy configuration (`velocity.toml` or a BungeeCord/Waterfall proxy `config.yml`). If neither is found, the first startup output identifies a regular server. If the process produces no output and is still running after 60 seconds, it is classified as `bare`. Detection is performed on startup, and a manually selected type always takes precedence.

### Network frontend

The WebSocket frontend reads its host, port, and optional authentication token from the `network` section:

```json
{
  "network": {
    "host": "127.0.0.1",
    "port": 8765,
    "token": "replace-this-with-a-long-random-secret"
  }
}
```

The TUI starts the backend automatically using the same config file. To start it manually instead:

```sh
mcmanager-net --config /path/to/config.json
```

A GUI or TUI can explicitly connect to a backend at another address:

```sh
mcmanager-tui --connect ws://127.0.0.1:8765
mcmanager-gui --connect ws://127.0.0.1:8765
mcmanager-cli --connect ws://127.0.0.1:8765
```

The default listener is loopback-only (`127.0.0.1`). To allow other machines to connect, set an appropriate LAN-facing `host`, configure a strong random `token`, and restrict access with your firewall. The backend can start, stop, and send commands to server processes, so do not expose an unauthenticated instance to an untrusted network. The WebSocket transport currently has no TLS encryption; for remote access, use a trusted LAN or tunnel it through SSH/VPN rather than exposing it directly to the internet.

## Platform notes

- **Linux:** terminal and GUI frontends are supported by the build configuration. The GUI uses the system's desktop/windowing libraries.
- **Windows:** the GUI is included in the automated Windows package. Terminal frontends are also built and tested by CI, but their runtime behaviour should be verified in the target console environment.
- **Windows process consoles:** servers use pipes by default. ConPTY is an optional setting (`windows.use_conpty: true`) and is disabled by default; its runtime behaviour is still experimental and may fall back to pipes if startup fails.

## TUI key bindings

Press `F1` inside the TUI for the in-app help. Common controls include:

| Key | Action |
|---|---|
| `F2` | Manage servers |
| `Ctrl+N` / `Ctrl+P` | Next / previous tab |
| `Ctrl+T` | Broadcast a command |
| `F5` / `F6` / `F7` | Start / stop / restart the selected server |
| `F8` | Send `/reload` |
| `F9` | Force-stop (asks for confirmation) |
| `Enter` | Send a console command |
| `Tab` | Complete a command (when companion support is available) |
| `Ctrl+Q` | Quit and gracefully stop managed servers |

## Development

Run the test suite with:

```sh
cargo test --all-targets
```

To include the GUI feature in tests and builds:

```sh
cargo test --features gui
cargo build --release --features gui
```

Contributions, bug reports, and feature requests are welcome. Please include your operating system, the frontend you are using, and relevant logs when reporting a problem.

## License

Distributed under the [MIT License](LICENSE).
