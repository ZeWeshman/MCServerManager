//! Shared application backend: the single owner of server processes and
//! per-server companion connections. Frontends keep presentation state,
//! while this object owns the state and services they all observe.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use super::util::lock;

use super::{
    CompanionClient, CompletionBroker, CoreEvent, HorizonClient, PlayitManager, ServerManager,
    ServerSpec,
};

/// Shared, UI-independent application services. Clone the `Arc<Backend>`
/// when multiple frontends in one process need to control the same servers.
pub struct Backend {
    pub manager: ServerManager,
    pub playit: PlayitManager,
    companions: Mutex<HashMap<String, Arc<CompanionClient>>>,
    horizons: Mutex<HashMap<String, HorizonClient>>,
    event_tx: Sender<CoreEvent>,
    broker: CompletionBroker,
    event_subscribers: Arc<Mutex<Vec<Sender<CoreEvent>>>>,
}

impl Backend {
    /// Create a backend and its event stream. Companion clients are started
    /// once here, rather than independently by every attached frontend.
    pub fn create(specs: Vec<ServerSpec>) -> (Arc<Self>, Receiver<CoreEvent>) {
        let (tx, core_rx) = channel::<CoreEvent>();
        let (first_tx, first_rx) = channel();
        let event_subscribers = Arc::new(Mutex::new(vec![first_tx]));
        let dispatcher_subscribers = event_subscribers.clone();
        thread::Builder::new()
            .name("backend-events".into())
            .spawn(move || {
                for event in core_rx {
                    lock(&dispatcher_subscribers)
                        .retain(|subscriber| subscriber.send(event.clone()).is_ok());
                }
            })
            .expect("failed to start backend event dispatcher");

        let backend = Arc::new(Self::new(specs, tx, event_subscribers));
        (backend, first_rx)
    }

    fn new(
        specs: Vec<ServerSpec>,
        tx: Sender<CoreEvent>,
        event_subscribers: Arc<Mutex<Vec<Sender<CoreEvent>>>>,
    ) -> Self {
        let manager = ServerManager::new(tx.clone());
        manager.load(specs.clone());
        manager.start_resource_poller(std::time::Duration::from_secs(2));

        let mut companions = HashMap::new();
        let mut horizons = HashMap::new();
        for spec in &specs {
            let cwd = PathBuf::from(&spec.cwd);
            if super::horizon::is_horizon_spec(spec) {
                let horizon = HorizonClient::discover(&spec.name, cwd)
                    .expect("watcher construction is infallible");
                horizon.start(tx.clone());
                horizons.insert(spec.name.clone(), horizon);
            } else {
                let companion = CompanionClient::new(&spec.name, cwd, tx.clone());
                companion.start();
                companions.insert(spec.name.clone(), Arc::new(companion));
            }
        }

        Self {
            manager,
            playit: PlayitManager::new(tx.clone()),
            companions: Mutex::new(companions),
            horizons: Mutex::new(horizons),
            event_tx: tx,
            broker: CompletionBroker::new(),
            event_subscribers,
        }
    }

    /// Subscribe to a private copy of backend events. Each frontend gets its
    /// own receiver, so reading events in one UI cannot consume another UI's.
    pub fn subscribe_events(&self) -> Receiver<CoreEvent> {
        let (tx, rx) = channel();
        lock(&self.event_subscribers).push(tx);
        rx
    }

    /// Replace the configured server set at runtime. Existing process
    /// supervision is delegated to ServerManager::load; companion workers
    /// are restarted against the new configured directories.
    pub fn replace_servers(&self, specs: Vec<ServerSpec>) {
        self.manager.load(specs.clone());
        let mut horizons = lock(&self.horizons);
        for client in horizons.values() {
            client.stop();
        }
        horizons.clear();
        let mut companions = lock(&self.companions);
        for client in companions.values() {
            client.stop();
        }
        companions.clear();
        for spec in specs {
            // ServerManager deliberately keeps the old spec for a server
            // that is still running; keep its companion pointed at that
            // process's directory until the next config reload after stop.
            let runtime_spec = self.manager.spec(&spec.name).unwrap_or(spec);
            let cwd = PathBuf::from(&runtime_spec.cwd);
            if super::horizon::is_horizon_spec(&runtime_spec) {
                let horizon = HorizonClient::discover(&runtime_spec.name, cwd)
                    .expect("watcher construction is infallible");
                horizon.start(self.event_tx.clone());
                horizons.insert(runtime_spec.name, horizon);
            } else {
                let companion =
                    CompanionClient::new(&runtime_spec.name, cwd, self.event_tx.clone());
                companion.start();
                companions.insert(runtime_spec.name, Arc::new(companion));
            }
        }
    }

    /// Resolve a completion response emitted by one of the companion clients.
    pub fn resolve_completions(&self, request_id: u64, suggestions: Vec<String>) {
        self.broker.resolve(request_id, suggestions);
    }

    /// Request command completions, returning an empty list when the
    /// companion is disconnected or does not answer before the timeout.
    pub fn complete(&self, server: &str, text: &str, timeout: std::time::Duration) -> Vec<String> {
        let client = lock(&self.companions).get(server).cloned();
        client
            .filter(|client| client.connected())
            .map(|client| self.broker.complete(&client, text, timeout))
            .unwrap_or_default()
    }

    /// Stop companion workers. Server process shutdown remains an explicit
    /// decision for the application host.
    pub fn shutdown(&self) {
        self.manager.stop_resource_poller();
        for client in lock(&self.horizons).values() {
            client.stop();
        }
        for client in lock(&self.companions).values() {
            client.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn event_subscribers_each_receive_the_same_event() {
        let (backend, first) = Backend::create(Vec::new());
        let second = backend.subscribe_events();

        backend.manager.start("missing-server");

        for events in [&first, &second] {
            assert!(matches!(
                events.recv_timeout(Duration::from_secs(1)),
                Ok(CoreEvent::Log { server, .. }) if server == "missing-server"
            ));
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // The resource poller owns a ServerManager clone, so explicitly
        // signal it to exit when the last backend owner disappears.
        self.shutdown();
    }
}
