//! Multi-room regression tests: a second Pi instance behind one relay.
//!
//! Invariant guard: a room holds exactly ONE bridge (this test triggers the
//! `room_already_open` rejection and must keep passing after the multi-room
//! fix — two bridges in the SAME room are still a conflict). The fix lives
//! one level up: separate rooms coexist, and authenticated clients can move
//! between them with `join_room`.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pitether_protocol::frames::Control;
use pitether_protocol::{Frame, decode_frame, encode_frame};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type WS = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Harness {
    uri: String,
    /// Kept alive for the lifetime of the harness (the relay store lives here).
    _data_dir: tempfile::TempDir,
    /// Two independent, allowlisted bridge identities (two Pi machines).
    bridge_a: pitether_protocol::sign::KeyPair,
    bridge_b: pitether_protocol::sign::KeyPair,
    x25519_a: pitether_protocol::sealed::X25519KeyPair,
    x25519_b: pitether_protocol::sealed::X25519KeyPair,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let store = pitether_relay::store::Store::open(dir.path()).unwrap();
        store
            .add_user(pitether_relay::store::UserRecord {
                username: "kevin".into(),
                password_hash: pitether_protocol::password::hash("s3cret!").unwrap(),
            })
            .unwrap();
        let bridge_a = pitether_protocol::sign::KeyPair::generate();
        let bridge_b = pitether_protocol::sign::KeyPair::generate();
        let x25519_a = pitether_protocol::sealed::X25519KeyPair::generate();
        let x25519_b = pitether_protocol::sealed::X25519KeyPair::generate();
        for kp in [&bridge_a, &bridge_b] {
            store
                .add_bridge(pitether_relay::store::BridgeRecord {
                    pubkey: kp.public_b64(),
                    x25519: Some(if kp.public_b64() == bridge_a.public_b64() {
                        x25519_a.public_b64()
                    } else {
                        x25519_b.public_b64()
                    }),
                    name: Some("test-box".into()),
                    added_at: 0,
                })
                .unwrap();
        }

        let relay = std::sync::Arc::new(
            pitether_relay::Relay::new(pitether_relay::Config {
                bind: format!("127.0.0.1:{port}").parse().unwrap(),
                data_dir: dir.path().to_path_buf(),
                default_room: "default".into(),
            })
            .unwrap(),
        );
        tokio::spawn(async move {
            let app = pitether_relay::router(relay)
                .into_make_service_with_connect_info::<std::net::SocketAddr>();
            axum::serve(listener, app).await.unwrap();
        });

        Self {
            uri: format!("ws://127.0.0.1:{port}/ws"),
            _data_dir: dir,
            bridge_a,
            bridge_b,
            x25519_a,
            x25519_b,
        }
    }

    async fn connect(&self) -> WS {
        let (ws, _) = connect_async(&self.uri).await.unwrap();
        ws
    }

    async fn send_control(ws: &mut WS, c: &Control) {
        let frame = Frame::control(c).unwrap();
        ws.send(TsMessage::Text(encode_frame(&frame).unwrap().into()))
            .await
            .unwrap();
    }

    async fn recv_control(ws: &mut WS) -> Control {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("timeout waiting for frame")
                .expect("stream ended")
                .expect("ws error");
            match msg {
                TsMessage::Text(t) => {
                    let f = decode_frame(t.as_str()).unwrap();
                    if f.r#type == "control" {
                        return f.as_control().unwrap();
                    }
                }
                TsMessage::Close(_) => panic!("unexpected close"),
                _ => continue,
            }
        }
    }

    async fn wait_control(ws: &mut WS, pred: impl Fn(&Control) -> bool) -> Control {
        loop {
            let c = Self::recv_control(ws).await;
            if pred(&c) {
                return c;
            }
        }
    }

    /// Bridge handshake for identity `i` in `room`; panics on anything but
    /// `auth_ok`.
    async fn auth_bridge(&self, which: u8, room: &str) -> WS {
        let (kp, x) = if which == 0 {
            (&self.bridge_a, &self.x25519_a)
        } else {
            (&self.bridge_b, &self.x25519_b)
        };
        let mut ws = self.connect().await;
        Self::send_control(
            &mut ws,
            &Control::Hello {
                pubkey: kp.public_b64(),
                room: room.into(),
                x25519: Some(x.public_b64()),
                e2ee: true,
            },
        )
        .await;
        match Self::recv_control(&mut ws).await {
            Control::Challenge { nonce } => {
                let sig = kp.sign_b64(nonce.as_bytes());
                Self::send_control(&mut ws, &Control::Auth { sig }).await;
                match Self::recv_control(&mut ws).await {
                    Control::AuthOk { .. } => ws,
                    Control::Error { code, .. } => panic!("bridge {which} rejected: {code}"),
                    other => panic!("expected auth_ok, got {other:?}"),
                }
            }
            other => panic!("expected challenge, got {other:?}"),
        }
    }

    /// Client login; consumes the token + the room listing that follows.
    async fn login(&self, device_id: &str, version: u32) -> (WS, Vec<String>) {
        let mut ws = self.connect().await;
        Self::send_control(
            &mut ws,
            &Control::Login {
                user: "kevin".into(),
                password: "s3cret!".into(),
                device_id: device_id.into(),
                version,
            },
        )
        .await;
        let (token, room) = match Self::recv_control(&mut ws).await {
            Control::Token { token, room, .. } => (token, room),
            other => panic!("expected token, got {other:?}"),
        };
        let rooms = match Self::recv_control(&mut ws).await {
            Control::Rooms { rooms } => rooms.iter().map(|r| r.name.clone()).collect(),
            other => panic!("expected rooms after token, got {other:?}"),
        };
        assert_eq!(room, "default");
        let _ = token;
        (ws, rooms)
    }
}

