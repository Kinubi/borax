//! The contract between a transport and whatever sits on top of it.
//!
//! A transport driver is a future that owns its sockets. It takes
//! [`NetworkCommand`]s from one channel and reports [`NetworkEvent`]s on
//! another. Peers are always named by their chain-level
//! [`PeerId`]; the driver keeps the mapping to its own transport identifiers
//! private. Because every driver speaks this same
//! contract, a node can run several at once (see `MultiNetwork` with the
//! `std` feature) and neither the node engine nor a wallet needs to know
//! which transport a peer arrived on.

use borax_core::crypto::PeerId;

use crate::discovery::PeerAddress;
use crate::hello::PeerInfo;
use crate::wire::{Request, Response};

/// Instructions for a transport driver.
#[derive(Debug, Clone)]
pub enum NetworkCommand {
    /// Send `request` to `peer`. The driver answers with
    /// [`NetworkEvent::Response`] or [`NetworkEvent::RequestFailed`] carrying
    /// the same `id`. Ids are chosen by the caller.
    Request {
        peer: PeerId,
        id: u64,
        request: Request,
    },
    /// Answer the inbound request the driver reported with `id`.
    Respond {
        peer: PeerId,
        id: u64,
        response: Response,
    },
    /// Close every connection to `peer`.
    Disconnect { peer: PeerId },
    /// Try once to connect to `address`. A driver ignores addresses that
    /// belong to another transport. Nothing is reported on failure; on
    /// success a [`NetworkEvent::PeerConnected`] follows as for any other
    /// connection.
    Dial { address: PeerAddress },
}

/// What a transport driver reports.
#[derive(Debug, Clone)]
pub enum NetworkEvent {
    /// A connection completed the hello handshake.
    PeerConnected {
        info: PeerInfo,
    },
    PeerDisconnected {
        peer: PeerId,
    },
    /// `peer` sent a request. Answer it with [`NetworkCommand::Respond`] and
    /// the same `id`. Ids are chosen by the driver.
    Request {
        peer: PeerId,
        id: u64,
        request: Request,
    },
    /// The answer to an earlier [`NetworkCommand::Request`].
    Response {
        peer: PeerId,
        id: u64,
        response: Response,
    },
    /// An earlier [`NetworkCommand::Request`] will not be answered: the peer
    /// is gone, timed out or sent garbage.
    RequestFailed {
        peer: PeerId,
        id: u64,
    },
    /// The driver accepts connections at `address`. Reported once per
    /// address, so that the node can tell its peers where to find it.
    LocalAddress {
        address: PeerAddress,
    },
}

/// Sending half of a driver's command channel.
pub type CommandSender = async_channel::Sender<NetworkCommand>;
/// Receiving half of a driver's command channel.
pub type CommandReceiver = async_channel::Receiver<NetworkCommand>;
/// Sending half of a driver's event channel.
pub type EventSender = async_channel::Sender<NetworkEvent>;
/// Receiving half of a driver's event channel.
pub type EventReceiver = async_channel::Receiver<NetworkEvent>;
