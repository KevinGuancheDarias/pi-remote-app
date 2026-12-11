//! PiTether wire protocol: control frames, routing envelope, message
//! vocabulary, and crypto helpers.
//!
//! The relay treats the `ct` payload of routed frames as opaque. In v1 it is
//! plaintext JSON; in v2 (E2EE) it is a sealed ChaCha20-Poly1305 box encoded
//! as a base64 string. Routing metadata (`to`, `from`, `id`, `in_reply_to`)
//! stays in the clear.

pub mod codec;
pub mod frames;
pub mod messages;

#[cfg(feature = "crypto")]
pub mod sign;

#[cfg(feature = "aead")]
pub mod sealed;

#[cfg(feature = "argon")]
pub mod password;

/// Protocol version advertised during negotiation.
pub const PROTOCOL_V1: u32 = 1;
/// Protocol version with sealed-box payloads (E2EE).
pub const PROTOCOL_V2: u32 = 2;

/// Serde default helper: newest protocol version.
pub const fn default_version() -> u32 {
    PROTOCOL_V2
}

pub use codec::{Frame, decode_frame, encode_frame};

/// Default WS room for a single-user deployment.
pub const DEFAULT_ROOM: &str = "default";

/// Maximum accepted frame size (20 MiB), enforced by [`decode_frame`].
/// Sized so a maximum image survives E2EE sealing: the wire form of an
/// image inflates ~16/9× (base64 inside the JSON payload, then the sealed
/// box base64'd again for the wire), so 10 MiB raw → ~17.8 MiB framed,
/// plus envelope overhead.
pub const MAX_FRAME_BYTES: usize = 20 * 1024 * 1024;

/// Transport-level WebSocket message ceiling (32 MiB), deliberately ABOVE
/// [`MAX_FRAME_BYTES`]: a frame between the two limits still reaches
/// `decode_frame`, which rejects it with a proper `bad_frame` error frame
/// (loud failure); only truly absurd frames die at the WS read layer.
pub const TRANSPORT_MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum base64-decoded image size accepted by the bridge (10 MB raw).
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Accepted image mime types.
pub const IMAGE_MIME_WHITELIST: &[&str] = &["image/jpeg", "image/png", "image/webp", "image/gif"];

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid frame: {0}")]
    InvalidFrame(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("crypto error: {0}")]
    Crypto(String),
    #[error("base64 error: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
