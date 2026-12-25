//! Everything the core wants to tell a front-end about, as plain data.

use super::resources::Usage;

#[derive(Debug, Clone)]
pub enum CoreEvent {
    /// One line of a server's console output (or a `[bracketed]` manager note).
    Log {
        server: String,
        line: String,
    },
    /// Something about a server's status changed (started, ready, exited...).
    Status {
        server: String,
    },
    /// A server exited unexpectedly.
    Crash {
        server: String,
        code: i32,
    },
    /// One line of output from the `playit` tunnel CLI.
    PlayitLog(String),
    CompanionConnected {
        server: String,
    },
    CompanionDisconnected {
        server: String,
    },
    Tick {
        server: String,
        mspt: f64,
        tps: f64,
    },
    Players {
        server: String,
        online: Vec<String>,
        count: i64,
        max: i64,
    },
    /// Answer to a `CompanionClient::request_completions` call. Empty means
    /// "no suggestions" (also what you get if the connection drops first).
    Completions {
        server: String,
        request_id: u64,
        suggestions: Vec<String>,
    },
    /// The persisted server configuration changed on the shared backend.
    ConfigChanged,
    /// Periodic CPU/RAM sample for a running server.
    Resources {
        server: String,
        usage: Option<Usage>,
    },
}
