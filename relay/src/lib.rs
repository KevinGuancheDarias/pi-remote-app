//! PiTether relay: a WebSocket router with auth and nothing else.
//!
//! Two connection classes:
//! - **Bridge** (Pi extension): Ed25519 challenge-response against the
//!   allowlist in the data dir; occupies the single bridge slot of a room.
//! - **Client** (PWA / mobile): user/password login issuing a device-bound
//!   bearer token; new devices auto-enroll (single owner).
//!
//! Routed `msg` frames carry an opaque `ct` payload the relay never parses
//! (plaintext JSON in v1, sealed box in v2). Rate limiting applies to login
//! attempts only. Auth events go to an append-only JSONL audit log without
//! message bodies.

pub mod conn;
pub mod ratelimit;
pub mod store;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::Message;
use tokio::sync::{Mutex, mpsc};

use pitether_protocol::MAX_FRAME_BYTES;
use store::Store;

pub use ratelimit::LoginRateLimiter;

/// Relay configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Bind address for the WebSocket server.
    pub bind: SocketAddr,
    /// Data dir holding users.json, devices.json, bridges.json, audit.jsonl.
    pub data_dir: PathBuf,
    /// Room clients join (the bridge may declare its own room in `hello`;
    /// clients always use this one).
    pub default_room: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0:3075".parse().unwrap(),
            data_dir: PathBuf::from("~/.local/share/pitether"),
            default_room: "default".to_string(),
        }
    }
}

/// One live connection slot (outbound queue for the connection's writer).
#[derive(Clone)]
pub struct Slot {
    pub tx: mpsc::Sender<Message>,
}

struct RoomState {
    /// The single bridge slot (one bridge session per room).
    bridge: Option<(String, Slot)>,
    /// X25519 pubkey offered by the live bridge (for E2EE vouching).
    bridge_x25519: Option<String>,
    /// Authenticated client connections: client_id -> (user, slot).
    clients: HashMap<String, (String, Slot)>,
}

impl RoomState {
    fn new() -> Self {
        Self {
            bridge: None,
            bridge_x25519: None,
            clients: HashMap::new(),
        }
    }
}

/// Shared relay state.
pub struct Relay {
    pub config: Config,
    pub store: Store,
    rooms: Mutex<HashMap<String, RoomState>>,
    limiter: Mutex<LoginRateLimiter>,
}

impl Relay {
    pub fn new(config: Config) -> std::io::Result<Self> {
        let data_dir = expand_tilde(&config.data_dir);
        let store = Store::open(data_dir)?;
        Ok(Self {
            config,
            store,
            rooms: Mutex::new(HashMap::new()),
            limiter: Mutex::new(LoginRateLimiter::default()),
        })
    }

    /// Run the relay until the process is killed.
    pub async fn serve(self) -> anyhow::Result<()> {
        let bind = self.config.bind;
        let app = router(Arc::new(self)).into_make_service_with_connect_info::<SocketAddr>();
        let listener = tokio::net::TcpListener::bind(bind).await?;
        tracing::info!("PiTether relay listening on {}", listener.local_addr()?);
        axum::serve(listener, app).await?;
        Ok(())
    }

    pub async fn room_has_bridge(&self, room: &str) -> bool {
        let rooms = self.rooms.lock().await;
        rooms.get(room).map(|r| r.bridge.is_some()).unwrap_or(false)
    }

    pub async fn client_count(&self, room: &str) -> usize {
        let rooms = self.rooms.lock().await;
        rooms.get(room).map(|r| r.clients.len()).unwrap_or(0)
    }

    pub async fn register_bridge(
        &self,
        room: &str,
        conn_id: String,
        slot: Slot,
        x25519: Option<String>,
    ) -> Result<(), String> {
        let mut rooms = self.rooms.lock().await;
        let state = rooms.entry(room.to_string()).or_insert_with(RoomState::new);
        if state.bridge.is_some() {
            return Err("room_already_open".to_string());
        }
        state.bridge = Some((conn_id, slot));
        state.bridge_x25519 = x25519;
        Ok(())
    }

