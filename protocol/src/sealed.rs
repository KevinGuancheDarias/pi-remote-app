//! E2EE v2: X25519 ephemeral key exchange + HKDF-SHA256 + ChaCha20-Poly1305
//! sealed boxes.
//!
//! Key agreement: the client generates an ephemeral X25519 keypair per
//! connection; the bridge holds a long-lived X25519 key (issued by
//! `pir setup`). Both sides derive the same shared secret
//! `X25519(their private, our public)` — the relay only brokers public keys
//! and never sees private material. The relay vouches for the bridge key by
//! delivering it in the `token` frame.
//!
//! Frame sealing: each sealed frame is `base64(nonce[12] || ciphertext)`;
//! per-frame keys come from HKDF-expand over the shared secret with a
//! random per-frame salt, so keys never repeat.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit, OsRng as AeadOsRng},
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{EphemeralSecret, PublicKey, StaticSecret};

use crate::{Error, Result};

/// An X25519 keypair (static, long-lived — the bridge identity key).
pub struct X25519KeyPair {
    secret: StaticSecret,
}

impl X25519KeyPair {
    pub fn generate() -> Self {
        let mut buf = [0u8; 32];
        AeadOsRng.fill_bytes(&mut buf);
        Self {
            secret: StaticSecret::from(buf),
        }
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self {
            secret: StaticSecret::from(*bytes),
        }
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        self.secret.to_bytes()
    }

    pub fn secret_b64(&self) -> String {
        B64.encode(self.secret.to_bytes())
    }

    pub fn public_b64(&self) -> String {
        B64.encode(PublicKey::from(&self.secret).to_bytes())
    }

    pub fn shared_with(&self, peer_public_b64: &str) -> Result<SharedKey> {
        let peer = decode_pubkey(peer_public_b64)?;
        Ok(SharedKey(self.secret.diffie_hellman(&peer).to_bytes()))
    }
}

/// An ephemeral client keypair for one connection.
pub struct EphemeralKeyPair {
    secret: EphemeralSecret,
}

impl EphemeralKeyPair {
    pub fn generate() -> Self {
        Self {
            secret: EphemeralSecret::random_from_rng(AeadOsRng),
        }
    }

    pub fn public_b64(&self) -> String {
        B64.encode(PublicKey::from(&self.secret).to_bytes())
    }

    /// Complete the exchange; consumes the secret.
    pub fn exchange(self, bridge_public_b64: &str) -> Result<SharedKey> {
        let peer = decode_pubkey(bridge_public_b64)?;
        Ok(SharedKey(self.secret.diffie_hellman(&peer).to_bytes()))
    }
}

fn decode_pubkey(b64: &str) -> Result<PublicKey> {
    let bytes = B64
        .decode(b64)
        .map_err(|e| Error::Crypto(format!("bad pubkey: {e}")))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| Error::Crypto("pubkey must be 32 bytes".into()))?;
    Ok(PublicKey::from(arr))
}

/// A derived shared secret for one client connection.
#[derive(Clone, Debug)]
pub struct SharedKey([u8; 32]);

impl SharedKey {
    fn frame_key(&self, salt: &[u8; 16], info: &[u8]) -> Result<Key> {
        let hk = Hkdf::<Sha256>::new(Some(salt), &self.0);
        let mut okm = [0u8; 32];
        hk.expand(info, &mut okm)
            .map_err(|e| Error::Crypto(format!("hkdf expand: {e}")))?;
        Ok(Key::clone_from_slice(&okm))
    }
}

const INFO_SEAL: &[u8] = b"pitether-v2-seal";

/// Seal plaintext JSON bytes. Returns base64(nonce || ciphertext).
pub fn seal(key: &SharedKey, plaintext: &[u8]) -> Result<String> {
    let mut salt = [0u8; 16];
    AeadOsRng.fill_bytes(&mut salt);
    let mut nonce_bytes = [0u8; 12];
    AeadOsRng.fill_bytes(&mut nonce_bytes);
    let cipher = ChaCha20Poly1305::new(&key.frame_key(&salt, INFO_SEAL)?);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| Error::Crypto(format!("seal failed: {e}")))?;
    let mut out = Vec::with_capacity(16 + 12 + ciphertext.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(B64.encode(out))
}

/// Open base64(nonce || ciphertext) produced by [`seal`].
pub fn open(key: &SharedKey, sealed_b64: &str) -> Result<Vec<u8>> {
    let raw = B64
        .decode(sealed_b64)
        .map_err(|e| Error::Crypto(format!("bad sealed box: {e}")))?;
    if raw.len() < 28 {
        return Err(Error::Crypto("sealed box too short".into()));
    }
    let (salt, rest) = raw.split_at(16);
    let (nonce_bytes, ciphertext) = rest.split_at(12);
    let cipher = ChaCha20Poly1305::new(&key.frame_key(salt.try_into().unwrap(), INFO_SEAL)?);
    let nonce = Nonce::from_slice(nonce_bytes);
    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| Error::Auth("failed to decrypt frame".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let bridge = X25519KeyPair::generate();
        let client = EphemeralKeyPair::generate();
        let kb = bridge.shared_with(&client.public_b64()).unwrap();
        let kc = client.exchange(&bridge.public_b64()).unwrap();

        let msg = b"{\"type\":\"agent_chunk\",\"delta\":\"hello\"}";
        let sealed = seal(&kc, msg).unwrap();
        assert_ne!(sealed.as_bytes(), msg);
        assert_eq!(open(&kb, &sealed).unwrap(), msg);
    }

    #[test]
    fn wrong_key_fails() {
        let bridge = X25519KeyPair::generate();
        let client = EphemeralKeyPair::generate();
        let attacker = EphemeralKeyPair::generate();

        let kc = client.exchange(&bridge.public_b64()).unwrap();
        let ka = attacker.exchange(&bridge.public_b64()).unwrap();

        let sealed = seal(&kc, b"secret").unwrap();
        assert!(open(&ka, &sealed).is_err());
    }

    #[test]
    fn per_frame_keys_differ() {
        let bridge = X25519KeyPair::generate();
        let client = EphemeralKeyPair::generate();
        let client_pub = client.public_b64();
        let kc = client.exchange(&bridge.public_b64()).unwrap();
        let kb = bridge.shared_with(&client_pub).unwrap();
        let a = seal(&kc, b"x").unwrap();
        let b = seal(&kc, b"x").unwrap();
        assert_ne!(a, b); // random salt/nonce per frame
        assert_eq!(open(&kb, &a).unwrap(), b"x");
        assert_eq!(open(&kb, &b).unwrap(), b"x");
    }

    #[test]
    fn tampered_box_fails() {
        let bridge = X25519KeyPair::generate();
        let client = EphemeralKeyPair::generate();
        let client_pub = client.public_b64();
        let kc = client.exchange(&bridge.public_b64()).unwrap();
        let kb = bridge.shared_with(&client_pub).unwrap();
        let mut raw = B64.decode(seal(&kc, b"payload").unwrap()).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(open(&kb, &B64.encode(raw)).is_err());
    }
}
