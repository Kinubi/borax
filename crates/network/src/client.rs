//! A small request helper for programs that only ask questions, such as a
//! wallet.
//!
//! A full node drives a transport through the raw
//! [`driver`](crate::driver) channels because it has to react to whatever
//! arrives. A client's needs are simpler: connect, send a request, wait for
//! the answer. [`Client`] wraps the same channels in that shape.
//!
//! Start any driver with a [`LocalNode`](crate::hello::LocalNode) whose
//! role is [`PeerRole::Client`], then hand
//! the application's ends of its channels to [`Client::new`].

use borax_core::crypto::{Hash, PeerId, VerifyingKey};
use borax_core::models::transaction::Transaction;

use crate::driver::{CommandSender, EventReceiver, NetworkCommand, NetworkEvent};
use crate::error::NetworkError;
use crate::hello::{PeerInfo, PeerRole};
use crate::wire::{AccountInfo, ErrorCode, RejectReason, Request, Response, Status};

/// Sends requests to nodes and waits for the answers, one at a time.
pub struct Client {
    commands: CommandSender,
    events: EventReceiver,
    peers: Vec<PeerInfo>,
    next_id: u64,
}

impl Client {
    pub fn new(commands: CommandSender, events: EventReceiver) -> Self {
        Self {
            commands,
            events,
            peers: Vec::new(),
            next_id: 1,
        }
    }

    /// Peers connected right now, as far as the client has heard.
    pub fn peers(&self) -> &[PeerInfo] {
        &self.peers
    }

    /// Waits until at least one full node is connected and returns it.
    ///
    /// This waits for as long as it takes; wrap it in a timeout if the
    /// caller should give up.
    pub async fn node(&mut self) -> Result<PeerInfo, NetworkError> {
        loop {
            if let Some(info) = self.peers.iter().find(|info| info.role == PeerRole::Node) {
                return Ok(info.clone());
            }
            let event = self.events.recv().await.map_err(|_| NetworkError::Closed)?;
            self.note(event).await?;
        }
    }

    /// Sends `request` to `peer` and waits for the response.
    ///
    /// The driver applies its request timeout, so this returns
    /// [`NetworkError::Timeout`] rather than waiting forever on a silent
    /// peer.
    pub async fn request(
        &mut self,
        peer: PeerId,
        request: Request,
    ) -> Result<Response, NetworkError> {
        let id = self.next_id;
        self.next_id += 1;
        self.commands
            .send(NetworkCommand::Request { peer, id, request })
            .await
            .map_err(|_| NetworkError::Closed)?;

        loop {
            match self.events.recv().await.map_err(|_| NetworkError::Closed)? {
                NetworkEvent::Response {
                    id: answered,
                    response,
                    ..
                } if answered == id => return Ok(response),
                NetworkEvent::RequestFailed { id: failed, .. } if failed == id => {
                    return Err(if self.peers.iter().any(|info| info.peer == peer) {
                        NetworkError::Timeout
                    } else {
                        NetworkError::UnknownPeer
                    });
                }
                other => self.note(other).await?,
            }
        }
    }

    /// Asks `peer` where its chain is.
    pub async fn status(&mut self, peer: PeerId) -> Result<Status, NetworkError> {
        match self.request(peer, Request::Status).await? {
            Response::Status(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    /// Asks `peer` for the state of the account owned by `key`.
    pub async fn account(
        &mut self,
        peer: PeerId,
        key: VerifyingKey,
    ) -> Result<AccountInfo, NetworkError> {
        match self.request(peer, Request::Account { key }).await? {
            Response::Account(info) => Ok(info),
            other => Err(unexpected(other)),
        }
    }

    /// Submits a transaction. The inner result is the node's verdict: the
    /// transaction id if it entered the node's pool, or why it did not.
    pub async fn submit(
        &mut self,
        peer: PeerId,
        transaction: Transaction,
    ) -> Result<Result<Hash, RejectReason>, NetworkError> {
        match self
            .request(peer, Request::SubmitTransaction(transaction))
            .await?
        {
            Response::TransactionAccepted(id) => Ok(Ok(id)),
            Response::TransactionRejected(reason) => Ok(Err(reason)),
            other => Err(unexpected(other)),
        }
    }

    /// Keeps the peer list current and turns away anything a client does
    /// not handle.
    async fn note(&mut self, event: NetworkEvent) -> Result<(), NetworkError> {
        match event {
            NetworkEvent::PeerConnected { info } => {
                self.peers.retain(|known| known.peer != info.peer);
                self.peers.push(info);
            }
            NetworkEvent::PeerDisconnected { peer } => {
                self.peers.retain(|known| known.peer != peer);
            }
            NetworkEvent::Request { peer, id, .. } => {
                self.commands
                    .send(NetworkCommand::Respond {
                        peer,
                        id,
                        response: Response::Error(ErrorCode::Unsupported),
                    })
                    .await
                    .map_err(|_| NetworkError::Closed)?;
            }
            // Answers to requests this client has already given up on.
            NetworkEvent::Response { .. }
            | NetworkEvent::RequestFailed { .. }
            | NetworkEvent::LocalAddress { .. } => {}
        }
        Ok(())
    }
}

fn unexpected(response: Response) -> NetworkError {
    match response {
        Response::Error(code) => NetworkError::Refused(code),
        _ => NetworkError::UnexpectedResponse,
    }
}
