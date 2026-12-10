//! The identity a lite node uses on the transport.

use libp2p_identity::{PeerId, PublicKey, ecdsa};

use rust_proof_core::crypto::Identity;

use super::noise::{self, NoiseHandshakePayload, STATIC_KEY_DOMAIN};
use crate::error::NetworkError;

/// Everything the lite stack needs to prove who it is on a connection.
///
/// A lite node uses its chain key as its libp2p key as well: both are P-256
/// ECDSA, so a device with one hardware-held key needs no second key and no
/// storage for it. The key is used once, here, to sign a freshly generated
/// Noise static key; every later handshake reuses that signature.
pub struct LiteIdentity {
    peer_id: PeerId,
    public_key: Vec<u8>,
    pub(super) noise_private: Vec<u8>,
    #[cfg_attr(not(test), allow(dead_code))]
    noise_public: Vec<u8>,
    noise_signature: Vec<u8>,
}

impl LiteIdentity {
    /// Derives the transport identity from the chain `identity`. Signs one
    /// message with it.
    pub fn new(identity: &dyn Identity) -> Result<Self, NetworkError> {
        let config = |message: &str| NetworkError::Config(message.into());

        let public_key = ecdsa::PublicKey::try_from_bytes(&identity.public_key_bytes())
            .map(PublicKey::from)
            .map_err(|_| config("chain key is not a valid P-256 point"))?;
        let keypair = noise::generate_static_keypair()?;

        let signed = [STATIC_KEY_DOMAIN.as_bytes(), &keypair.public].concat();
        let signature = identity
            .sign(&signed)
            .map_err(|_| config("could not sign the noise static key"))?;

        Ok(Self {
            peer_id: public_key.to_peer_id(),
            public_key: public_key.encode_protobuf(),
            noise_private: keypair.private,
            noise_public: keypair.public,
            noise_signature: der_signature(&signature.to_bytes()),
        })
    }

    /// The libp2p peer id other nodes see for this one.
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    pub(super) fn payload(&self) -> NoiseHandshakePayload {
        NoiseHandshakePayload {
            identity_key: self.public_key.clone(),
            identity_sig: self.noise_signature.clone(),
            extensions: None,
        }
    }
}

/// Encodes a raw `r || s` ECDSA signature as ASN.1 DER, which is the form
/// libp2p expects.
fn der_signature(raw: &[u8]) -> Vec<u8> {
    fn integer(bytes: &[u8], out: &mut Vec<u8>) {
        let start = bytes
            .iter()
            .position(|b| *b != 0)
            .unwrap_or(bytes.len() - 1);
        let digits = &bytes[start..];
        // A leading one bit would make the number negative; pad it.
        let pad = digits[0] & 0x80 != 0;
        out.push(0x02);
        out.push((digits.len() + usize::from(pad)) as u8);
        if pad {
            out.push(0);
        }
        out.extend_from_slice(digits);
    }

    let (r, s) = raw.split_at(raw.len() / 2);
    let mut body = Vec::with_capacity(raw.len() + 6);
    integer(r, &mut body);
    integer(s, &mut body);

    let mut der = Vec::with_capacity(body.len() + 2);
    der.push(0x30);
    der.push(body.len() as u8);
    der.extend_from_slice(&body);
    der
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_proof_core::crypto::SoftwareIdentity;

    #[test]
    fn noise_signature_verifies_as_a_libp2p_signature() {
        for seed in 1..=20u8 {
            let chain = SoftwareIdentity::from_bytes(&[seed; 32]).unwrap();
            let identity = LiteIdentity::new(&chain).unwrap();

            let payload = identity.payload();
            let public_key = PublicKey::try_decode_protobuf(&payload.identity_key).unwrap();
            assert_eq!(public_key.to_peer_id(), identity.peer_id());

            let signed = [STATIC_KEY_DOMAIN.as_bytes(), &identity.noise_public].concat();
            assert!(public_key.verify(&signed, &payload.identity_sig));
        }
    }

    #[test]
    fn der_encoding_handles_high_bits_and_leading_zeros() {
        let mut raw = [0u8; 64];
        raw[0] = 0x80;
        raw[63] = 0x01;
        assert_eq!(
            der_signature(&raw)[..6],
            [0x30, 0x26, 0x02, 0x21, 0x00, 0x80]
        );
        let der = der_signature(&raw);
        assert_eq!(der[der.len() - 3..], [0x02, 0x01, 0x01]);
    }
}
