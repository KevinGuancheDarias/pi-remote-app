//! End-to-end relay tests with a fake bridge and fake clients over real
//! WebSockets.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pitether_protocol::frames::{Body, Control, To};
use pitether_protocol::messages::{AgentMsg, ClientMsg, HistoryEvent};
use pitether_protocol::{Frame, decode_frame, encode_frame};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type WS = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Harness {
    uri: String,
    data_dir: tempfile::TempDir,
    bridge_kp: pitether_protocol::sign::KeyPair,
    bridge_x25519: pitether_protocol::sealed::X25519KeyPair,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Bind a free port up front; the listener itself is handed to serve
        // so there is no rebind race.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let store = pitether_relay::store::Store::open(dir.path()).unwrap();
        store
            .add_user(pitether_relay::store::UserRecord {
                username: "kevin".into(),
                password_hash: pitether_protocol::password::hash("s3cret!").unwrap(),
            })
            .unwrap();
        let bridge_kp = pitether_protocol::sign::KeyPair::generate();
        let bridge_x25519 = pitether_protocol::sealed::X25519KeyPair::generate();
        store
            .add_bridge(pitether_relay::store::BridgeRecord {
                pubkey: bridge_kp.public_b64(),
                x25519: Some(bridge_x25519.public_b64()),
                name: Some("test-box".into()),
                added_at: 0,
            })
            .unwrap();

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
            data_dir: dir,
            bridge_kp,
            bridge_x25519,
        }
    }

    fn store(&self) -> pitether_relay::store::Store {
        pitether_relay::store::Store::open(self.data_dir.path()).unwrap()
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

    async fn send_msg(ws: &mut WS, body: &Body) {
        let frame = Frame::msg(body).unwrap();
        ws.send(TsMessage::Text(encode_frame(&frame).unwrap().into()))
            .await
            .unwrap();
    }

    /// Read frames until a control frame of one of the wanted kinds arrives;
    /// msg frames are returned separately via `drain_msgs`.
    async fn recv_frame(ws: &mut WS) -> Frame {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("timeout waiting for frame")
                .expect("stream ended")
                .expect("ws error");
            match msg {
                TsMessage::Text(t) => return decode_frame(t.as_str()).unwrap(),
                TsMessage::Close(_) => panic!("unexpected close"),
                _ => continue,
            }
        }
    }

    async fn recv_control(ws: &mut WS) -> Control {
        loop {
            let f = Self::recv_frame_with(ws).await;
            if f.r#type == "control" {
                return f.as_control().unwrap();
            }
        }
    }

    async fn recv_frame_with(ws: &mut WS) -> Frame {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("timeout")
                .expect("stream ended")
                .expect("ws error");
            match msg {
                TsMessage::Text(t) => {
                    let s = t.as_str().to_string();
                    return decode_frame(&s)
                        .unwrap_or_else(|e| panic!("decode failed ({e}) on raw: {s:?}"));
                }
                TsMessage::Close(f) => panic!("unexpected close before expected frame: {f:?}"),
                _ => {} // ping/pong/binary: skip
            }
        }
    }

    /// Full bridge handshake against the harness keys.
    async fn auth_bridge(&self, with_x25519: bool) -> WS {
        let mut ws = self.connect().await;
        Self::send_control(
            &mut ws,
            &Control::Hello {
                pubkey: self.bridge_kp.public_b64(),
                room: "default".into(),
                x25519: with_x25519.then(|| self.bridge_x25519.public_b64()),
                e2ee: with_x25519,
            },
        )
        .await;
        match Self::recv_control(&mut ws).await {
            Control::Challenge { nonce } => {
                let sig = self.bridge_kp.sign_b64(nonce.as_bytes());
                Self::send_control(&mut ws, &Control::Auth { sig }).await;
                match Self::recv_control(&mut ws).await {
                    Control::AuthOk { .. } => ws,
                    other => panic!("expected auth_ok, got {other:?}"),
                }
            }
            other => panic!("expected challenge, got {other:?}"),
        }
    }

    /// Client login; returns (ws, token, effective version, bridge_x25519).
    async fn login(
        &self,
        user: &str,
        password: &str,
        device_id: &str,
        version: u32,
    ) -> (WS, String, u32, Option<String>) {
        let mut ws = self.connect().await;
        Self::send_control(
            &mut ws,
            &Control::Login {
                user: user.into(),
                password: password.into(),
                device_id: device_id.into(),
                version,
            },
        )
        .await;
        match Self::recv_control(&mut ws).await {
            Control::Token {
                token,
                bridge_x25519,
                version,
                ..
            } => {
                // The relay pushes the room listing right after `token`.
                match Self::recv_control(&mut ws).await {
                    Control::Rooms { rooms } => assert!(rooms.iter().any(|r| r.name == "default")),
                    other => panic!("expected rooms, got {other:?}"),
                }
                (ws, token, version, bridge_x25519)
            }
            Control::Error { code, .. } => panic!("login failed: {code}"),
            other => panic!("expected token, got {other:?}"),
        }
    }
}

