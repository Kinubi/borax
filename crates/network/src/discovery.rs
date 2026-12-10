//! How nodes tell each other where they can be reached.
//!
//! A node publishes a [`PeerRecord`]: the list of addresses it accepts
//! connections on, signed with its chain key. Records are handed from node
//! to node with [`Request::Peers`](crate::wire::Request::Peers), so a node
//! that knows one address on the network can learn the rest.
//!
//! Because a record is signed, a node passing it on cannot alter it, and a
//! node cannot be made to forget a peer's real addresses by someone who
//! does not hold that peer's key. Anyone can still create any number of
//! keys and records, so whoever keeps a list of records must bound it.
//!
//! An address names the transport it belongs to. A driver dials the
//! addresses of its own transport and ignores the rest, which is what lets
//! one list describe a network that runs over several transports at once.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use borax_core::crypto::{
    Identity, PeerId, Signature, Verifier, VerifyingKey, peer_id_from_public_key, tagged_hash,
    verifying_key_to_bytes,
};
use borax_core::errors::CryptoError;

/// [`PeerAddress::transport`] of addresses for the `libp2p` and
/// `libp2p-lite` drivers. The address is a multiaddr in text form, for
/// example `/ip4/203.0.113.7/tcp/4001/p2p/12D3Koo...`.
pub const TRANSPORT_LIBP2P: &str = "libp2p";
/// [`PeerAddress::transport`] of addresses for the `iroh` driver. The
/// address is an endpoint id, optionally followed by `@ip:port`.
pub const TRANSPORT_IROH: &str = "iroh";

/// Most addresses one record may carry.
pub const MAX_ADDRESSES_PER_RECORD: usize = 8;
/// Longest transport name, in bytes.
pub const MAX_TRANSPORT_LEN: usize = 16;
/// Longest address, in bytes.
pub const MAX_ADDRESS_LEN: usize = 128;
/// Most records in one answer to
/// [`Request::Peers`](crate::wire::Request::Peers).
pub const MAX_RECORDS_PER_RESPONSE: usize = 16;

/// One way of reaching a node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PeerAddress {
    /// Which transport the address is for: [`TRANSPORT_LIBP2P`],
    /// [`TRANSPORT_IROH`], or a name chosen by another transport.
    pub transport: String,
    /// The address, in whatever text form that transport uses.
    pub address: String,
}

impl PeerAddress {
    pub fn new(transport: impl Into<String>, address: impl Into<String>) -> Self {
        Self {
            transport: transport.into(),
            address: address.into(),
        }
    }

    fn within_limits(&self) -> bool {
        !self.transport.is_empty()
            && self.transport.len() <= MAX_TRANSPORT_LEN
            && !self.address.is_empty()
            && self.address.len() <= MAX_ADDRESS_LEN
    }
}

/// Why a [`PeerRecord`] was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordError {
    /// More addresses than [`MAX_ADDRESSES_PER_RECORD`], or an address or
    /// transport name that is empty or too long.
    OutOfBounds,
    InvalidSignature,
}

/// A node's addresses, signed with its chain key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRecord {
    #[serde(with = "borax_core::crypto::serde_verifying_key")]
    pub public_key: VerifyingKey,
    /// Orders records from the same node: a higher number replaces a lower
    /// one. Nodes use the unix time in milliseconds at signing.
    pub sequence: u64,
    pub addresses: Vec<PeerAddress>,
    pub signature: Signature,
}

fn transcript(
    public_key: &VerifyingKey,
    sequence: u64,
    addresses: &[PeerAddress],
) -> borax_core::crypto::Hash {
    let key = verifying_key_to_bytes(public_key);
    let sequence = sequence.to_be_bytes();
    let count = (addresses.len() as u64).to_be_bytes();
    let lengths: Vec<[u8; 16]> = addresses
        .iter()
        .map(|address| {
            let mut lengths = [0u8; 16];
            lengths[..8].copy_from_slice(&(address.transport.len() as u64).to_be_bytes());
            lengths[8..].copy_from_slice(&(address.address.len() as u64).to_be_bytes());
            lengths
        })
        .collect();

    let mut parts: Vec<&[u8]> = Vec::with_capacity(3 + addresses.len() * 3);
    parts.push(&key);
    parts.push(&sequence);
    parts.push(&count);
    for (address, lengths) in addresses.iter().zip(&lengths) {
        parts.push(lengths);
        parts.push(address.transport.as_bytes());
        parts.push(address.address.as_bytes());
    }
    tagged_hash("borax/peer-record", &parts)
}