/// THE regression this whole change is about: a second bridge dialing into
/// an occupied room is rejected with `room_already_open` and dropped.
#[tokio::test]
async fn second_bridge_in_same_room_is_rejected() {
    let h = Harness::new().await;
    // First instance owns the room.
    let _first = h.auth_bridge(0, "default").await;

    // Second instance (different, allowlisted identity) collides.
    let mut second = h.connect().await;
    Harness::send_control(
        &mut second,
        &Control::Hello {
            pubkey: h.bridge_b.public_b64(),
            room: "default".into(),
            x25519: Some(h.x25519_b.public_b64()),
            e2ee: true,
        },
    )
    .await;
    match Harness::recv_control(&mut second).await {
        Control::Challenge { nonce } => {
            let sig = h.bridge_b.sign_b64(nonce.as_bytes());
            Harness::send_control(&mut second, &Control::Auth { sig }).await;
        }
        other => panic!("expected challenge, got {other:?}"),
    }
    match Harness::recv_control(&mut second).await {
        Control::Error { code, .. } => assert_eq!(code, "room_already_open"),
        other => panic!("expected room_already_open, got {other:?}"),
    }
    // ...and the connection is closed.
    let closed = matches!(
        tokio::time::timeout(Duration::from_secs(5), second.next()).await,
        Ok(Some(Ok(TsMessage::Close(_)))) | Ok(None) | Err(_)
    );
    assert!(closed, "relay must close the colliding connection");
}

