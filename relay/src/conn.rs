//! Per-connection state machine: auth handshake, then routing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use pitether_protocol::frames::{Body, Control, To};
use pitether_protocol::{Frame, decode_frame, encode_frame};

use crate::{Relay, Slot};

/// Relay → client ping interval; idle connections beyond this are dropped.
const PING_INTERVAL: Duration = Duration::from_secs(25);
const IDLE_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Clone)]
enum ConnState {
    Unauth,
    /// Bridge sent `hello`, waiting to prove the key.
    BridgeAwaitingAuth {
        pubkey: String,
        room: String,
        nonce: String,
        x25519: Option<String>,
    },
    Bridge {
        room: String,
    },
    Client {
        client_id: String,
        user: String,
        room: String,
        /// Protocol version the client advertised at auth (caps the
        /// effective version of every room it joins).
        version: u32,
    },
}

/// Room listing frame (relay → client), sent after auth and on `list_rooms`.
async fn rooms_message(relay: &Relay) -> Message {
    let frame = Frame::control(&Control::Rooms {
        rooms: relay.list_rooms().await,
    })
    .expect("rooms frame serializes");
    Message::Text(encode_frame(&frame).expect("rooms frame encodes").into())
}

fn new_conn_id() -> String {
    uuid::Uuid::now_v7().simple().to_string()[..12].to_string()
}

fn control_message(control: &Control) -> Message {
    let frame = Frame::control(control).expect("control frame serializes");
    Message::Text(encode_frame(&frame).expect("control frame encodes").into())
}

fn error_message(code: impl Into<String>, message: impl Into<String>) -> Message {
    control_message(&Control::Error {
        code: code.into(),
        message: message.into(),
    })
}

/// WebSocket upgrade endpoint.
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    State(relay): State<Arc<Relay>>,
) -> impl IntoResponse {
    ws.max_message_size(Relay::max_message_size())
        .on_upgrade(move |socket| handle_socket(socket, relay, peer.ip()))
}

