# Companion socket protocol

The companion opens a TCP socket bound to `127.0.0.1` only (never reachable off
the local machine) on an OS-assigned port, and writes that port number as
plain text to `.mcmanager-companion-port` in the server's own working
directory - the same directory MCServerManager already knows as each
server's `cwd`. If the file doesn't exist, the mod either isn't installed
or hasn't started the socket yet; the manager should treat that as "no
extra data available" and fall back to what it does today.

Messages are newline-delimited JSON objects, one per line, in both
directions.

## On connect

The companion sends this immediately, unprompted, so the client can confirm
it's actually talking to a companion implementation:

```json
{"type": "hello", "mod_id": "mcmanagercompanion", "mod_version": "0.2.0"}
```

## Pushed by the companion (no request needed)

Mod adapters may send this once per tick, only while at least one client is connected:

```json
{"type": "tick", "mspt": 12.34, "tps": 20.0}
```

Mod and plugin adapters send this once a second and whenever the online player set changes:

```json
{"type": "players", "online": ["Melvin", "Friend2"], "count": 2, "max": 10}
```

## Requested by the client

Command autocomplete (where supported by the platform) - correlated by `id` (client picks any string, e.g.
a short random token per request):

```json
{"type": "complete_request", "id": "abc123", "text": "/gamemod"}
```

```json
{"type": "complete_response", "id": "abc123", "suggestions": ["/gamemode "]}
```

`suggestions` are full replacement strings for the client's input field
(Brigadier's `Suggestion.apply()` applied to `text`), not just the
completed word - so the client can just replace its input value outright
rather than doing its own range math.

## Platform capabilities

The mod-loader adapter reports tick metrics, players and command suggestions. The Bukkit-compatible and Velocity plugin adapters report players and command suggestions, but do not send tick metrics. Clients must treat message types independently; absence of a `tick` message does not mean the companion is disconnected.

## Notes for the manager client

- Reconnect-on-failure: the socket may not exist yet when a server starts
  (there's a startup window before the mod's socket is listening), and it
  disappears when the server stops. Poll for the port file's existence
  after `start()`, connect once found, and drop back to polling on
  disconnect.
- One connection per server is enough; the mod doesn't limit connections,
  but there's no reason to open more than one.
- Malformed/unrecognized `type` values should be ignored, not treated as
  errors - this leaves room to add new message types later without
  breaking older clients or mod versions against each other.