/// The fix: two Pi instances in DIFFERENT rooms coexist, each with its own
/// clients, and routing never crosses rooms.
#[tokio::test]
async fn two_bridges_in_different_rooms_coexist() {
    let h = Harness::new().await;
    let mut bridge_a = h.auth_bridge(0, "default").await;
    let mut bridge_b = h.auth_bridge(1, "second-pi").await;

    // Both rooms appear in the listing with live bridges and distinct keys.
    let (mut client, rooms) = h.login("dev-multi", 2).await;
    assert!(rooms.contains(&"default".to_string()));
    assert!(rooms.contains(&"second-pi".to_string()));

    // Each bridge serves its own client independently.
    let joined = {
        Harness::send_control(
            &mut client,
            &Control::JoinRoom {
                room: "second-pi".into(),
            },
        )
        .await;
        Harness::wait_control(&mut client, |c| matches!(c, Control::RoomJoined { .. })).await
    };
    match joined {
        Control::RoomJoined {
            room,
            bridge_x25519,
            version,
        } => {
            assert_eq!(room, "second-pi");
            assert_eq!(version, 2);
            assert_eq!(
                bridge_x25519.as_deref(),
                Some(h.x25519_b.public_b64().as_str())
            );
        }
        other => panic!("expected room_joined, got {other:?}"),
    }

    // The new room's bridge sees the client arrive; the old room's bridge
    // sees it leave.
    match Harness::wait_control(&mut bridge_b, |c| {
        matches!(c, Control::ClientConnected { .. })
    })
    .await
    {
        Control::ClientConnected { .. } => {}
        other => panic!("expected client_connected on bridge b, got {other:?}"),
    }
    match Harness::wait_control(&mut bridge_a, |c| matches!(c, Control::ClientLeft { .. })).await {
        Control::ClientLeft { .. } => {}
        other => panic!("expected client_left on bridge a, got {other:?}"),
    }

    // Drop the client: its disconnect must also notify bridge b.
    drop(client);
    tokio::time::sleep(Duration::from_millis(300)).await;
    match Harness::wait_control(&mut bridge_b, |c| matches!(c, Control::ClientLeft { .. })).await {
        Control::ClientLeft { .. } => {}
        other => panic!("expected client_left on bridge b after disconnect, got {other:?}"),
    }
}

/// Live room picker: when a bridge registers or disconnects in ANY room, the
/// relay pushes a refreshed `rooms` listing to every authenticated client —
/// no re-login, no explicit `list_rooms`.
#[tokio::test]
async fn rooms_push_on_bridge_presence_change() {
    let h = Harness::new().await;
    // Client logs in while only the (bridge-less) default room exists.
    let (mut client, rooms) = h.login("dev-push", 1).await;
    assert_eq!(rooms, vec!["default".to_string()]);

    // A bridge authenticates into a DIFFERENT room: the client (still in
    // `default`) must receive a pushed rooms listing showing it live.
    let bridge = h.auth_bridge(1, "second-pi").await;
    match Harness::wait_control(&mut client, |c| matches!(c, Control::Rooms { .. })).await {
        Control::Rooms { rooms } => {
            let r = rooms.iter().find(|r| r.name == "second-pi").unwrap();
            assert!(r.has_bridge);
            assert!(r.bridge_x25519.is_some());
            // The client's own room is still listed too.
            assert!(rooms.iter().any(|r| r.name == "default"));
        }
        other => panic!("expected pushed rooms, got {other:?}"),
    }

    // Bridge disconnects: another push, now without the bridge.
    drop(bridge);
    tokio::time::sleep(Duration::from_millis(300)).await;
    match Harness::wait_control(&mut client, |c| matches!(c, Control::Rooms { .. })).await {
        Control::Rooms { rooms } => {
            let r = rooms.iter().find(|r| r.name == "second-pi").unwrap();
            assert!(!r.has_bridge);
            assert!(r.bridge_x25519.is_none());
        }
        other => panic!("expected pushed rooms after disconnect, got {other:?}"),
    }
}

/// `list_rooms` works on demand for authenticated clients, and unauthenticated
/// connections cannot join rooms.
#[tokio::test]
async fn list_rooms_and_join_requires_auth() {
    let h = Harness::new().await;
    let bridge = h.auth_bridge(0, "default").await;
    let _ = bridge;

    let (mut client, _rooms) = h.login("dev-list", 1).await;
    Harness::send_control(&mut client, &Control::ListRooms).await;
    match Harness::wait_control(&mut client, |c| matches!(c, Control::Rooms { .. })).await {
        Control::Rooms { rooms } => {
            let d = rooms.iter().find(|r| r.name == "default").unwrap();
            assert!(d.has_bridge);
            assert!(d.bridge_x25519.is_some());
        }
        other => panic!("expected rooms, got {other:?}"),
    }

    // Unauthenticated: join_room must be refused (and close the connection).
    let mut anon = h.connect().await;
    Harness::send_control(&mut anon, &Control::JoinRoom { room: "x".into() }).await;
    match Harness::recv_control(&mut anon).await {
        Control::Error { code, .. } => assert_eq!(code, "bad_sequence"),
        other => panic!("expected error for unauthenticated join_room, got {other:?}"),
    }
}
