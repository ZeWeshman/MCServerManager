# mcmanager (Rust port)

Native Rust port of MCServerManager: a UI-agnostic **core** plus four
front-ends that mirror the Python ones:

| Binary | Python original | What it is |
|---|---|---|
| `mcmanager-tui` | `tui.py` | full-screen terminal UI (ratatui), styled after the Textual one |
| `mcmanager-cli` | `cli.py` | line prompt with Tab completion; server output scrolls above it |
| `mcmanager-net` | `net.py` | WebSocket server (same protocol, works with `net-client.html`) |
| `mcmanager-gui` | `gui.py` | graphical window (egui) - the one to hand to friends; Windows/macOS/Linux |

It reads and writes the **same `server_manager_gui_config.json`** as the Python
version (unknown keys are preserved), so both can be used side by side.

## Build & run

```sh
cargo build --release          # Termux: pkg install rust
./target/release/mcmanager-tui                 # picks up ./server_manager_gui_config.json
./target/release/mcmanager-cli --config PATH   # or $MCMANAGER_CONFIG
./target/release/mcmanager-net                 # host/port/token from the config's "network" section
```

Config lookup: `--config`, `$MCMANAGER_CONFIG`, `./server_manager_gui_config.json`,
next to the executable, else a default file is created in the current directory.
`tmux.auto_wrap` is honoured (re-execs inside tmux, like the Python version).

`mcmanager-tui`, `mcmanager-cli`, `mcmanager-net` and `mcmanager-gui` all compile
for Windows as well as Unix. The TUI and CLI use Crossterm/Rustyline; they do not
require Windows Terminal specifically and are intended to work in both Windows
Terminal and the traditional Windows Console Host (ConHost). Windows console
runtime behavior still needs native testing. Needs Rust 1.91+.

### The graphical version

It's behind a cargo feature so phone/headless builds don't pull in the windowing stack:

```sh
cargo build --release --features gui      # -> target/release/mcmanager-gui
```

On Linux it needs the usual desktop libraries at run time (OpenGL and xkbcommon -
already there on any desktop distro).

On Windows, servers use plain pipes by default. This is the reliable fallback and
works with ordinary Java server launchers, although some launchers may disable
ANSI colours when they detect that they are not attached to a terminal. To opt in
to a Windows ConPTY, set windows.use_conpty to true in
server_manager_gui_config.json. ConPTY is attempted at startup and automatically
falls back to pipes if it cannot be created or the process cannot be launched.
The ConPTY implementation uses portable-pty; the actual Windows runtime path
still needs testing on a Windows machine. The TUI/CLI use the Windows console
through Crossterm and Rustyline; Windows Terminal is not a hard requirement.

To give it to friends: push a tag (`git tag v0.1.0 && git push --tags`) and the
included GitHub Actions workflow builds and attaches a Windows `.zip` and
macOS/Linux `.tar.gz` to the release page. Friends unzip, run `mcmanager-gui`,
and use *Manage servers...* to add theirs - no Rust or Python needed.

## Keys (F1 shows these in-app; the mouse works for everything too)

| Where | Key | Does |
|---|---|---|
| anywhere | `F1` help, `F2` manage servers, `Ctrl+N/P` (or Alt+←/→) next/prev tab, `Ctrl+T` broadcast, `Ctrl+Q` quit | |
| server tab | `F5` start, `F6` stop, `F7` restart, `F8` `/reload`, `F9` force-kill (asks first) | |
| | `Enter` send, `Tab` complete (companion mod), `↑/↓` history | |
| | `Ctrl+F`/`F3` search (`Enter` next, `↑/↓` prev/next, `Esc` back) | |
| | `F4` cycle server.properties / mods / plugins, `Ctrl+E` crash report | |
| | `PgUp/PgDn` scroll, `Ctrl+End` follow, `Ctrl+Home` top, `Shift+←/→` sideways | |
| properties | arrows move, `Enter` edit/toggle (numbers: `↑/↓` then `Enter`), `r` reload, `s` save | |
| mods/plugins | `↑/↓`, `Space` toggle, `r` reload | |
| playit tab | `F5` start, `F6` stop, `F7` restart, `F8` status, `F9` attach, `F10` detach | |

`Ctrl+Q` stops every server gracefully first; press it again to force-kill.
SIGTERM/SIGINT/SIGHUP (including a vanished terminal) do the same on Unix;
Windows uses its Ctrl+C console handler.

## Layout

```
src/core/   process (pty, sessions, killpg), config, properties, mods, crash,
            playit, companion client, resources, tmux, notify  -- no UI code
src/tui/    app (state/events), ui (drawing), pane, modal, input, log, ansi
src/gui/    app (window/tabs/dialogs), panel (one server's tab), dialogs, log view
src/ansi.rs toolkit-neutral ANSI parser shared by the TUI and the GUI
src/cli.rs  REPL: parsing, handlers, completion (rustyline)
src/net.rs  WebSocket server (tungstenite), one thread per connection
tests/      real-subprocess tests: process manager, companion socket, TUI, CLI, net
```

## Differences from the Python version (deliberate)

- A config file that exists but doesn't parse is an **error**, never overwritten with defaults.
- Terminal vanishing (SSH drop, closed window) shuts servers down gracefully; input is read on its own thread so a hung-up terminal can't wedge the app.
- Force-kill confirmation defaults to **Cancel**.
- Editing a server in *Manage servers* keeps `ready_pattern` and unknown keys, and rejects renaming onto an existing name.
- Resource sampling (CPU/RAM) runs on a worker thread. Kill takes out the whole session via `killpg` plus any descendants that left it.
- A server removed from the config while running stays supervised (so quit still stops it); a running server kept under the same name isn't orphaned by editing the list.
- Tab labels show a status dot and use the server's configured colour.
- `ready_pattern` uses Rust `regex` syntax (no look-around).

CLI specifics: a bare `kill`/`start`/empty line prints the help (as the original does);
EOF on a non-terminal stdin stops the servers and exits; Unix SIGTERM/SIGHUP and
Ctrl+C stop gracefully, while a second Ctrl+C while stopping force-kills. Windows
uses Ctrl+C for the same graceful/force-kill sequence.

Net specifics: closing it stops every managed server gracefully (like Ctrl+Q in the TUI);
wrong token closes with code 4001; requests run on their own threads so a slow `stop`
doesn't stall other clients.

## Not done yet

Native Windows runtime testing of all frontends (including ConHost vs Windows Terminal)
and the optional ConPTY path; log soft-wrap in the terminal UI.