impl PeerRecord {
    /// Signs a record for `identity`.
    pub fn sign(
        identity: &dyn Identity,
        sequence: u64,
        addresses: Vec<PeerAddress>,
    ) -> Result<Self, CryptoError> {
        let public_key = identity.verifying_key();
        let digest = transcript(&public_key, sequence, &addresses);
        Ok(Self {
            public_key,
            sequence,
            addresses,
            signature: identity.sign(&digest)?,
        })
    }

    /// The node this record describes.
    pub fn peer_id(&self) -> PeerId {
        peer_id_from_public_key(&verifying_key_to_bytes(&self.public_key))
    }

    /// Whether the record respects the size limits. Cheap; does not check
    /// the signature.
    pub fn within_limits(&self) -> bool {
        self.addresses.len() <= MAX_ADDRESSES_PER_RECORD
            && self.addresses.iter().all(PeerAddress::within_limits)
    }

    /// Checks the size limits and the signature.
    pub fn verify(&self) -> Result<(), RecordError> {
        if !self.within_limits() {
            return Err(RecordError::OutOfBounds);
        }
        let digest = transcript(&self.public_key, self.sequence, &self.addresses);
        self.public_key
            .verify(&digest, &self.signature)
            .map_err(|_| RecordError::InvalidSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;
    use borax_core::crypto::SoftwareIdentity;

    fn identity(seed: u8) -> SoftwareIdentity {
        SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
    }

    fn addresses() -> Vec<PeerAddress> {
        vec![
            PeerAddress::new(TRANSPORT_LIBP2P, "/ip4/192.0.2.1/tcp/4001"),
            PeerAddress::new(TRANSPORT_IROH, "abcdef"),
        ]
    }

    #[test]
    fn a_signed_record_verifies() {
        let identity = identity(1);
        let record = PeerRecord::sign(&identity, 7, addresses()).unwrap();
        assert_eq!(record.verify(), Ok(()));
        assert_eq!(record.peer_id(), identity.peer_id());
    }

    #[test]
    fn any_change_breaks_the_signature() {
        let record = PeerRecord::sign(&identity(1), 7, addresses()).unwrap();

        let mut changed = record.clone();
        changed.sequence = 8;
        assert_eq!(changed.verify(), Err(RecordError::InvalidSignature));

        let mut changed = record.clone();
        changed.addresses[0].address = "/ip4/192.0.2.2/tcp/4001".to_string();
        assert_eq!(changed.verify(), Err(RecordError::InvalidSignature));

        let mut changed = record.clone();
        changed.addresses.pop();
        assert_eq!(changed.verify(), Err(RecordError::InvalidSignature));

        let mut changed = record.clone();
        changed.public_key = identity(2).verifying_key();
        assert_eq!(changed.verify(), Err(RecordError::InvalidSignature));
    }

    #[test]
    fn moving_bytes_between_fields_breaks_the_signature() {
        let one = PeerRecord::sign(&identity(1), 1, vec![PeerAddress::new("ab", "c")]).unwrap();
        let mut other = one.clone();
        other.addresses = vec![PeerAddress::new("a", "bc")];
        assert_eq!(other.verify(), Err(RecordError::InvalidSignature));
    }

    #[test]
    fn oversized_records_are_refused() {
        let identity = identity(1);
        let many = vec![PeerAddress::new("x", "y"); MAX_ADDRESSES_PER_RECORD + 1];
        let record = PeerRecord::sign(&identity, 1, many).unwrap();
        assert_eq!(record.verify(), Err(RecordError::OutOfBounds));

        let long = vec![PeerAddress::new("x", "y".repeat(MAX_ADDRESS_LEN + 1))];
        let record = PeerRecord::sign(&identity, 1, long).unwrap();
        assert_eq!(record.verify(), Err(RecordError::OutOfBounds));

        let empty = vec![PeerAddress::new("", "y")];
        let record = PeerRecord::sign(&identity, 1, empty).unwrap();
        assert_eq!(record.verify(), Err(RecordError::OutOfBounds));
    }
}
