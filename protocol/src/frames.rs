//! Control frames (auth/negotiation) and the routing envelope.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Recipient of a routed frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum To {
    /// The bridge session in the room (only one per room).
    Bridge,
    /// A specific authenticated client connection, identified by
    /// `client:<id>` as assigned by the relay at auth time.
    Client(String),
    /// Broadcast to every authenticated client in the room.
    All,
}

impl std::fmt::Display for To {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            To::Bridge => f.write_str("bridge"),
            To::Client(id) => write!(f, "client:{id}"),
            To::All => f.write_str("all"),
        }
    }
}

/// Routed message envelope. `ct` is opaque: plaintext JSON (v1) or a
/// base64 sealed-box string (v2). Relays must never parse `ct`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Body {
    pub to: To,
    /// Filled in by the relay on delivery; ignored when sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Envelope id (client-assigned or relay-assigned).
    pub id: String,
    /// Turn correlation: every streamed event echoes the `id` of the
    /// `user_message` it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    pub ct: Value,
}

impl Body {
    /// Convenience constructor for v1 plaintext payloads.
    pub fn plain<T: Serialize>(to: To, id: impl Into<String>, payload: &T) -> crate::Result<Self> {
        Ok(Self {
            to,
            from: None,
            id: id.into(),
            in_reply_to: None,
            ct: serde_json::to_value(payload)?,
        })
    }
}

/// One entry of a room listing (relay → client).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInfo {
    /// Room name (sanitized on the bridge side; the relay treats it opaquely).
    pub name: String,
    /// Whether a bridge session is currently live in the room.
    pub has_bridge: bool,
    /// Bridge X25519 pubkey while a bridge is live (E2EE re-vouching).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_x25519: Option<String>,
    /// Unix seconds marking this room's recency: when a bridge is live, the
    /// time it connected; when offline, the time it disconnected; 0 for a
    /// room that never had a bridge. Additive field — older peers omit it
    /// and it defaults to 0.
    #[serde(default)]
    pub last_seen: u64,
}