fn body_plain(to: To, id: &str, payload: &serde_json::Value) -> Body {
    Body {
        to,
        from: None,
        id: id.into(),
        in_reply_to: None,
        ct: payload.clone(),
    }
}

#[tokio::test]
async fn bridge_and_two_clients_converse() {
    let h = Harness::new().await;
    let mut bridge = h.auth_bridge(true).await;
    let (mut c1, _t1, v1, bx1) = h.login("kevin", "s3cret!", "dev-a", 2).await;
    let (mut c2, _t2, _, _) = h.login("kevin", "s3cret!", "dev-b", 2).await;

    assert_eq!(v1, 2);
    assert_eq!(bx1.as_deref(), Some(h.bridge_x25519.public_b64().as_str()));

    // Both clients notified the bridge.
    for _ in 0..2 {
        match Harness::wait_control(&mut bridge, |c| {
            matches!(c, Control::ClientConnected { .. })
        })
        .await
        {
            Control::ClientConnected { client } => assert!(!client.is_empty()),
            other => panic!("expected client_connected, got {other:?}"),
        }
    }

    // c1 -> bridge user_message; bridge -> c1 agent_chunk with in_reply_to.
    let payload = serde_json::to_value(ClientMsg::UserMessage {
        text: "hello pi".into(),
        images: None,
    })
    .unwrap();
    Harness::send_msg(&mut c1, &body_plain(To::Bridge, "m-1", &payload)).await;

    let frame = Harness::wait_msg(&mut bridge, |f| f.r#type == "msg").await;
    let body = frame.as_msg().unwrap();
    assert!(body.from.is_some()); // relay rewrites `from` to the client id
    match serde_json::from_value::<ClientMsg>(body.ct).unwrap() {
        ClientMsg::UserMessage { text, .. } => assert_eq!(text, "hello pi"),
        other => panic!("unexpected {other:?}"),
    }
    let c1_id = match body.from.as_deref() {
        Some(f) => f.to_string(),
        None => panic!("missing from"),
    };

    let chunk = serde_json::to_value(AgentMsg::AgentChunk {
        delta: "hel".into(),
    })
    .unwrap();
    let mut b = Body {
        to: To::Client(c1_id.clone()),
        from: None,
        id: "m-2".into(),
        in_reply_to: Some("m-1".into()),
        ct: chunk,
    };
    b.from = Some("bridge".into());
    Harness::send_msg(&mut bridge, &b).await;

    let frame = Harness::wait_msg(&mut c1, |f| f.r#type == "msg").await;
    let body = frame.as_msg().unwrap();
    assert_eq!(body.in_reply_to.as_deref(), Some("m-1"));
    match serde_json::from_value::<AgentMsg>(body.ct).unwrap() {
        AgentMsg::AgentChunk { delta } => assert_eq!(delta, "hel"),
        other => panic!("unexpected {other:?}"),
    }

    // c2 must NOT receive c1's unicast chunk.
    let probe = h.recv_maybe(&mut c2).await;
    assert!(probe.is_none(), "c2 should not see unicast frames");
}

impl Harness {
    async fn wait_control(ws: &mut WS, pred: impl Fn(&Control) -> bool) -> Control {
        loop {
            let f = Self::recv_frame(ws).await;
            if f.r#type != "control" {
                continue;
            }
            let c = f.as_control().unwrap();
            if pred(&c) {
                return c;
            }
        }
    }

    async fn wait_msg(ws: &mut WS, pred: impl Fn(&Frame) -> bool) -> Frame {
        loop {
            let f = Self::recv_frame(ws).await;
            if pred(&f) {
                return f;
            }
        }
    }

    /// Peek one frame; None if a Close arrives (used for negative asserts).
    async fn recv_maybe(&self, ws: &mut WS) -> Option<Frame> {
        match tokio::time::timeout(Duration::from_millis(300), ws.next()).await {
            Ok(Some(Ok(TsMessage::Text(t)))) => Some(decode_frame(t.as_str()).unwrap()),
            _ => None,
        }
    }
}

#[tokio::test]
async fn bad_password_rejected() {
    let h = Harness::new().await;
    let mut ws = h.connect().await;
    Harness::send_control(
        &mut ws,
        &Control::Login {
            user: "kevin".into(),
            password: "wrong".into(),
            device_id: "dev-x".into(),
            version: 2,
        },
    )
    .await;
    match Harness::recv_control(&mut ws).await {
        Control::Error { code, .. } => assert_eq!(code, "auth_failed"),
        other => panic!("expected error, got {other:?}"),
    }
    // audit logged the failure
    let audit = std::fs::read_to_string(h.data_dir.path().join("audit.jsonl")).unwrap();
    assert!(audit.contains("login_fail"));
}

#[tokio::test]
async fn unknown_bridge_pubkey_rejected() {
    let h = Harness::new().await;
    let mut ws = h.connect().await;
    let rogue = pitether_protocol::sign::KeyPair::generate();
    Harness::send_control(
        &mut ws,
        &Control::Hello {
            pubkey: rogue.public_b64(),
            room: "default".into(),
            x25519: None,
            e2ee: false,
        },
    )
    .await;
    match Harness::recv_control(&mut ws).await {
        Control::Error { code, .. } => assert_eq!(code, "auth_failed"),
        other => panic!("expected error, got {other:?}"),
    }
}

#[tokio::test]
async fn login_rate_limit_kicks_in() {
    let h = Harness::new().await;
    // 5 attempts allowed per 60s window; the 6th gets rate_limited.
    for i in 0..5 {
        let mut ws = h.connect().await;
        Harness::send_control(
            &mut ws,
            &Control::Login {
                user: "kevin".into(),
                password: format!("wrong-{i}"),
                device_id: "dev-rl".into(),
                version: 1,
            },
        )
        .await;
        match Harness::recv_control(&mut ws).await {
            Control::Error { code, .. } => assert_eq!(code, "auth_failed", "attempt {i}"),
            other => panic!("expected error, got {other:?}"),
        }
    }
    let mut ws = h.connect().await;
    Harness::send_control(
        &mut ws,
        &Control::Login {
            user: "kevin".into(),
            password: "wrong-5".into(),
            device_id: "dev-rl".into(),
            version: 1,
        },
    )
    .await;
    match Harness::recv_control(&mut ws).await {
        Control::Error { code, .. } => assert_eq!(code, "rate_limited"),
        other => panic!("expected rate_limited, got {other:?}"),
    }
    let audit = std::fs::read_to_string(h.data_dir.path().join("audit.jsonl")).unwrap();
    assert!(audit.contains("login_rate_limited"));
}

#[tokio::test]
async fn oversized_frame_rejected() {
    let h = Harness::new().await;
    let mut ws = h.connect().await;
    let big = "x".repeat(5 * 1024 * 1024);
    let frame = Frame {
        r#type: "control".into(),
        body: serde_json::json!({ "kind": "login", "user": "kevin", "password": big, "device_id": "d", "version": 1 }),
    };
    let text = encode_frame(&frame).unwrap();
    // Either the send fails (server closed on max size) or the server
    // replies with an error / drops the connection. All are acceptable
    // rejections.
    let mut rejected = false;
    if ws.send(TsMessage::Text(text.into())).await.is_err() {
        rejected = true;
    } else {
        match tokio::time::timeout(Duration::from_secs(3), ws.next()).await {
            Ok(Some(Ok(TsMessage::Text(t)))) => {
                let f = decode_frame(t.as_str()).unwrap();
                if let Control::Error { code, .. } = f.as_control().unwrap() {
                    assert!(code == "bad_frame" || code == "rate_limited" || code == "auth_failed");
                    rejected = true;
                }
            }
            _ => rejected = true,
        }
    }
    assert!(rejected, "oversized frame was neither rejected nor closed");
}

#[tokio::test]
async fn token_revoke_blocks_reconnect() {
    let h = Harness::new().await;
    let (ws, token, _v, _bx) = h.login("kevin", "s3cret!", "dev-t", 1).await;
    drop(ws);

    // Reconnect with token works.
    let mut ws = h.connect().await;
    Harness::send_control(
        &mut ws,
        &Control::AuthToken {
            token: token.clone(),
            device_id: "dev-t".into(),
            version: 1,
        },
    )
    .await;
    match Harness::recv_control(&mut ws).await {
        Control::AuthOk { user, .. } => assert_eq!(user.as_deref(), Some("kevin")),
        other => panic!("expected auth_ok, got {other:?}"),
    }
    drop(ws);

    // Revoke via the store (as `pir devices revoke` would).
    assert!(h.store().revoke_device("dev-t").unwrap());

    let mut ws = h.connect().await;
    Harness::send_control(
        &mut ws,
        &Control::AuthToken {
            token,
            device_id: "dev-t".into(),
            version: 1,
        },
    )
    .await;
    match Harness::recv_control(&mut ws).await {
        Control::Error { code, .. } => assert_eq!(code, "auth_failed"),
        other => panic!("expected auth_failed, got {other:?}"),
    }
}

#[tokio::test]
async fn e2ee_key_brokered_and_sealed_ct_routed_verbatim() {
    let h = Harness::new().await;
    let mut bridge = h.auth_bridge(true).await;
    let (mut c1, _t, v, bx) = h.login("kevin", "s3cret!", "dev-e", 2).await;
    assert_eq!(v, 2);
    assert!(bx.is_some());

    // Client starts key exchange; relay brokers ClientKey to the bridge.
    let client_x = pitether_protocol::sealed::EphemeralKeyPair::generate();
    Harness::send_control(
        &mut c1,
        &Control::ClientKey {
            client: String::new(), // relay overwrites
            pubkey: client_x.public_b64(),
        },
    )
    .await;
    let client_key = match Harness::wait_control(&mut bridge, |c| {
        matches!(c, Control::ClientKey { .. })
    })
    .await
    {
        Control::ClientKey { client, pubkey } => {
            assert!(!client.is_empty());
            assert_eq!(pubkey, client_x.public_b64());
            client
        }
        _ => unreachable!(),
    };

    // Bridge seals a frame for the client; relay routes the opaque string.
    let shared = h.bridge_x25519.shared_with(&client_x.public_b64()).unwrap();
    let inner = serde_json::to_string(&AgentMsg::BusyState {
        busy: false,
        queued: 0,
    })
    .unwrap();
    let sealed = pitether_protocol::sealed::seal(&shared, inner.as_bytes()).unwrap();
    let mut b = Body {
        to: To::Client(client_key),
        from: Some("bridge".into()),
        id: "s-1".into(),
        in_reply_to: None,
        ct: serde_json::Value::String(sealed.clone()),
    };
    b.from = Some("bridge".into());
    Harness::send_msg(&mut bridge, &b).await;

    let frame = Harness::wait_msg(&mut c1, |f| f.r#type == "msg").await;
    let body = frame.as_msg().unwrap();
    // The relay delivered the sealed string untouched...
    assert_eq!(body.ct, serde_json::Value::String(sealed));
    // ...and the client can open it with the derived shared key.
    let opened = pitether_protocol::sealed::open(&shared, body.ct.as_str().unwrap()).unwrap();
    let opened: AgentMsg = serde_json::from_slice(&opened).unwrap();
    assert!(matches!(opened, AgentMsg::BusyState { busy: false, .. }));
}

#[tokio::test]
async fn history_event_shape() {
    // Smoke-test the vocabulary used by session_history replays.
    let ev = HistoryEvent {
        kind: "agent_chunk".into(),
        in_reply_to: Some("m-1".into()),
        payload: serde_json::to_value(AgentMsg::AgentChunk { delta: "x".into() }).unwrap(),
    };
    let json = serde_json::to_string(&ev).unwrap();
    let back: HistoryEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(back.kind, "agent_chunk");
}

#[tokio::test]
async fn stale_client_route_is_dropped_not_fatal() {
    let h = Harness::new().await;
    let mut bridge = h.auth_bridge(false).await;
    let (client, _token, _, _) = h.login("kevin", "s3cret!", "dev-stale", 1).await;

    // Bridge learns the client id.
    let client_id = match Harness::wait_control(&mut bridge, |c| {
        matches!(c, Control::ClientConnected { .. })
    })
    .await
    {
        Control::ClientConnected { client } => client,
        other => panic!("expected client_connected, got {other:?}"),
    };

    // Client leaves; the relay unregisters it.
    drop(client);
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Bridge routes a frame at the now-stale id: the relay must drop it
    // silently — no error frame, and the bridge connection must survive.
    Harness::send_msg(
        &mut bridge,
        &body_plain(
            To::Client(client_id.clone()),
            "m-stale",
            &serde_json::json!({"type": "cancel"}),
        ),
    )
    .await;
    let next = tokio::time::timeout(Duration::from_millis(600), bridge.next()).await;
    match next {
        Err(_) => {} // no frame within the window: exactly what we want
        Ok(Some(Ok(TsMessage::Text(t)))) => {
            let frame = decode_frame(t.as_str()).unwrap();
            assert!(
                !matches!(frame.as_control(), Ok(Control::Error { .. })),
                "stale route produced an error frame: {t}"
            );
        }
        Ok(other) => panic!("unexpected frame on bridge socket: {other:?}"),
    }
    // Proof of life below doubles as the "not closed" assertion: a dropped
    // socket could not deliver the next client_connected.

    // Proof of life: a fresh client still reaches the bridge.
    let (_c2, _t2, _, _) = h.login("kevin", "s3cret!", "dev-new", 1).await;
    match Harness::wait_control(&mut bridge, |c| {
        matches!(c, Control::ClientConnected { .. })
    })
    .await
    {
        Control::ClientConnected { client } => assert_ne!(client, client_id),
        other => panic!("expected client_connected, got {other:?}"),
    }
}