async fn handle_socket(socket: WebSocket, relay: Arc<Relay>, ip: std::net::IpAddr) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(128);
    let conn_id = new_conn_id();
    let mut state = ConnState::Unauth;
    let mut last_in = Instant::now();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            incoming = ws_stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_in = Instant::now();
                        let text = text.as_str().to_string();
                        match handle_incoming(&relay, &mut state, &out_tx, ip, &conn_id, &text).await {
                            Step::Continue => {}
                            Step::Close => {
                                // Flush queued outbound frames (e.g. the
                                // error we just enqueued), then close
                                // gracefully.
                                while let Ok(m) = out_rx.try_recv() {
                                    if ws_sink.send(m).await.is_err() {
                                        break;
                                    }
                                }
                                let _ = ws_sink.close().await;
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        let _ = ws_sink.close().await;
                        break;
                    }
                    Some(Ok(_)) => { last_in = Instant::now(); } // ping/pong/binary: ignore
                    Some(Err(_)) => break,
                }
            }
            out = out_rx.recv() => {
                match out {
                    Some(msg) => {
                        if ws_sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = ping.tick() => {
                if last_in.elapsed() > IDLE_TIMEOUT {
                    tracing::debug!("dropping idle connection {conn_id}");
                    let _ = ws_sink.close().await;
                    break;
                }
                if ws_sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }

    // Cleanup: free the registry slot.
    match &state {
        ConnState::Bridge { room } => {
            relay.unregister_bridge(room, &conn_id).await;
            relay.store.audit(audit_entry(
                "bridge_disconnect",
                None,
                None,
                Some(room),
                Some(&conn_id),
            ));
        }
        ConnState::Client {
            client_id,
            user,
            room,
            ..
        } => {
            relay.unregister_client(room, client_id).await;
            // Tell the room's bridge so it drops the stale sealed session.
            let notify = Control::ClientLeft {
                client: client_id.clone(),
            };
            relay.send_to_bridge(room, control_message(&notify)).await;
            relay.store.audit(audit_entry(
                "client_disconnect",
                Some(user),
                None,
                Some(room),
                Some(client_id),
            ));
        }
        _ => {}
    }
}

enum Step {
    Continue,
    Close,
}

fn audit_entry(
    event: &str,
    user: Option<&str>,
    device_id: Option<&str>,
    room: Option<&str>,
    detail: Option<&str>,
) -> crate::store::AuditEntry {
    crate::store::AuditEntry {
        ts: chrono::Utc::now().timestamp(),
        event: event.to_string(),
        ip: None,
        user: user.map(str::to_string),
        device_id: device_id.map(str::to_string),
        room: room.map(str::to_string),
        detail: detail.map(str::to_string),
    }
}

async fn handle_incoming(
    relay: &Arc<Relay>,
    state: &mut ConnState,
    out_tx: &mpsc::Sender<Message>,
    ip: std::net::IpAddr,
    conn_id: &str,
    text: &str,
) -> Step {
    let frame = match decode_frame(text) {
        Ok(f) => f,
        Err(e) => {
            let _ = out_tx.send(error_message("bad_frame", e.to_string())).await;
            return Step::Close;
        }
    };

    match frame.r#type.as_str() {
        "control" => handle_control(relay, state, out_tx, ip, conn_id, &frame).await,
        "msg" => handle_msg(relay, state, out_tx, conn_id, &frame).await,
        other => {
            let _ = out_tx
                .send(error_message(
                    "bad_frame",
                    format!("unknown frame type {other}"),
                ))
                .await;
            Step::Close
        }
    }
}

async fn handle_control(
    relay: &Arc<Relay>,
    state: &mut ConnState,
    out_tx: &mpsc::Sender<Message>,
    ip: std::net::IpAddr,
    conn_id: &str,
    frame: &Frame,
) -> Step {
    let control: Control = match frame.as_control() {
        Ok(c) => c,
        Err(e) => {
            let _ = out_tx.send(error_message("bad_frame", e.to_string())).await;
            return Step::Close;
        }
    };

    // Clone the current state so match arms own their bindings; every arm
    // either transitions `*state` explicitly or the fallback restores it.
    let cur = state.clone();
    *state = cur.clone();

    match (cur, control) {
        // ---------- bridge handshake ----------
        (
            ConnState::Unauth,
            Control::Hello {
                pubkey,
                room,
                x25519,
                ..
            },
        ) => match relay.store.find_bridge(&pubkey) {
            Ok(Some(_)) => {
                let nonce = pitether_protocol::sign::random_nonce_b64();
                let _ = out_tx
                    .send(control_message(&Control::Challenge {
                        nonce: nonce.clone(),
                    }))
                    .await;
                *state = ConnState::BridgeAwaitingAuth {
                    pubkey: pubkey.clone(),
                    room: room.clone(),
                    nonce,
                    x25519,
                };
                relay.store.audit(audit_entry(
                    "bridge_hello",
                    None,
                    None,
                    Some(&room),
                    Some(conn_id),
                ));
                Step::Continue
            }
            Ok(None) => {
                relay.store.audit(audit_entry(
                    "bridge_hello_denied",
                    None,
                    None,
                    Some(&room),
                    Some(conn_id),
                ));
                let _ = out_tx
                    .send(error_message(
                        "auth_failed",
                        "bridge pubkey not allowlisted",
                    ))
                    .await;
                Step::Close
            }
            Err(e) => {
                let _ = out_tx.send(error_message("internal", e.to_string())).await;
                Step::Close
            }
        },
        (
            ConnState::BridgeAwaitingAuth {
                pubkey,
                room,
                nonce,
                x25519,
            },
            Control::Auth { sig },
        ) => {
            let ok = pitether_protocol::sign::verify_b64(&pubkey, nonce.as_bytes(), &sig).is_ok();
            if !ok {
                relay.store.audit(audit_entry(
                    "bridge_auth_fail",
                    None,
                    None,
                    Some(&room),
                    Some(conn_id),
                ));
                let _ = out_tx
                    .send(error_message("auth_failed", "bad signature"))
                    .await;
                return Step::Close;
            }
            let slot = Slot { tx: out_tx.clone() };
            match relay
                .register_bridge(&room, conn_id.to_string(), slot, x25519.clone())
                .await
            {
                Ok(()) => {
                    let _ = out_tx
                        .send(control_message(&Control::AuthOk {
                            user: None,
                            bridge_x25519: None,
                        }))
                        .await;
                    *state = ConnState::Bridge { room: room.clone() };
                    relay.store.audit(audit_entry(
                        "bridge_auth_ok",
                        None,
                        None,
                        Some(&room),
                        Some(conn_id),
                    ));
                    // Clients that authenticated while the bridge was away
                    // never got a `client_connected` notice — send one now
                    // so the bridge replays history to each of them.
                    for client_id in relay.existing_clients(&room).await {
                        let notify = Control::ClientConnected { client: client_id };
                        let _ = out_tx.send(control_message(&notify)).await;
                    }
                    Step::Continue
                }
                Err(code) => {
                    let _ = out_tx
                        .send(error_message(&code, "another bridge holds the room"))
                        .await;
                    Step::Close
                }
            }
        }
        // ---------- client auth ----------
        (
            ConnState::Unauth,
            Control::Login {
                user,
                password,
                device_id,
                version,
            },
        ) => {
            handle_login(
                relay, state, out_tx, ip, conn_id, user, password, device_id, version,
            )
            .await
        }
        (
            ConnState::Unauth,
            Control::AuthToken {
                token,
                device_id,
                version,
            },
        ) => handle_token_auth(relay, state, out_tx, conn_id, token, device_id, version).await,
        // ---------- authenticated control frames ----------
        (ConnState::Client { .. }, Control::ListRooms) => {
            let msg = rooms_message(relay).await;
            let _ = out_tx.send(msg).await;
            Step::Continue
        }
        (
            ConnState::Client {
                client_id,
                user,
                room: old_room,
                version,
            },
            Control::JoinRoom { room: new_room },
        ) => {
            handle_join_room(
                relay, state, out_tx, client_id, user, old_room, new_room, version,
            )
            .await
        }
        (
            ConnState::Client {
                client_id, room, ..
            },
            Control::ClientKey { pubkey, .. },
        ) => {
            // Broker the client's ephemeral X25519 key to the bridge.
            if relay.room_has_bridge(&room).await {
                let forwarded = Control::ClientKey {
                    client: client_id.clone(),
                    pubkey,
                };
                let delivered = relay
                    .send_to_bridge(&room, control_message(&forwarded))
                    .await;
                if !delivered {
                    let _ = out_tx
                        .send(error_message("bridge_unavailable", "bridge vanished"))
                        .await;
                    return Step::Close;
                }
            } else {
                let _ = out_tx
                    .send(error_message(
                        "e2ee_unavailable",
                        "no bridge in room; reconnect later",
                    ))
                    .await;
            }
            Step::Continue
        }
        (ConnState::Bridge { .. }, Control::Pong) | (ConnState::Client { .. }, Control::Pong) => {
            Step::Continue
        }
        _ => {
            let _ = out_tx
                .send(error_message("bad_sequence", "unexpected control frame"))
                .await;
            Step::Close
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_login(
    relay: &Arc<Relay>,
    state: &mut ConnState,
    out_tx: &mpsc::Sender<Message>,
    ip: std::net::IpAddr,
    conn_id: &str,
    user: String,
    password: String,
    device_id: String,
    version: u32,
) -> Step {
    // Rate limit: login attempts only.
    let now = Instant::now();
    let verdict = {
        let mut limiter = relay.limiter().await;
        limiter.check(ip, now)
    };
    if let Some(retry) = match verdict {
        crate::ratelimit::Verdict::RateLimited { retry_after_secs } => Some(retry_after_secs),
        crate::ratelimit::Verdict::LockedOut { retry_after_secs } => Some(retry_after_secs),
        crate::ratelimit::Verdict::Allow => None,
    } {
        relay.store.audit(audit_entry(
            "login_rate_limited",
            Some(&user),
            Some(&device_id),
            None,
            Some(&format!("ip={ip} retry_after={retry}s")),
        ));
        let _ = out_tx
            .send(error_message(
                "rate_limited",
                format!("too many login attempts; retry in {retry}s"),
            ))
            .await;
        return Step::Close;
    }

    // Credential check.
    let record = relay.store.find_user(&user);
    let ok = match record {
        Ok(Some(u)) => pitether_protocol::password::verify(&password, &u.password_hash).is_ok(),
        _ => false,
    };
    {
        let mut limiter = relay.limiter().await;
        if ok {
            limiter.record_success(ip);
        } else {
            limiter.record_failure(ip, now);
        }
    }
    if !ok {
        relay.store.audit(audit_entry(
            "login_fail",
            Some(&user),
            Some(&device_id),
            None,
            Some(&format!("ip={ip}")),
        ));
        let _ = out_tx
            .send(error_message("auth_failed", "invalid credentials"))
            .await;
        return Step::Close;
    }

    // Enroll/bind device (auto-enroll new device ids; single owner).
    let device = match relay.store.enroll_device(&user, &device_id) {
        Ok(d) => d,
        Err(e) => {
            let _ = out_tx.send(error_message("internal", e.to_string())).await;
            return Step::Close;
        }
    };

    let room = relay.config.default_room.clone();
    let client_id = conn_id.to_string();
    let slot = Slot { tx: out_tx.clone() };
    relay
        .register_client(&room, client_id.clone(), user.clone(), slot)
        .await;

    // E2EE negotiation: v2 only when the live bridge offered an X25519 key.
    let bridge_x25519 = relay.live_bridge_x25519(&room).await;
    let effective = if version >= pitether_protocol::PROTOCOL_V2 && bridge_x25519.is_some() {
        pitether_protocol::PROTOCOL_V2
    } else {
        pitether_protocol::PROTOCOL_V1
    };

    let _ = out_tx
        .send(control_message(&Control::Token {
            token: device.token.clone(),
            user: user.clone(),
            device_id: device_id.clone(),
            room: room.clone(),
            bridge_x25519: if effective == pitether_protocol::PROTOCOL_V2 {
                bridge_x25519.clone()
            } else {
                None
            },
            version: effective,
        }))
        .await;
    // Push the room listing so the client can pick (or auto-join) a room.
    let rooms_msg = rooms_message(relay).await;
    let _ = out_tx.send(rooms_msg).await;
    *state = ConnState::Client {
        client_id: client_id.clone(),
        user: user.clone(),
        room: room.clone(),
        version,
    };

    relay.store.audit(audit_entry(
        "login_ok",
        Some(&user),
        Some(&device_id),
        Some(&room),
        Some(&format!("ip={ip} client={client_id} v{effective}")),
    ));

    // Tell the bridge a client is here so it can replay history.
    if relay.room_has_bridge(&room).await {
        let notify = Control::ClientConnected {
            client: client_id.clone(),
        };
        relay.send_to_bridge(&room, control_message(&notify)).await;
    }
    Step::Continue
}

async fn handle_token_auth(
    relay: &Arc<Relay>,
    state: &mut ConnState,
    out_tx: &mpsc::Sender<Message>,
    _conn_id: &str,
    token: String,
    device_id: String,
    version: u32,
) -> Step {
    let device = relay.store.find_device_by_token(&token).ok().flatten();
    let valid = device
        .as_ref()
        .map(|d| d.device_id == device_id)
        .unwrap_or(false);
    let Some(device) = device.filter(|_| valid) else {
        relay.store.audit(audit_entry(
            "auth_token_fail",
            None,
            Some(&device_id),
            None,
            None,
        ));
        let _ = out_tx
            .send(error_message("auth_failed", "invalid or revoked token"))
            .await;
        return Step::Close;
    };

    let room = relay.config.default_room.clone();
    let client_id = new_conn_id();
    let slot = Slot { tx: out_tx.clone() };
    relay
        .register_client(&room, client_id.clone(), device.user.clone(), slot)
        .await;

    let bridge_x25519 = relay.live_bridge_x25519(&room).await;
    let effective = if version >= pitether_protocol::PROTOCOL_V2 && bridge_x25519.is_some() {
        pitether_protocol::PROTOCOL_V2
    } else {
        pitether_protocol::PROTOCOL_V1
    };

    let _ = out_tx
        .send(control_message(&Control::AuthOk {
            user: Some(device.user.clone()),
            bridge_x25519: if effective == pitether_protocol::PROTOCOL_V2 {
                bridge_x25519.clone()
            } else {
                None
            },
        }))
        .await;
    let rooms_msg = rooms_message(relay).await;
    let _ = out_tx.send(rooms_msg).await;
    *state = ConnState::Client {
        client_id: client_id.clone(),
        user: device.user.clone(),
        room: room.clone(),
        version,
    };
    relay.store.audit(audit_entry(
        "auth_token_ok",
        Some(&device.user),
        Some(&device_id),
        Some(&room),
        Some(&format!("client={client_id} v{effective}")),
    ));
    if relay.room_has_bridge(&room).await {
        let notify = Control::ClientConnected {
            client: client_id.clone(),
        };
        relay.send_to_bridge(&room, control_message(&notify)).await;
    }
    Step::Continue
}

/// `join_room`: move an authenticated client into another room. Rooms are
/// independent (no mesh): the old bridge learns the client left, the new
/// one learns it arrived and replays its history, and E2EE is re-negotiated
/// against the new room's bridge key.
#[allow(clippy::too_many_arguments)]
async fn handle_join_room(
    relay: &Arc<Relay>,
    state: &mut ConnState,
    out_tx: &mpsc::Sender<Message>,
    client_id: String,
    user: String,
    old_room: String,
    new_room: String,
    version: u32,
) -> Step {
    if new_room.is_empty() {
        let _ = out_tx
            .send(error_message("bad_frame", "empty room name"))
            .await;
        return Step::Continue;
    }
    // Idempotent: re-joining the current room just re-confirms it.
    if new_room == old_room {
        let bridge_x25519 = relay.live_bridge_x25519(&old_room).await;
        let effective = if version >= pitether_protocol::PROTOCOL_V2 && bridge_x25519.is_some() {
            pitether_protocol::PROTOCOL_V2
        } else {
            pitether_protocol::PROTOCOL_V1
        };
        let _ = out_tx
            .send(control_message(&Control::RoomJoined {
                room: old_room.clone(),
                bridge_x25519: if effective == pitether_protocol::PROTOCOL_V2 {
                    bridge_x25519
                } else {
                    None
                },
                version: effective,
            }))
            .await;
        return Step::Continue;
    }

    let slot = Slot { tx: out_tx.clone() };
    relay
        .move_client(&old_room, &new_room, &client_id, user.clone(), slot)
        .await;

    // Old bridge: drop the sealed-session state for this client.
    let left = Control::ClientLeft {
        client: client_id.clone(),
    };
    relay
        .send_to_bridge(&old_room, control_message(&left))
        .await;

    // E2EE re-negotiation against the new room's bridge.
    let bridge_x25519 = relay.live_bridge_x25519(&new_room).await;
    let effective = if version >= pitether_protocol::PROTOCOL_V2 && bridge_x25519.is_some() {
        pitether_protocol::PROTOCOL_V2
    } else {
        pitether_protocol::PROTOCOL_V1
    };
    let _ = out_tx
        .send(control_message(&Control::RoomJoined {
            room: new_room.clone(),
            bridge_x25519: if effective == pitether_protocol::PROTOCOL_V2 {
                bridge_x25519.clone()
            } else {
                None
            },
            version: effective,
        }))
        .await;

    // New bridge: a client just arrived — replay history to it.
    if relay.room_has_bridge(&new_room).await {
        let notify = Control::ClientConnected {
            client: client_id.clone(),
        };
        relay
            .send_to_bridge(&new_room, control_message(&notify))
            .await;
    }

    *state = ConnState::Client {
        client_id: client_id.clone(),
        user: user.clone(),
        room: new_room.clone(),
        version,
    };
    relay.store.audit(audit_entry(
        "client_joined_room",
        Some(&user),
        None,
        Some(&new_room),
        Some(&format!("from={old_room} client={client_id} v{effective}")),
    ));
    Step::Continue
}

async fn handle_msg(
    relay: &Arc<Relay>,
    state: &ConnState,
    out_tx: &mpsc::Sender<Message>,
    conn_id: &str,
    frame: &Frame,
) -> Step {
    let body: Body = match frame.as_msg() {
        Ok(b) => b,
        Err(e) => {
            let _ = out_tx.send(error_message("bad_frame", e.to_string())).await;
            return Step::Close;
        }
    };

    match state {
        ConnState::Bridge { room } => {
            let mut routed = body;
            routed.from = Some("bridge".to_string());
            match routed.to.clone() {
                To::Client(client_id) => {
                    let ok = relay
                        .send_to_client(room, &client_id, msg_message(&routed).await)
                        .await;
                    if !ok {
                        // Stale client id (client disconnected, or the room
                        // was re-seeded after a relay restart): drop the
                        // frame. Client ids churn on every reconnect, so an
                        // error frame at the bridge would be pure noise —
                        // and a bridge that keeps broadcasting to a stale
                        // id must never be penalised for it.
                        tracing::debug!("dropping msg to stale client {client_id}");
                    }
                }
                To::All => {
                    let m = msg_message(&routed).await;
                    relay.broadcast_to_clients(room, m).await;
                }
                To::Bridge => {
                    let _ = out_tx
                        .send(error_message("bad_route", "bridge cannot message itself"))
                        .await;
                }
            }
            Step::Continue
        }
        ConnState::Client {
            client_id, room, ..
        } => {
            if body.to != To::Bridge {
                let _ = out_tx
                    .send(error_message(
                        "bad_route",
                        "clients may only message the bridge",
                    ))
                    .await;
                return Step::Close;
            }
            let mut routed = body;
            routed.from = Some(client_id.clone());
            let delivered = relay.send_to_bridge(room, msg_message(&routed).await).await;
            if !delivered {
                let _ = out_tx
                    .send(error_message(
                        "bridge_unavailable",
                        "no bridge connected in this room",
                    ))
                    .await;
            }
            Step::Continue
        }
        _ => {
            let _ = out_tx
                .send(error_message(
                    "not_authenticated",
                    format!("unauthenticated connection {conn_id} sent a msg frame"),
                ))
                .await;
            Step::Close
        }
    }
}

async fn msg_message(body: &Body) -> Message {
    let frame = Frame::msg(body).expect("msg frame serializes");
    Message::Text(encode_frame(&frame).expect("msg frame encodes").into())
}
