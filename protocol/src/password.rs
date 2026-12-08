//! Argon2id password hashing for relay user accounts.

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};

use crate::{Error, Result};

/// Hash a password with Argon2id (argon2 crate defaults: m=19 MiB, t=2,
/// p=1, random 16-byte salt).
pub fn hash(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| Error::Crypto(format!("hash failed: {e}")))?;
    Ok(hash.to_string())
}

/// Verify a password against a stored PHC hash string.
pub fn verify(password: &str, hash: &str) -> Result<()> {
    let parsed =
        PasswordHash::new(hash).map_err(|e| Error::Crypto(format!("invalid stored hash: {e}")))?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| Error::Auth("password mismatch".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_verify_roundtrip() {
        let h = hash("correct horse battery staple").unwrap();
        assert!(h.starts_with("$argon2id$"));
        verify("correct horse battery staple", &h).unwrap();
    }

    #[test]
    fn wrong_password_fails() {
        let h = hash("hunter2").unwrap();
        assert!(verify("hunter3", &h).is_err());
    }

    #[test]
    fn salts_differ() {
        let a = hash("same").unwrap();
        let b = hash("same").unwrap();
        assert_ne!(a, b);
        verify("same", &a).unwrap();
        verify("same", &b).unwrap();
    }
}