    pub async fn unregister_bridge(&self, room: &str, conn_id: &str) {
        let mut rooms = self.rooms.lock().await;
        if let Some(state) = rooms.get_mut(room)
            && state
                .bridge
                .as_ref()
                .map(|(id, _)| id == conn_id)
                .unwrap_or(false)
        {
            state.bridge = None;
            state.bridge_x25519 = None;
        }
    }

    pub async fn register_client(&self, room: &str, client_id: String, user: String, slot: Slot) {
        let mut rooms = self.rooms.lock().await;
        rooms
            .entry(room.to_string())
            .or_insert_with(RoomState::new)
            .clients
            .insert(client_id, (user, slot));
    }

    pub async fn unregister_client(&self, room: &str, client_id: &str) {
        let mut rooms = self.rooms.lock().await;
        if let Some(state) = rooms.get_mut(room) {
            state.clients.remove(client_id);
        }
    }

    /// Deliver a frame to a client slot by id.
    pub async fn send_to_client(&self, room: &str, client_id: &str, msg: Message) -> bool {
        let rooms = self.rooms.lock().await;
        match rooms.get(room).and_then(|r| r.clients.get(client_id)) {
            Some((_, slot)) => slot.tx.send(msg).await.is_ok(),
            None => false,
        }
    }

    /// Deliver a frame to the bridge slot.
    pub async fn send_to_bridge(&self, room: &str, msg: Message) -> bool {
        let rooms = self.rooms.lock().await;
        match rooms.get(room).and_then(|r| r.bridge.as_ref()) {
            Some((_, slot)) => slot.tx.send(msg).await.is_ok(),
            None => false,
        }
    }

    /// Broadcast a frame to all clients in the room.
    pub async fn broadcast_to_clients(&self, room: &str, msg: Message) {
        let rooms = self.rooms.lock().await;
        if let Some(state) = rooms.get(room) {
            for (_, slot) in state.clients.values() {
                let _ = slot.tx.try_send(msg.clone());
            }
        }
    }

    /// Ids of clients currently authenticated in `room`.
    pub async fn existing_clients(&self, room: &str) -> Vec<String> {
        let rooms = self.rooms.lock().await;
        rooms
            .get(room)
            .map(|r| r.clients.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Bridge X25519 key offered by the live bridge in `room`.
    pub async fn live_bridge_x25519(&self, room: &str) -> Option<String> {
        let rooms = self.rooms.lock().await;
        rooms.get(room).and_then(|r| r.bridge_x25519.clone())
    }

    /// Rate-limiter access for the connection handler.
    pub(crate) async fn limiter(&self) -> tokio::sync::MutexGuard<'_, LoginRateLimiter> {
        self.limiter.lock().await
    }

    pub fn max_message_size() -> usize {
        MAX_FRAME_BYTES
    }
}

fn expand_tilde(path: &std::path::Path) -> PathBuf {
    if path.starts_with("~")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(path.strip_prefix("~").unwrap());
    }
    path.to_path_buf()
}

/// Build the axum router (exposed for tests).
pub fn router(relay: Arc<Relay>) -> axum::Router {
    use axum::routing::get;
    axum::Router::new()
        .route("/ws", get(conn::ws_handler))
        .with_state(relay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn registry_basics() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir.path().to_path_buf(),
            default_room: "default".into(),
        })
        .unwrap();
        let relay = Arc::new(relay);
        let (tx, _rx) = mpsc::channel(4);
        relay
            .register_bridge("default", "b1".into(), Slot { tx }, Some("xk".into()))
            .await
            .unwrap();
        assert!(relay.room_has_bridge("default").await);
        // second bridge collides
        let (tx2, _rx2) = mpsc::channel(4);
        assert!(
            relay
                .register_bridge("default", "b2".into(), Slot { tx: tx2 }, None)
                .await
                .is_err()
        );
        assert_eq!(
            relay.live_bridge_x25519("default").await.as_deref(),
            Some("xk")
        );
        relay.unregister_bridge("default", "b1").await;
        assert!(!relay.room_has_bridge("default").await);
    }
}
