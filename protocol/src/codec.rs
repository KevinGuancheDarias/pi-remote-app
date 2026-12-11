//! Frame codec: JSON lines over WebSocket.
//!
//! Every WS message is one JSON object (`Frame`). Control frames and routed
//! `msg` frames share the envelope: `type` plus a `body` of typed payload.
//! The `ct` inside routed frames is intentionally an untyped JSON value —
//! plaintext object (v1) or base64 sealed-box string (v2); relays never parse
//! it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::frames::{Body, Control};
use crate::{Error, Result};

/// One wire frame: `{ "type": <control|msg>, "body": {...} }`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub r#type: String,
    pub body: Value,
}

impl Frame {
    /// Build a control frame from a typed body.
    pub fn control(control: &Control) -> Result<Self> {
        let body = serde_json::to_value(control)?;
        Ok(Self {
            r#type: "control".to_string(),
            body,
        })
    }

    /// Build a routed message frame.
    pub fn msg(body: &Body) -> Result<Self> {
        let value = serde_json::to_value(body)?;
        Ok(Self {
            r#type: "msg".to_string(),
            body: value,
        })
    }

    /// Parse the body as a control frame.
    pub fn as_control(&self) -> Result<Control> {
        serde_json::from_value(self.body.clone())
            .map_err(|e| Error::InvalidFrame(format!("bad control body ({}): {e}", self.r#type)))
    }

    /// Parse the body as a routed message envelope.
    pub fn as_msg(&self) -> Result<Body> {
        serde_json::from_value(self.body.clone())
            .map_err(|e| Error::InvalidFrame(format!("bad msg body: {e}")))
    }
}

/// Serialize a frame to a single JSON line (no trailing newline).
pub fn encode_frame(frame: &Frame) -> Result<String> {
    serde_json::to_string(frame).map_err(Into::into)
}

/// Parse one JSON line into a frame, rejecting oversized input.
pub fn decode_frame(line: &str) -> Result<Frame> {
    if line.len() > crate::MAX_FRAME_BYTES {
        return Err(Error::InvalidFrame(format!(
            "frame exceeds {} bytes",
            crate::MAX_FRAME_BYTES
        )));
    }
    let frame: Frame = serde_json::from_str(line)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::To;
    use crate::messages::{ClientMsg, Inner};

    #[test]
    fn roundtrip_control_frame() {
        let f = Frame::control(&Control::Hello {
            pubkey: "pk".into(),
            room: "default".into(),
            x25519: Some("xk".into()),
            e2ee: true,
        })
        .unwrap();
        assert_eq!(f.r#type, "control");
        match f.as_control().unwrap() {
            Control::Hello {
                pubkey,
                room,
                x25519,
                e2ee,
            } => {
                assert_eq!(pubkey, "pk");
                assert_eq!(room, "default");
                assert_eq!(x25519.as_deref(), Some("xk"));
                assert!(e2ee);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn roundtrip_msg_frame_v1_plaintext() {
        let body = Body {
            to: To::Bridge,
            from: None,
            id: "m1".into(),
            in_reply_to: None,
            ct: serde_json::to_value(Inner::Client(ClientMsg::UserMessage {
                text: "hello".into(),
                images: None,
            }))
            .unwrap(),
        };
        let f = Frame::msg(&body).unwrap();
        let line = encode_frame(&f).unwrap();
        let back = decode_frame(&line).unwrap();
        let parsed = back.as_msg().unwrap();
        assert_eq!(parsed.to, To::Bridge);
        assert_eq!(parsed.id, "m1");
        match serde_json::from_value::<Inner>(parsed.ct).unwrap() {
            Inner::Client(ClientMsg::UserMessage { text, images }) => {
                assert_eq!(text, "hello");
                assert!(images.is_none());
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn roundtrip_msg_frame_v2_sealed_string_ct() {
        // v2: ct is an opaque base64 string; the codec must not care.
        let body = Body {
            to: To::Client("c1".into()),
            from: Some("bridge".into()),
            id: "m2".into(),
            in_reply_to: Some("m1".into()),
            ct: Value::String("AAECAwQF".into()),
        };
        let f = Frame::msg(&body).unwrap();
        let back = decode_frame(&encode_frame(&f).unwrap()).unwrap();
        let parsed = back.as_msg().unwrap();
        assert_eq!(parsed.ct, Value::String("AAECAwQF".into()));
        assert!(parsed.from.as_deref() == Some("bridge"));
    }

    #[test]
    fn oversized_frame_rejected() {
        let big = "x".repeat(crate::MAX_FRAME_BYTES + 1);
        let line = format!("{{\"type\":\"control\",\"body\":{big:?}}}");
        assert!(decode_frame(&line).is_err());
    }

    /// The frame cap must fit the largest permitted image even after E2EE
    /// sealing: base64 inside the JSON payload (~4/3), then the sealed box
    /// base64'd again for the wire (~4/3) → ~16/9 total, plus envelope
    /// slack. Regression guard for the silent-drop bug where a 4 MiB frame
    /// cap met a 10 MiB image cap and phones' photos died at the relay.
    #[test]
    fn frame_cap_fits_sealed_max_image() {
        let sealed_wire = crate::MAX_IMAGE_BYTES * 16 / 9;
        assert!(sealed_wire + 64 * 1024 < crate::MAX_FRAME_BYTES);
        // The transport ceiling sits above the frame cap so oversized
        // frames get a loud bad_frame error instead of a silent WS kill.
        const { assert!(crate::TRANSPORT_MAX_MESSAGE_BYTES > crate::MAX_FRAME_BYTES) };
    }

    #[test]
    fn malformed_frame_rejected() {
        assert!(decode_frame("not json").is_err());
        assert!(decode_frame("{}").is_err());
    }
}
