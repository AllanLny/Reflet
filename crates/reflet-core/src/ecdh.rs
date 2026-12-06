//! secp256k1 key exchange used by the PSN session handshake.
//!
//! The wire "signature" is not ECDSA: both sides prove possession of the
//! handshake key by sending `HMAC-SHA256(handshake_key, public_key)`. The
//! shared secret is the raw X coordinate of the ECDH point, not the hashed
//! libsecp256k1 default.

use secp256k1::ecdh::shared_secret_point;
use secp256k1::{PublicKey, SecretKey};

use crate::crypto::{hmac_sha256, hmac_sha256_verify};

/// Shared secret size.
pub const ECDH_SECRET_SIZE: usize = 32;
/// Uncompressed SEC1 public key size.
pub const ECDH_PUBLIC_KEY_SIZE: usize = 65;
/// Handshake key size.
pub const HANDSHAKE_KEY_SIZE: usize = 16;

/// ECDH failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EcdhError {
    /// The OS random source failed or produced no usable scalar.
    KeyGeneration,
    /// The remote public key could not be parsed.
    InvalidRemoteKey,
    /// The remote HMAC signature did not match.
    SignatureMismatch,
    /// The handshake key has the wrong size.
    InvalidHandshakeKey,
}

/// Local secp256k1 key pair.
pub struct Ecdh {
    secret: SecretKey,
    public_key: Vec<u8>,
}

impl Ecdh {
    /// Generates a fresh key pair from the OS random source.
    pub fn generate() -> Result<Self, EcdhError> {
        loop {
            let mut bytes = [0_u8; 32];
            getrandom::fill(&mut bytes).map_err(|_| EcdhError::KeyGeneration)?;
            if let Ok(secret) = SecretKey::from_secret_bytes(bytes) {
                let public_key = PublicKey::from_secret_key(&secret)
                    .serialize_uncompressed()
                    .to_vec();
                return Ok(Self { secret, public_key });
            }
        }
    }

    /// Uncompressed SEC1 public key.
    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    /// HMAC signature over our public key.
    pub fn sign(&self, handshake_key: &[u8]) -> Vec<u8> {
        hmac_sha256(handshake_key, &self.public_key)
    }

    /// Verifies the remote signature and derives the raw-X shared secret.
    pub fn derive_secret(
        &self,
        remote_public_key: &[u8],
        handshake_key: &[u8],
        remote_signature: &[u8],
    ) -> Result<Vec<u8>, EcdhError> {
        if handshake_key.len() != HANDSHAKE_KEY_SIZE {
            return Err(EcdhError::InvalidHandshakeKey);
        }
        if !hmac_sha256_verify(handshake_key, remote_public_key, remote_signature) {
            return Err(EcdhError::SignatureMismatch);
        }
        let remote =
            PublicKey::from_slice(remote_public_key).map_err(|_| EcdhError::InvalidRemoteKey)?;
        let point = shared_secret_point(&remote, &self.secret);
        Ok(point[..ECDH_SECRET_SIZE].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_derive_the_same_secret() {
        let handshake_key = [0x42_u8; HANDSHAKE_KEY_SIZE];
        let first = Ecdh::generate().expect("first key");
        let second = Ecdh::generate().expect("second key");
        assert_eq!(first.public_key().len(), ECDH_PUBLIC_KEY_SIZE);

        let first_secret = first
            .derive_secret(
                second.public_key(),
                &handshake_key,
                &second.sign(&handshake_key),
            )
            .expect("first secret");
        let second_secret = second
            .derive_secret(
                first.public_key(),
                &handshake_key,
                &first.sign(&handshake_key),
            )
            .expect("second secret");
        assert_eq!(first_secret, second_secret);
        assert_eq!(first_secret.len(), ECDH_SECRET_SIZE);
    }

    #[test]
    fn bad_signature_or_handshake_key_is_rejected() {
        let first = Ecdh::generate().expect("first");
        let second = Ecdh::generate().expect("second");
        let handshake_key = [0x11_u8; HANDSHAKE_KEY_SIZE];
        assert_eq!(
            first.derive_secret(second.public_key(), &handshake_key, &[0_u8; 32]),
            Err(EcdhError::SignatureMismatch)
        );
        assert_eq!(
            first.derive_secret(second.public_key(), &[0_u8; 8], &second.sign(&[0_u8; 8])),
            Err(EcdhError::InvalidHandshakeKey)
        );
        assert_eq!(
            first.derive_secret(&[0_u8; 65], &handshake_key, &[0_u8; 32]),
            Err(EcdhError::SignatureMismatch)
        );
    }

    #[test]
    fn signature_is_hmac_over_the_public_key() {
        let handshake_key = [0x33_u8; HANDSHAKE_KEY_SIZE];
        let ecdh = Ecdh::generate().expect("key");
        assert_eq!(
            ecdh.sign(&handshake_key),
            hmac_sha256(&handshake_key, ecdh.public_key())
        );
    }
}
