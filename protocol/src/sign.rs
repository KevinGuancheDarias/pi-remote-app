//! Ed25519 signing/verification for bridge machine identity.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;

use crate::{Error, Result};

/// A generated bridge signing keypair.
#[derive(Clone)]
pub struct KeyPair {
    signing: SigningKey,
}

impl KeyPair {
    /// Generate a new keypair from the OS RNG.
    pub fn generate() -> Self {
        Self {
            signing: SigningKey::generate(&mut OsRng),
        }
    }

    /// Import from 32 raw secret bytes.
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(bytes),
        }
    }

    /// Export the 32-byte secret key.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    /// Base64 of the secret key.
    pub fn secret_b64(&self) -> String {
        B64.encode(self.signing.to_bytes())
    }

    /// Base64 of the public verification key.
    pub fn public_b64(&self) -> String {
        B64.encode(self.signing.verifying_key().to_bytes())
    }

    /// Sign arbitrary bytes.
    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        self.signing.sign(msg).to_bytes().to_vec()
    }

    /// Sign and return base64.
    pub fn sign_b64(&self, msg: &[u8]) -> String {
        B64.encode(self.sign(msg))
    }

    /// The verifying key for auth checks.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }
}

/// Verify a base64 signature over `msg` with a base64 public key.
pub fn verify_b64(pubkey_b64: &str, msg: &[u8], sig_b64: &str) -> Result<()> {
    let pubkey = B64
        .decode(pubkey_b64)
        .map_err(|e| Error::Crypto(format!("bad pubkey: {e}")))?;
    let sig = B64
        .decode(sig_b64)
        .map_err(|e| Error::Crypto(format!("bad signature: {e}")))?;
    let key =
        VerifyingKey::from_bytes(&pubkey.as_slice().try_into().map_err(|_| {
            Error::Crypto(format!("pubkey must be 32 bytes, got {}", pubkey.len()))
        })?)
        .map_err(|e| Error::Crypto(format!("invalid pubkey: {e}")))?;
    let sig = ed25519_dalek::Signature::from_slice(&sig)
        .map_err(|e| Error::Crypto(format!("invalid signature: {e}")))?;
    key.verify(msg, &sig)
        .map_err(|_| Error::Auth("signature verification failed".into()))
}

/// Generate a 32-byte random nonce, base64-encoded.
pub fn random_nonce_b64() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    B64.encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_roundtrip() {
        let kp = KeyPair::generate();
        let nonce = random_nonce_b64();
        let sig = kp.sign_b64(nonce.as_bytes());
        verify_b64(&kp.public_b64(), nonce.as_bytes(), &sig).unwrap();
    }

    #[test]
    fn verify_wrong_key_fails() {
        let kp = KeyPair::generate();
        let other = KeyPair::generate();
        let msg = b"challenge";
        let sig = kp.sign_b64(msg);
        assert!(verify_b64(&other.public_b64(), msg, &sig).is_err());
    }

    #[test]
    fn verify_tampered_message_fails() {
        let kp = KeyPair::generate();
        let sig = kp.sign_b64(b"original");
        assert!(verify_b64(&kp.public_b64(), b"tampered", &sig).is_err());
    }

    #[test]
    fn keypair_bytes_roundtrip() {
        let kp = KeyPair::generate();
        let restored = KeyPair::from_bytes(&kp.to_bytes());
        assert_eq!(kp.public_b64(), restored.public_b64());
    }
}
