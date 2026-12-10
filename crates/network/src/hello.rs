//! The handshake that turns a transport connection into a peer.
//!
//! Transports authenticate their own identifiers: a libp2p `PeerId`, an iroh
//! endpoint id. The chain identifies participants by P-256 account keys. The
//! hello message binds the two: a node signs a statement containing its
//! account key *and* the transport identifier the other side has already
//! authenticated. A hello recorded on one connection is therefore useless on
//! any other.
//!
//! The side that opened the connection sends [`NodeHello`]; the other side
//! answers with [`HelloResponse`]. Both run [`verify`] on what they receive.

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use rust_proof_core::crypto::{
    Hash, Identity, PeerId, Signature, Verifier, VerifyingKey, peer_id_from_public_key,
    tagged_hash, verifying_key_to_bytes,
};
use rust_proof_core::errors::CryptoError;

use crate::wire::{DEFAULT_MAX_BLOCKS_PER_RESPONSE, DEFAULT_MAX_FRAME_LEN};

/// Version of the handshake and request protocol.
pub const PROTOCOL_VERSION: u16 = 1;

/// What a peer is on the network for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerRole {
    /// Follows the chain, serves blocks and relays gossip.
    Node,
    /// Only asks questions and submits transactions, for example a wallet.
    /// Nodes never send requests to clients.
    Client,
}

/// What the local side tells every peer about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalNode {
    /// Hash of the genesis block. Peers on another chain are refused.
    pub genesis_hash: Hash,
    pub role: PeerRole,
    /// Largest frame the local side is willing to receive.
    pub max_frame_len: u32,
    /// Most blocks the local side wants in one response.
    pub max_blocks_per_response: u16,
}

impl LocalNode {
    pub fn new(genesis_hash: Hash, role: PeerRole) -> Self {
        Self {
            genesis_hash,
            role,
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_blocks_per_response: DEFAULT_MAX_BLOCKS_PER_RESPONSE,
        }
    }
}

/// A signed statement of who a node is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeHello {
    pub version: u16,
    pub genesis_hash: Hash,
    #[serde(with = "rust_proof_core::crypto::serde_verifying_key")]
    pub public_key: VerifyingKey,
    /// The sender's identifier on the transport carrying this hello.
    pub transport_id: Vec<u8>,
    pub role: PeerRole,
    pub max_frame_len: u32,
    pub max_blocks_per_response: u16,
    pub signature: Signature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelloResponse {
    Accepted(NodeHello),
    Rejected(HelloReject),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelloReject {
    VersionMismatch,
    /// The peer follows a different chain.
    WrongChain,
    /// The hello names a transport identifier other than the one the
    /// connection was authenticated with.
    TransportMismatch,
    InvalidSignature,
    /// The peer is the local node.
    SelfConnection,
    /// The local node already has as many peers as it accepts.
    TooManyPeers,
    /// The same chain key is already connected under another transport
    /// identifier.
    AlreadyConnected,
}

/// A peer whose hello has been verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    /// How the peer is named in commands and events. For a node this is
    /// derived from its chain key alone, so it is the same on every
    /// connection and every transport. For a client it is derived from the
    /// key and the transport identifier, so it is unique to the connection.
    pub peer: PeerId,
    /// The chain key the peer proved it holds.
    pub public_key: VerifyingKey,
    pub role: PeerRole,
    /// Largest frame the peer accepts.
    pub max_frame_len: u32,
    /// Most blocks the peer wants in one response.
    pub max_blocks_per_response: u16,
}

fn transcript(
    version: u16,
    genesis_hash: &Hash,
    public_key: &VerifyingKey,
    transport_id: &[u8],
    role: PeerRole,
    max_frame_len: u32,
    max_blocks_per_response: u16,
) -> Hash {
    tagged_hash(
        "rust-proof/hello",
        &[
            &version.to_be_bytes(),
            genesis_hash,
            &verifying_key_to_bytes(public_key),
            &(transport_id.len() as u64).to_be_bytes(),
            transport_id,
            &[match role {
                PeerRole::Node => 0,
                PeerRole::Client => 1,
            }],
            &max_frame_len.to_be_bytes(),
            &max_blocks_per_response.to_be_bytes(),
        ],
    )
}

/// Builds the local hello for a connection on which the local side is known
/// to the peer as `transport_id`.
pub fn build(
    identity: &dyn Identity,
    local: &LocalNode,
    transport_id: &[u8],
) -> Result<NodeHello, CryptoError> {
    let public_key = identity.verifying_key();
    let digest = transcript(
        PROTOCOL_VERSION,
        &local.genesis_hash,
        &public_key,
        transport_id,
        local.role,
        local.max_frame_len,
        local.max_blocks_per_response,
    );
    Ok(NodeHello {
        version: PROTOCOL_VERSION,
        genesis_hash: local.genesis_hash,
        public_key,
        transport_id: transport_id.to_vec(),
        role: local.role,
        max_frame_len: local.max_frame_len,
        max_blocks_per_response: local.max_blocks_per_response,
        signature: identity.sign(&digest)?,
    })
}

