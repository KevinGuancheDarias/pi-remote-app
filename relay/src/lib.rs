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

use pitether_protocol::frames::Control;
use pitether_protocol::{Frame, TRANSPORT_MAX_MESSAGE_BYTES, encode_frame};
use store::Store;

pub use ratelimit::LoginRateLimiter;

/// Relay configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Bind address for the WebSocket server.
    pub bind: SocketAddr,
    /// Data dir holding users.json, devices.json, bridges.json, audit.jsonl.
    pub data_dir: PathBuf,
    /// Room clients join first. Bridges may declare their own room in
    /// `hello`; authenticated clients can move between rooms with
    /// `join_room` (each room is an independent bridge+clients session —
    /// no mesh, no cross-room routing).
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
    /// Unix seconds when the live bridge connected (recency for the room
    /// listing while a bridge is up).
    bridge_connected_at: Option<i64>,
    /// Unix seconds when the last bridge disconnected (recency for the
    /// room listing while the room is offline).
    last_offline_at: Option<i64>,
    /// Authenticated client connections: client_id -> (user, slot).
    clients: HashMap<String, (String, Slot)>,
}

impl RoomState {
    fn new() -> Self {
        Self {
            bridge: None,
            bridge_x25519: None,
            bridge_connected_at: None,
            last_offline_at: None,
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
        state.bridge_connected_at = Some(chrono::Utc::now().timestamp());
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
            state.bridge_connected_at = None;
            state.last_offline_at = Some(chrono::Utc::now().timestamp());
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
    ///
    /// The slot's sender is cloned out of the registry lock BEFORE the
    /// (potentially blocking) channel send: the send parks once that
    /// peer's bounded out channel is full (it stopped reading), and
    /// awaiting it under the global lock would freeze every registry
    /// operation for every room — a stalled peer would deadlock the
    /// whole relay.
    pub async fn send_to_client(&self, room: &str, client_id: &str, msg: Message) -> bool {
        let tx = {
            let rooms = self.rooms.lock().await;
            rooms
                .get(room)
                .and_then(|r| r.clients.get(client_id))
                .map(|(_, slot)| slot.tx.clone())
        };
        match tx {
            Some(tx) => tx.send(msg).await.is_ok(),
            None => false,
        }
    }

    /// Deliver a frame to the bridge slot. Same lock-then-clone-then-send
    /// shape as [`Self::send_to_client`] — see its comment for why the
    /// send must not run under the registry lock.
    pub async fn send_to_bridge(&self, room: &str, msg: Message) -> bool {
        let tx = {
            let rooms = self.rooms.lock().await;
            rooms
                .get(room)
                .and_then(|r| r.bridge.as_ref())
                .map(|(_, slot)| slot.tx.clone())
        };
        match tx {
            Some(tx) => tx.send(msg).await.is_ok(),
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

    /// Build the room-listing frame (relay → client), sent after auth, on
    /// `list_rooms`, and on every bridge-presence change.
    pub async fn rooms_message(&self) -> Message {
        let frame = Frame::control(&Control::Rooms {
            rooms: self.list_rooms().await,
        })
        .expect("rooms frame serializes");
        Message::Text(encode_frame(&frame).expect("rooms frame encodes").into())
    }

    /// Push the refreshed room listing to every authenticated client, in
    /// every room: a bridge appearing or vanishing changes the picker
    /// everywhere, so fire-and-forget (like `broadcast_to_clients`).
    pub async fn broadcast_rooms(&self) {
        let msg = self.rooms_message().await;
        let rooms = self.rooms.lock().await;
        for state in rooms.values() {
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

    /// Move an authenticated client from one room to another: unregister
    /// from `from_room`, register in `to_room`. Returns nothing; callers
    /// notify the bridges themselves.
    pub async fn move_client(
        &self,
        from_room: &str,
        to_room: &str,
        client_id: &str,
        user: String,
        slot: Slot,
    ) {
        let mut rooms = self.rooms.lock().await;
        if let Some(state) = rooms.get_mut(from_room) {
            state.clients.remove(client_id);
        }
        rooms
            .entry(to_room.to_string())
            .or_insert_with(RoomState::new)
            .clients
            .insert(client_id.to_string(), (user, slot));
    }

    /// Listing of every known room: names, bridge presence, and the live
    /// bridge's X25519 key. The configured default room always appears
    /// (clients land there first, even before any bridge dials in).
    pub async fn list_rooms(&self) -> Vec<pitether_protocol::frames::RoomInfo> {
        let rooms = self.rooms.lock().await;
        let mut names: Vec<&String> = rooms.keys().collect();
        if !rooms.contains_key(&self.config.default_room) {
            names.push(&self.config.default_room);
        }
        names.sort();
        names
            .into_iter()
            .map(|name| {
                let state = rooms.get(name);
                let last_seen = state
                    .map(|s| {
                        let ts = if s.bridge.is_some() {
                            s.bridge_connected_at
                        } else {
                            s.last_offline_at
                        };
                        ts.unwrap_or(0).max(0) as u64
                    })
                    .unwrap_or(0);
                pitether_protocol::frames::RoomInfo {
                    name: name.clone(),
                    has_bridge: state.map(|s| s.bridge.is_some()).unwrap_or(false),
                    bridge_x25519: state.and_then(|s| s.bridge_x25519.clone()),
                    last_seen,
                }
            })
            .collect()
    }

    /// Rate-limiter access for the connection handler.
    pub(crate) async fn limiter(&self) -> tokio::sync::MutexGuard<'_, LoginRateLimiter> {
        self.limiter.lock().await
    }

    /// Tungstenite read ceiling: sits ABOVE `MAX_FRAME_BYTES` so oversized
    /// frames reach `decode_frame` and get a loud `bad_frame` error frame
    /// instead of dying silently at the WS read layer.
    pub fn transport_max_message_size() -> usize {
        TRANSPORT_MAX_MESSAGE_BYTES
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

    /// Regression: a peer that stopped reading fills its bounded out
    /// channel; the send to it must park WITHOUT holding the global
    /// registry lock, or every other room's operations freeze with it
    /// (the whole-relay deadlock seen in the field).
    #[tokio::test]
    async fn stalled_peer_does_not_block_registry() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        // Bridge slot whose receiver is held but never read: once the
        // bounded channel fills, sends to it block.
        let (tx, _rx) = mpsc::channel::<Message>(2);
        let filler = tx.clone();
        filler.try_send(Message::Text("a".into())).unwrap();
        filler.try_send(Message::Text("b".into())).unwrap();
        relay
            .register_bridge("default", "b1".into(), Slot { tx }, None)
            .await
            .unwrap();

        // Park a send to the stalled peer (it will block on the full
        // channel and never complete).
        let relay_for_send = relay.clone();
        let blocking = tokio::spawn(async move {
            relay_for_send
                .send_to_bridge("default", Message::Text("c".into()))
                .await
        });
        // Let the blocking task reach its send.
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // The registry must stay responsive while that send is parked.
        let relay_probe = relay.clone();
        let responsive = tokio::time::timeout(std::time::Duration::from_secs(2), async move {
            assert!(relay_probe.room_has_bridge("default").await);
            let (tx2, _rx2) = mpsc::channel::<Message>(4);
            relay_probe
                .register_client("default", "c1".into(), "u".into(), Slot { tx: tx2 })
                .await;
            assert_eq!(relay_probe.client_count("default").await, 1);
            assert!(!relay_probe.list_rooms().await.is_empty());
        })
        .await
        .is_ok();
        assert!(
            responsive,
            "registry blocked behind a stalled peer send (deadlock regression)"
        );
        blocking.abort();
    }

    #[tokio::test]
    async fn multiple_rooms_hold_independent_bridges() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        let slot = || Slot {
            // The receiver is intentionally leaked: sends must never fail
            // while the registry holds the slot.
            tx: {
                let (tx, rx) = mpsc::channel::<Message>(4);
                std::mem::forget(rx);
                tx
            },
        };
        relay
            .register_bridge("default", "b1".into(), slot(), Some("x1".into()))
            .await
            .unwrap();
        relay
            .register_bridge("home-pi/project-a", "b2".into(), slot(), Some("x2".into()))
            .await
            .unwrap();
        assert!(relay.room_has_bridge("default").await);
        assert!(relay.room_has_bridge("home-pi/project-a").await);

        let listing = relay.list_rooms().await;
        let names: Vec<&str> = listing.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["default", "home-pi/project-a"]);
        let a = listing.iter().find(|r| r.name == "default").unwrap();
        assert!(a.has_bridge);
        assert_eq!(a.bridge_x25519.as_deref(), Some("x1"));

        // Unregistering one bridge leaves the other room untouched.
        relay.unregister_bridge("default", "b1").await;
        assert!(!relay.room_has_bridge("default").await);
        assert!(relay.room_has_bridge("home-pi/project-a").await);
        let listing = relay.list_rooms().await;
        let a = listing.iter().find(|r| r.name == "default").unwrap();
        assert!(!a.has_bridge && a.bridge_x25519.is_none());
    }

    #[tokio::test]
    async fn client_move_between_rooms() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        let (tx, _rx) = mpsc::channel(4);
        relay
            .register_client(
                "default",
                "c1".into(),
                "kev".into(),
                Slot { tx: tx.clone() },
            )
            .await;
        assert_eq!(relay.client_count("default").await, 1);

        relay
            .move_client("default", "other", "c1", "kev".into(), Slot { tx })
            .await;
        assert_eq!(relay.client_count("default").await, 0);
        assert_eq!(relay.client_count("other").await, 1);

        // Routing only reaches the new room.
        assert!(
            relay
                .send_to_client("other", "c1", axum::extract::ws::Message::Text("x".into()))
                .await
        );
        assert!(
            !relay
                .send_to_client(
                    "default",
                    "c1",
                    axum::extract::ws::Message::Text("x".into())
                )
                .await
        );
    }

    #[tokio::test]
    async fn broadcast_rooms_reaches_clients_in_every_room() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        let (tx_a, rx_a) = mpsc::channel::<Message>(4);
        let (tx_b, rx_b) = mpsc::channel::<Message>(4);
        relay
            .register_client("default", "c1".into(), "kev".into(), Slot { tx: tx_a })
            .await;
        relay
            .register_client("other", "c2".into(), "kev".into(), Slot { tx: tx_b })
            .await;
        let (tx_bridge, _rx) = mpsc::channel(4);
        relay
            .register_bridge("default", "b1".into(), Slot { tx: tx_bridge }, None)
            .await
            .unwrap();

        relay.broadcast_rooms().await;

        for mut rx in [rx_a, rx_b] {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("broadcast did not reach client")
                .expect("channel closed");
            let Message::Text(text) = msg else {
                panic!("expected a text frame, got {msg:?}");
            };
            let frame = pitether_protocol::decode_frame(text.as_str()).unwrap();
            match frame.as_control().unwrap() {
                Control::Rooms { rooms } => {
                    let d = rooms.iter().find(|r| r.name == "default").unwrap();
                    assert!(d.has_bridge);
                    let o = rooms.iter().find(|r| r.name == "other").unwrap();
                    assert!(!o.has_bridge);
                }
                other => panic!("expected rooms, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn list_rooms_includes_empty_default_room() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        let listing = relay.list_rooms().await;
        assert_eq!(listing.len(), 1);
        assert_eq!(listing[0].name, "default");
        assert!(!listing[0].has_bridge);
        assert_eq!(listing[0].last_seen, 0, "a room that never had a bridge");
    }

    #[tokio::test]
    async fn rooms_carry_recency_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let relay = Arc::new(
            Relay::new(Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        let slot = || Slot {
            tx: {
                let (tx, rx) = mpsc::channel::<Message>(4);
                std::mem::forget(rx);
                tx
            },
        };

        // Before any bridge: 0.
        let before = chrono::Utc::now().timestamp() as u64;
        let listing = relay.list_rooms().await;
        assert_eq!(listing[0].last_seen, 0);

        // Register stamps the connect time as `last_seen` while live.
        relay
            .register_bridge("default", "b1".into(), slot(), None)
            .await
            .unwrap();
        let listing = relay.list_rooms().await;
        let d = listing.iter().find(|r| r.name == "default").unwrap();
        assert!(d.has_bridge);
        assert!(
            d.last_seen >= before && d.last_seen <= chrono::Utc::now().timestamp() as u64,
            "live room must report its connect time, got {}",
            d.last_seen
        );

        // Unregister (matching conn id) stamps the disconnect time and the
        // room keeps that recency while offline.
        relay.unregister_bridge("default", "b1").await;
        let listing = relay.list_rooms().await;
        let d = listing.iter().find(|r| r.name == "default").unwrap();
        assert!(!d.has_bridge);
        assert!(
            d.last_seen >= before && d.last_seen <= chrono::Utc::now().timestamp() as u64,
            "offline room must report its last disconnect time, got {}",
            d.last_seen
        );
        let offline_ts = d.last_seen;

        // A stale conn id must NOT clear the slot or re-stamp recency.
        relay.unregister_bridge("default", "imposter").await;
        let listing = relay.list_rooms().await;
        let d = listing.iter().find(|r| r.name == "default").unwrap();
        assert_eq!(d.last_seen, offline_ts);

        // A brand-new room that never had a bridge reports 0 even after
        // another room went offline.
        relay
            .register_client("never", "c1".into(), "kev".into(), slot())
            .await;
        let listing = relay.list_rooms().await;
        let n = listing.iter().find(|r| r.name == "never").unwrap();
        assert!(!n.has_bridge && n.last_seen == 0);
    }
}