/// Control-plane frames. Serialized as internally-tagged JSON objects with
/// a `kind` discriminator.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Control {
    /// Bridge → relay: announce identity and join a room.
    Hello {
        /// Base64 Ed25519 public key (machine identity, allowlisted).
        pubkey: String,
        room: String,
        /// Base64 X25519 public key for E2EE (optional in v1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x25519: Option<String>,
        /// Whether the bridge supports sealed-box payloads.
        #[serde(default)]
        e2ee: bool,
    },
    /// Relay → bridge: challenge nonce (base64, 32 bytes).
    Challenge { nonce: String },
    /// Bridge → relay: Ed25519 signature over the nonce (base64).
    Auth { sig: String },
    /// Client → relay: user/password login. New devices are auto-enrolled
    /// (single owner).
    Login {
        user: String,
        password: String,
        /// Platform device id; web clients use a generated UUID kept in
        /// localStorage (documented: no keystore on the web).
        device_id: String,
        /// Client-advertised protocol version (1 or 2).
        #[serde(default = "crate::default_version")]
        version: u32,
    },
    /// Relay → client: issued bearer token (on login) plus the room's
    /// bootstrap info. The relay vouches for `bridge_x25519`.
    Token {
        token: String,
        user: String,
        device_id: String,
        room: String,
        /// Bridge X25519 pubkey for E2EE, if the bridge offered one and the
        /// client negotiated v2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge_x25519: Option<String>,
        /// Effective protocol version for this connection.
        #[serde(default = "crate::default_version")]
        version: u32,
    },
    /// Client → relay: authenticate an existing device token (reconnect).
    AuthToken {
        token: String,
        device_id: String,
        #[serde(default = "crate::default_version")]
        version: u32,
    },
    /// Relay → bridge/client: auth accepted; connection is live. `user` is
    /// only set on the client path; `bridge_x25519` lets a reconnecting
    /// client start an E2EE session without re-login.
    AuthOk {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge_x25519: Option<String>,
    },
    /// Client → bridge (brokered by relay): ephemeral X25519 pubkey for a
    /// sealed-box session. Relay forwards verbatim; it learns nothing.
    ClientKey { client: String, pubkey: String },
    /// Bridge → client: sealed-box session established for this connection.
    KeyExchangeOk { client: String },
    /// Relay → bridge: a client connection just authenticated in the room.
    /// The bridge should (re)send `session_history` to it.
    ClientConnected { client: String },
    /// Relay → bridge: a client just left the room (disconnect or `join_room`
    /// elsewhere). The bridge should drop that client's sealed-session state.
    ClientLeft { client: String },
    /// Client → relay: ask for the list of rooms (the relay also pushes one
    /// unprompted right after authentication).
    ListRooms,
    /// Relay → client: room listing. Rooms are independent sessions — a room
    /// holds at most one bridge plus its clients (no mesh, no cross-room
    /// routing).
    Rooms { rooms: Vec<RoomInfo> },
    /// Client → relay: move this connection into another room. Only valid
    /// for authenticated clients.
    JoinRoom { room: String },
    /// Relay → client: `join_room` confirmed; the connection is now in
    /// `room`. E2EE is re-negotiated per room: start a fresh key exchange
    /// when `bridge_x25519` is present.
    RoomJoined {
        room: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge_x25519: Option<String>,
        /// Effective protocol version in the new room.
        #[serde(default = "crate::default_version")]
        version: u32,
    },
    /// Either direction: fatal error; connection is closed after sending.
    Error { code: String, message: String },
    /// Application-level keepalive (relay pings at protocol level; this is
    /// for explicit ping/pong if a client wants it).
    Pong,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_serde_roundtrip() {
        let frames = vec![
            Control::Hello {
                pubkey: "a".into(),
                room: "default".into(),
                x25519: Some("b".into()),
                e2ee: true,
            },
            Control::Challenge { nonce: "n".into() },
            Control::Login {
                user: "u".into(),
                password: "p".into(),
                device_id: "d".into(),
                version: 2,
            },
            Control::Token {
                token: "t".into(),
                user: "u".into(),
                device_id: "d".into(),
                room: "default".into(),
                bridge_x25519: Some("bx".into()),
                version: 2,
            },
            Control::ClientKey {
                client: "c1".into(),
                pubkey: "pk".into(),
            },
            Control::ClientLeft {
                client: "c1".into(),
            },
            Control::ListRooms,
            Control::Rooms {
                rooms: vec![
                    RoomInfo {
                        name: "default".into(),
                        has_bridge: true,
                        bridge_x25519: Some("bx".into()),
                        last_seen: 1_733_900_000,
                    },
                    RoomInfo {
                        name: "work/foo".into(),
                        has_bridge: false,
                        bridge_x25519: None,
                        last_seen: 1_733_800_000,
                    },
                ],
            },
            Control::JoinRoom {
                room: "work/foo".into(),
            },
            Control::RoomJoined {
                room: "work/foo".into(),
                bridge_x25519: Some("bx".into()),
                version: 2,
            },
            Control::Error {
                code: "auth_failed".into(),
                message: "nope".into(),
            },
        ];
        for f in frames {
            let json = serde_json::to_string(&f).unwrap();
            let back: Control = serde_json::from_str(&json).unwrap();
            assert_eq!(f, back);
        }
    }

    #[test]
    fn new_frames_deserialize_from_minimal_json() {
        // Additive compatibility: older peers omit optional fields.
        let c: Control = serde_json::from_str(
            r#"{"kind":"rooms","rooms":[{"name":"default","has_bridge":true}]}"#,
        )
        .unwrap();
        assert!(
            matches!(c, Control::Rooms { rooms } if rooms.len() == 1 && rooms[0].bridge_x25519.is_none() && rooms[0].last_seen == 0)
        );
        let c: Control =
            serde_json::from_str(r#"{"kind":"room_joined","room":"default"}"#).unwrap();
        assert!(matches!(c, Control::RoomJoined { version, .. } if version == crate::PROTOCOL_V2));
        let c: Control = serde_json::from_str(r#"{"kind":"list_rooms"}"#).unwrap();
        assert_eq!(c, Control::ListRooms);
    }

    #[test]
    fn envelope_roundtrip() {
        let b = Body {
            to: To::Client("abc".into()),
            from: Some("bridge".into()),
            id: "1".into(),
            in_reply_to: Some("0".into()),
            ct: serde_json::json!({"v": 1}),
        };
        let json = serde_json::to_string(&b).unwrap();
        assert_eq!(serde_json::from_str::<Body>(&json).unwrap(), b);
        assert_eq!(b.to.to_string(), "client:abc");
    }
}