/// Verifies a received hello.
///
/// `authenticated_transport_id` is the identifier the transport itself has
/// proven for the remote side, and `local_peer` the local node's own
/// [`PeerId`].
pub fn verify(
    hello: &NodeHello,
    local: &LocalNode,
    local_peer: &PeerId,
    authenticated_transport_id: &[u8],
) -> Result<PeerInfo, HelloReject> {
    if hello.version != PROTOCOL_VERSION {
        return Err(HelloReject::VersionMismatch);
    }
    if hello.genesis_hash != local.genesis_hash {
        return Err(HelloReject::WrongChain);
    }
    if hello.transport_id != authenticated_transport_id {
        return Err(HelloReject::TransportMismatch);
    }

    let digest = transcript(
        hello.version,
        &hello.genesis_hash,
        &hello.public_key,
        &hello.transport_id,
        hello.role,
        hello.max_frame_len,
        hello.max_blocks_per_response,
    );
    hello
        .public_key
        .verify(&digest, &hello.signature)
        .map_err(|_| HelloReject::InvalidSignature)?;

    let key = verifying_key_to_bytes(&hello.public_key);
    let peer = match hello.role {
        PeerRole::Node => {
            let peer = peer_id_from_public_key(&key);
            // Only a node meeting its own key as another node is a
            // self-connection; a client with the node's key is expected.
            if local.role == PeerRole::Node && peer == *local_peer {
                return Err(HelloReject::SelfConnection);
            }
            peer
        }
        // A wallet may well hold the same key as the node it talks to, and
        // one key may be open in several wallets at once. Clients are
        // therefore named per connection rather than per key.
        PeerRole::Client => tagged_hash("rust-proof/client", &[&key, &hello.transport_id]),
    };

    Ok(PeerInfo {
        peer,
        public_key: hello.public_key,
        role: hello.role,
        max_frame_len: hello.max_frame_len,
        max_blocks_per_response: hello.max_blocks_per_response,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_proof_core::crypto::SoftwareIdentity;

    fn setup() -> (SoftwareIdentity, SoftwareIdentity, LocalNode) {
        (
            SoftwareIdentity::from_bytes(&[1u8; 32]).unwrap(),
            SoftwareIdentity::from_bytes(&[2u8; 32]).unwrap(),
            LocalNode::new([7u8; 32], PeerRole::Node),
        )
    }

    #[test]
    fn valid_hello_is_accepted() {
        let (alice, bob, local) = setup();
        let hello = build(&alice, &local, b"alice-transport").unwrap();
        let info = verify(&hello, &local, &bob.peer_id(), b"alice-transport").unwrap();
        assert_eq!(info.peer, alice.peer_id());
        assert_eq!(info.role, PeerRole::Node);
    }

    #[test]
    fn hello_cannot_be_replayed_on_another_connection() {
        let (alice, bob, local) = setup();
        let hello = build(&alice, &local, b"alice-transport").unwrap();
        assert_eq!(
            verify(&hello, &local, &bob.peer_id(), b"mallory-transport"),
            Err(HelloReject::TransportMismatch)
        );

        // Rewriting the transport id breaks the signature.
        let mut forged = hello;
        forged.transport_id = b"mallory-transport".to_vec();
        assert_eq!(
            verify(&forged, &local, &bob.peer_id(), b"mallory-transport"),
            Err(HelloReject::InvalidSignature)
        );
    }

    #[test]
    fn other_chains_and_self_are_refused() {
        let (alice, bob, local) = setup();
        let hello = build(&alice, &local, b"t").unwrap();

        let other_chain = LocalNode::new([8u8; 32], PeerRole::Node);
        assert_eq!(
            verify(&hello, &other_chain, &bob.peer_id(), b"t"),
            Err(HelloReject::WrongChain)
        );
        assert_eq!(
            verify(&hello, &local, &alice.peer_id(), b"t"),
            Err(HelloReject::SelfConnection)
        );
    }

    #[test]
    fn tampered_fields_break_the_signature() {
        let (alice, bob, local) = setup();
        let mut hello = build(&alice, &local, b"t").unwrap();
        hello.role = PeerRole::Client;
        assert_eq!(
            verify(&hello, &local, &bob.peer_id(), b"t"),
            Err(HelloReject::InvalidSignature)
        );
    }

    #[test]
    fn a_client_may_share_the_nodes_key() {
        let (alice, _, _) = setup();
        let node = LocalNode::new([7u8; 32], PeerRole::Node);
        let client = LocalNode::new([7u8; 32], PeerRole::Client);

        // The same key as a node is a self-connection.
        let as_node = build(&alice, &node, b"t1").unwrap();
        assert_eq!(
            verify(&as_node, &node, &alice.peer_id(), b"t1"),
            Err(HelloReject::SelfConnection)
        );

        // As a client it is welcome, under a name of its own per connection.
        let first = build(&alice, &client, b"t1").unwrap();
        let second = build(&alice, &client, b"t2").unwrap();
        let first = verify(&first, &node, &alice.peer_id(), b"t1").unwrap();
        let second = verify(&second, &node, &alice.peer_id(), b"t2").unwrap();
        assert_eq!(first.role, PeerRole::Client);
        assert_eq!(first.public_key, alice.verifying_key());
        assert_ne!(first.peer, alice.peer_id());
        assert_ne!(first.peer, second.peer);

        // And the client accepts the node's answer.
        let from_node = build(&alice, &node, b"n").unwrap();
        let seen = verify(&from_node, &client, &alice.peer_id(), b"n").unwrap();
        assert_eq!(seen.peer, alice.peer_id());
    }
}
