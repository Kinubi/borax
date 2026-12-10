//! Keys, signatures and hashing.
//!
//! Accounts and validators are identified by P-256 (secp256r1) public keys.
//! P-256 was chosen because common microcontrollers, including the ESP32
//! family, can hold such a key in hardware and sign with it without exposing
//! the secret to firmware.

use alloc::vec::Vec;
use serde::{Deserialize, Deserializer, Serializer, de::Error as DeError};
use sha2::{Digest, Sha256};

use crate::errors::CryptoError;

pub use p256::ecdsa::signature::{Signer, Verifier};
pub use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
pub use p256::elliptic_curve::Generate;

/// A SHA-256 digest.
pub type Hash = [u8; 32];

/// Length of a SEC1 compressed P-256 public key.
pub const PUBLIC_KEY_SIZE: usize = 33;

/// A SEC1 compressed P-256 public key. This is the on-chain account address.
pub type PublicKeyBytes = [u8; PUBLIC_KEY_SIZE];

/// Transport-independent identifier of a node: a hash of its public key.
///
/// Network transports have their own peer identifiers (a libp2p `PeerId`, an
/// iroh endpoint id). The node engine only ever sees this one.
pub type PeerId = [u8; 32];

/// Plain SHA-256.
pub fn sha256(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// Domain-separated SHA-256.
///
/// Every hash that feeds consensus uses a distinct `tag`, so bytes hashed for
/// one purpose (say, a transaction signature) can never be replayed as
/// another (say, a block header).
pub fn tagged_hash(tag: &str, parts: &[&[u8]]) -> Hash {
    let tag_hash = Sha256::digest(tag.as_bytes());
    let mut hasher = Sha256::new();
    hasher.update(tag_hash);
    hasher.update(tag_hash);
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

pub fn verifying_key_to_bytes(key: &VerifyingKey) -> PublicKeyBytes {
    let encoded = key.to_sec1_point(true);
    let mut bytes = [0u8; PUBLIC_KEY_SIZE];
    bytes.copy_from_slice(encoded.as_bytes());
    bytes
}

pub fn verifying_key_from_bytes(bytes: &PublicKeyBytes) -> Result<VerifyingKey, CryptoError> {
    VerifyingKey::from_sec1_bytes(bytes).map_err(|_| CryptoError::InvalidPublicKey)
}

pub fn signing_key_from_bytes(bytes: &[u8; 32]) -> Result<SigningKey, CryptoError> {
    SigningKey::from_slice(bytes).map_err(|_| CryptoError::InvalidSecretKey)
}

/// Derives a node's [`PeerId`] from its public key.
pub fn peer_id_from_public_key(key: &PublicKeyBytes) -> PeerId {
    tagged_hash("rust-proof/peer-id", &[key])
}

/// Something that can sign on behalf of one account.
///
/// Block production, transaction signing and the network handshake all take
/// an `&dyn Identity`, so the secret key can live in software
/// ([`SoftwareIdentity`]) or behind a hardware boundary such as an eFuse key
/// block.
pub trait Identity {
    fn verifying_key(&self) -> VerifyingKey;

    /// Signs `message` with ECDSA over SHA-256.
    fn sign(&self, message: &[u8]) -> Result<Signature, CryptoError>;

    fn public_key_bytes(&self) -> PublicKeyBytes {
        verifying_key_to_bytes(&self.verifying_key())
    }

    fn peer_id(&self) -> PeerId {
        peer_id_from_public_key(&self.public_key_bytes())
    }
}

/// An [`Identity`] backed by a secret key held in memory.
#[derive(Clone)]
pub struct SoftwareIdentity {
    signing_key: SigningKey,
}

impl SoftwareIdentity {
    pub fn new(signing_key: SigningKey) -> Self {
        Self { signing_key }
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, CryptoError> {
        signing_key_from_bytes(bytes).map(Self::new)
    }

    /// The raw secret scalar, for persisting the key.
    pub fn secret_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes().into()
    }
}

impl Identity for SoftwareIdentity {
    fn verifying_key(&self) -> VerifyingKey {
        *self.signing_key.verifying_key()
    }

    fn sign(&self, message: &[u8]) -> Result<Signature, CryptoError> {
        Ok(self.signing_key.sign(message))
    }
}

/// Serde adapter for a [`VerifyingKey`]: its 33 compressed bytes in binary
/// formats, and the hex of those bytes in text formats such as JSON.
pub mod serde_verifying_key {
    use super::*;
    use alloc::string::String;

    pub fn serialize<S>(key: &VerifyingKey, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let bytes = verifying_key_to_bytes(key);
        if serializer.is_human_readable() {
            serializer.serialize_str(&crate::hex::encode(&bytes))
        } else {
            serializer.serialize_bytes(&bytes)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<VerifyingKey, D::Error>
    where
        D: Deserializer<'de>,
    {
        let expected = "33-byte compressed P-256 public key";
        let key_bytes: PublicKeyBytes = if deserializer.is_human_readable() {
            let text = String::deserialize(deserializer)?;
            crate::hex::decode_array(&text).ok_or_else(|| {
                D::Error::invalid_value(serde::de::Unexpected::Str(&text), &expected)
            })?
        } else {
            let bytes = Vec::<u8>::deserialize(deserializer)?;
            let len = bytes.len();
            bytes
                .try_into()
                .map_err(|_| D::Error::invalid_length(len, &expected))?
        };

        verifying_key_from_bytes(&key_bytes)
            .map_err(|_| D::Error::custom("invalid P-256 public key"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_hash_separates_domains() {
        assert_ne!(tagged_hash("a", &[b"x"]), tagged_hash("b", &[b"x"]));
        assert_eq!(tagged_hash("a", &[b"xy"]), tagged_hash("a", &[b"x", b"y"]));
    }

    #[test]
    fn software_identity_round_trips_and_signs() {
        let identity = SoftwareIdentity::from_bytes(&[9u8; 32]).unwrap();
        let restored = SoftwareIdentity::from_bytes(&identity.secret_bytes()).unwrap();
        assert_eq!(identity.public_key_bytes(), restored.public_key_bytes());

        let signature = identity.sign(b"message").unwrap();
        identity
            .verifying_key()
            .verify(b"message", &signature)
            .unwrap();
        assert!(
            identity
                .verifying_key()
                .verify(b"other", &signature)
                .is_err()
        );
    }
}
