//! Helpers shared by the driver tests.
#![allow(dead_code)]

use std::time::Duration;

use borax_core::crypto::{Identity, PeerId, SoftwareIdentity};
use borax_network::discovery::PeerAddress;
use borax_network::driver::{
    CommandSender, EventReceiver, EventSender, NetworkCommand, NetworkEvent,
};
use borax_network::hello::{LocalNode, PeerInfo, PeerRole};
use borax_network::wire::{Request, Response, Status};

pub const GENESIS: [u8; 32] = [9u8; 32];
const WAIT: Duration = Duration::from_secs(20);

pub fn identity(seed: u8) -> SoftwareIdentity {
    SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
}

pub fn local_node() -> LocalNode {
    LocalNode::new(GENESIS, PeerRole::Node)
}

/// The application's end of a running driver.
pub struct Node {
    pub peer: PeerId,
    pub commands: CommandSender,
    pub events: EventReceiver,
}

/// Channels for one driver: what the test keeps, and what the driver's
/// `run` takes.
pub fn node(
    identity: &SoftwareIdentity,
) -> (Node, borax_network::driver::CommandReceiver, EventSender) {
    let (commands, command_receiver) = async_channel::bounded(16);
    let (event_sender, events) = async_channel::bounded(16);
    (
        Node {
            peer: identity.peer_id(),
            commands,
            events,
        },
        command_receiver,
        event_sender,
    )
}

impl Node {
    async fn next(&self) -> NetworkEvent {
        tokio::time::timeout(WAIT, self.events.recv())
            .await
            .expect("timed out waiting for a network event")
            .expect("driver stopped")
    }

    /// The next event other than the driver reporting its own addresses.
    pub async fn event(&self) -> NetworkEvent {
        loop {
            match self.next().await {
                NetworkEvent::LocalAddress { .. } => {}
                event => return event,
            }
        }
    }

    /// The next event, which must be the driver reporting an address it
    /// can be reached at. Drivers report these before anything else.
    pub async fn local_address(&self) -> PeerAddress {
        match self.next().await {
            NetworkEvent::LocalAddress { address } => address,
            other => panic!("expected a local address, got {other:?}"),
        }
    }

    /// Tells the driver to dial `address` and waits for both sides to see
    /// the connection.
    pub async fn dial(&self, address: PeerAddress, other: &Node) {
        self.send(NetworkCommand::Dial { address }).await;
        assert_eq!(self.connected().await.peer, other.peer);
        assert_eq!(other.connected().await.peer, self.peer);
    }

    pub async fn connected(&self) -> PeerInfo {
        match self.event().await {
            NetworkEvent::PeerConnected { info } => info,
            other => panic!("expected a connection, got {other:?}"),
        }
    }

    pub async fn disconnected(&self) -> PeerId {
        match self.event().await {
            NetworkEvent::PeerDisconnected { peer } => peer,
            other => panic!("expected a disconnection, got {other:?}"),
        }
    }

    pub async fn send(&self, command: NetworkCommand) {
        self.commands.send(command).await.expect("driver stopped");
    }
}

fn status(height: u64) -> Status {
    Status {
        genesis_hash: GENESIS,
        head_height: height,
        head_hash: [3u8; 32],
        head_slot: height,
        finalized_height: 0,
        earliest_height: 0,
    }
}

/// `from` asks `to` for its status and checks the answer that comes back.
pub async fn round_trip(from: &Node, to: &Node, height: u64) {
    from.send(NetworkCommand::Request {
        peer: to.peer,
        id: height,
        request: Request::Status,
    })
    .await;

    let inbound = match to.event().await {
        NetworkEvent::Request {
            peer,
            id,
            request: Request::Status,
        } => {
            assert_eq!(peer, from.peer);
            id
        }
        other => panic!("expected a status request, got {other:?}"),
    };
    to.send(NetworkCommand::Respond {
        peer: from.peer,
        id: inbound,
        response: Response::Status(status(height)),
    })
    .await;

    match from.event().await {
        NetworkEvent::Response { peer, id, response } => {
            assert_eq!(peer, to.peer);
            assert_eq!(id, height);
            assert_eq!(response, Response::Status(status(height)));
        }
        other => panic!("expected a response, got {other:?}"),
    }
}

/// Runs the checks every pair of connected drivers must pass: both sides
/// see the other's chain identity, requests work in both directions and
/// concurrently, and a disconnect is reported on both sides.
pub async fn exercise(a: &Node, b: &Node) {
    let seen_by_a = a.connected().await;
    let seen_by_b = b.connected().await;
    assert_eq!(seen_by_a.peer, b.peer);
    assert_eq!(seen_by_b.peer, a.peer);
    assert_eq!(seen_by_a.role, PeerRole::Node);

    round_trip(a, b, 1).await;
    round_trip(b, a, 2).await;

    // Both sides ask at the same moment.
    for (from, to, id) in [(a, b, 10u64), (b, a, 11u64)] {
        from.send(NetworkCommand::Request {
            peer: to.peer,
            id,
            request: Request::Status,
        })
        .await;
    }
    for (node, other, height) in [(a, b, 11u64), (b, a, 10u64)] {
        let NetworkEvent::Request { peer, id, .. } = node.event().await else {
            panic!("expected a request");
        };
        assert_eq!(peer, other.peer);
        node.send(NetworkCommand::Respond {
            peer,
            id,
            response: Response::Status(status(height)),
        })
        .await;
    }
    for (node, id) in [(a, 10u64), (b, 11u64)] {
        match node.event().await {
            NetworkEvent::Response {
                id: answered,
                response,
                ..
            } => {
                assert_eq!(answered, id);
                assert_eq!(response, Response::Status(status(id)));
            }
            other => panic!("expected a response, got {other:?}"),
        }
    }

    // A request to someone who is not connected fails straight away.
    a.send(NetworkCommand::Request {
        peer: [0u8; 32],
        id: 99,
        request: Request::Status,
    })
    .await;
    assert!(matches!(
        a.event().await,
        NetworkEvent::RequestFailed { id: 99, .. }
    ));

    a.send(NetworkCommand::Disconnect { peer: b.peer }).await;
    assert_eq!(a.disconnected().await, b.peer);
    assert_eq!(b.disconnected().await, a.peer);
}
