//! The part of a transport driver that is the same for every transport.
//!
//! A [`Transport`] knows how to reach other machines: it reports
//! connections, hands over inbound streams and opens outbound ones.
//! [`Service`] does everything above that: it runs the hello handshake on
//! each connection, maps transport identifiers to chain-level peers, sends
//! requests, collects responses, enforces frame limits and timeouts, and
//! presents the result as the [`driver`](crate::driver) contract.
//!
//! The three drivers in this crate are each a `Transport` wrapped in a
//! `Service`. To support another transport, implement [`Transport`] for it.
//!
//! `Service::run` is a single future. It never spawns tasks, so it works on
//! any executor.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::{self, Either};
use futures::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use futures::stream::{FuturesUnordered, Stream, StreamExt};

use borax_core::crypto::{Identity, PeerId};

use crate::discovery::PeerAddress;
use crate::driver::{CommandReceiver, EventSender, NetworkCommand, NetworkEvent};
use crate::error::NetworkError;
use crate::framing;
use crate::hello::{self, HelloReject, HelloResponse, LocalNode, NodeHello, PeerInfo};
use crate::io::{read_frame, write_frame};
use crate::wire::{HELLO_PROTOCOL, REQUEST_PROTOCOL, Request, Response};

/// A boxed, sendable future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Hello messages are a few hundred bytes; anything larger is not a hello.
const MAX_HELLO_LEN: u32 = 1024;

/// Request streams that arrive while the hello is still in flight are held
/// back, up to this many per connection.
const MAX_QUEUED_STREAMS: usize = 8;

/// The two kinds of stream peers open to each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// Carries one hello exchange. Opened once, by the side that dialled.
    Hello,
    /// Carries one request and its response.
    Request,
}

impl Protocol {
    /// The name used to negotiate this protocol on transports that negotiate
    /// by name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Hello => HELLO_PROTOCOL,
            Self::Request => REQUEST_PROTOCOL,
        }
    }

    /// Looks a protocol up by its negotiated name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            HELLO_PROTOCOL => Some(Self::Hello),
            REQUEST_PROTOCOL => Some(Self::Request),
            _ => None,
        }
    }
}

/// What a [`Transport`] reports to the [`Service`].
///
/// `remote` is always the identifier the transport has authenticated for
/// the other side, in the same byte form the other side would use as its
/// own [`Transport::local_id`].
#[derive(Debug)]
pub enum TransportEvent<S> {
    /// A connection is ready for streams. `dialer` is true if the local side
    /// opened it; that side starts the hello.
    Connected { remote: Vec<u8>, dialer: bool },
    /// The last connection to `remote` is gone.
    Disconnected { remote: Vec<u8> },
    /// `remote` opened a stream.
    Stream {
        remote: Vec<u8>,
        protocol: Protocol,
        stream: S,
    },
    /// The transport accepts connections at this address.
    LocalAddress(PeerAddress),
}

/// A way of reaching other nodes.
pub trait Transport: Send {
    /// A bidirectional byte stream to one peer.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The local side's identifier on this transport, as peers see it.
    fn local_id(&self) -> Vec<u8>;

    /// Drives the transport and returns the next event. `None` means the
    /// transport has stopped for good.
    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<TransportEvent<Self::Stream>>>;

    /// Opens a stream to a connected peer.
    fn open(&mut self, remote: &[u8], protocol: Protocol) -> BoxFuture<io::Result<Self::Stream>>;

    /// Closes every connection to `remote`. A
    /// [`TransportEvent::Disconnected`] may or may not follow.
    fn disconnect(&mut self, remote: &[u8]);

    /// Tries once to connect to `address`, if it is an address of this
    /// transport. Success shows up as [`TransportEvent::Connected`] with
    /// `dialer` set; failure is silent.
    fn dial(&mut self, address: &PeerAddress);

    /// A future that completes after `duration`.
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
}

/// Limits applied by a [`Service`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    /// How long a request may take from opening the stream to the last byte
    /// of the response. Also how long the local side may take to answer an
    /// inbound request before the stream is dropped.
    pub request_timeout: Duration,
    /// How long a new connection has to complete the hello.
    pub handshake_timeout: Duration,
    /// Connections beyond this many peers are refused.
    pub max_peers: usize,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(20),
            handshake_timeout: Duration::from_secs(10),
            max_peers: 64,
        }
    }
}

enum Link<S> {
    /// Connected, hello not finished. Holds request streams that arrived
    /// early.
    Handshaking {
        epoch: u64,
        queued: Vec<S>,
    },
    Ready {
        peer: PeerId,
    },
}

struct PeerEntry {
    remote: Vec<u8>,
    max_frame_len: u32,
}

struct Inbound<S> {
    peer: PeerId,
    stream: S,
}

/// Results of the small futures the service runs concurrently.
enum Done<S> {
    Nothing,
    /// The local side dialled and has the answer to its hello.
    Dialed {
        remote: Vec<u8>,
        result: Result<HelloResponse, NetworkError>,
    },
    /// The remote side dialled and its hello has been read.
    HelloRead {
        remote: Vec<u8>,
        result: Result<(NodeHello, S), NetworkError>,
    },
    HandshakeDeadline {
        remote: Vec<u8>,
        epoch: u64,
    },
    /// A hello was refused and the refusal has been sent.
    Refused {
        remote: Vec<u8>,
    },
    RequestRead {
        remote: Vec<u8>,
        result: Result<(Request, S), NetworkError>,
    },
    Answered {
        peer: PeerId,
        id: u64,
        result: Result<Response, NetworkError>,
    },
    InboundExpired {
        id: u64,
    },
}

enum Input<S> {
    Command(NetworkCommand),
    Transport(TransportEvent<S>),
    Done(Done<S>),
    /// The command channel closed: the owner is finished with the driver.
    Shutdown,
    TransportClosed,
}

/// Runs the Borax peer protocol over a [`Transport`].
pub struct Service<T: Transport> {
    transport: T,
    local: LocalNode,
    local_peer: PeerId,
    hello: NodeHello,
    config: ServiceConfig,
    links: HashMap<Vec<u8>, Link<T::Stream>>,
    peers: HashMap<PeerId, PeerEntry>,
    inbound: HashMap<u64, Inbound<T::Stream>>,
    next_inbound_id: u64,
    next_epoch: u64,
    tasks: FuturesUnordered<BoxFuture<Done<T::Stream>>>,
    outbox: VecDeque<NetworkEvent>,
}

impl<T: Transport> Service<T> {
    /// Wraps `transport`.
    ///
    /// `identity` is used once, here, to sign the hello that is sent on
    /// every connection. It is not kept.
    pub fn new(
        transport: T,
        identity: &dyn Identity,
        local: LocalNode,
        config: ServiceConfig,
    ) -> Result<Self, NetworkError> {
        let hello = hello::build(identity, &local, &transport.local_id())
            .map_err(|_| NetworkError::Config("could not sign the hello message".into()))?;
        Ok(Self {
            transport,
            local,
            local_peer: identity.peer_id(),
            hello,
            config,
            links: HashMap::new(),
            peers: HashMap::new(),
            inbound: HashMap::new(),
            next_inbound_id: 1,
            next_epoch: 1,
            tasks: FuturesUnordered::new(),
            outbox: VecDeque::new(),
        })
    }

    /// The wrapped transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// The wrapped transport.
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Runs until `commands` is closed (returns `Ok`), the receiving end of
    /// `events` is dropped (returns `Ok`), or the transport stops (returns
    /// [`NetworkError::Closed`]).
    pub async fn run(
        mut self,
        commands: CommandReceiver,
        events: EventSender,
    ) -> Result<(), NetworkError> {
        let mut commands = Box::pin(commands);
        loop {
            while let Some(event) = self.outbox.pop_front() {
                if events.send(event).await.is_err() {
                    return Ok(());
                }
            }

            let input = future::poll_fn(|cx| self.poll_input(cx, commands.as_mut())).await;
            match input {
                Input::Shutdown => return Ok(()),
                Input::TransportClosed => return Err(NetworkError::Closed),
                Input::Command(command) => self.on_command(command),
                Input::Transport(event) => self.on_transport(event),
                Input::Done(done) => self.on_done(done),
            }
        }
    }

    fn poll_input(
        &mut self,
        cx: &mut Context<'_>,
        commands: Pin<&mut CommandReceiver>,
    ) -> Poll<Input<T::Stream>> {
        if let Poll::Ready(command) = commands.poll_next(cx) {
            return Poll::Ready(command.map_or(Input::Shutdown, Input::Command));
        }
        if let Poll::Ready(Some(done)) = self.tasks.poll_next_unpin(cx) {
            return Poll::Ready(Input::Done(done));
        }
        match self.transport.poll_event(cx) {
            Poll::Ready(Some(event)) => Poll::Ready(Input::Transport(event)),
            Poll::Ready(None) => Poll::Ready(Input::TransportClosed),
            Poll::Pending => Poll::Pending,
        }
    }

    fn on_command(&mut self, command: NetworkCommand) {
        match command {
            NetworkCommand::Request { peer, id, request } => self.send_request(peer, id, request),
            NetworkCommand::Respond { peer, id, response } => {
                let Some(inbound) = self.inbound.remove(&id) else {
                    return;
                };
                if inbound.peer != peer {
                    return;
                }
                let Some(max_frame_len) = self.peers.get(&peer).map(|entry| entry.max_frame_len)
                else {
                    return;
                };
                let limit = self.transport.sleep(self.config.request_timeout);
                let mut stream = inbound.stream;
                self.tasks.push(Box::pin(async move {
                    let write = async {
                        write_frame(&mut stream, &response, max_frame_len).await?;
                        stream.close().await?;
                        Ok::<_, NetworkError>(())
                    };
                    if let Some(Err(error)) = timeout(limit, write).await {
                        log::debug!("could not send a response: {error}");
                    }
                    Done::Nothing
                }));
            }
            NetworkCommand::Disconnect { peer } => {
                if let Some(remote) = self.peers.get(&peer).map(|entry| entry.remote.clone()) {
                    self.transport.disconnect(&remote);
                    self.drop_link(&remote);
                }
            }
            NetworkCommand::Dial { address } => self.transport.dial(&address),
        }
    }

    fn send_request(&mut self, peer: PeerId, id: u64, request: Request) {
        let Some(entry) = self.peers.get(&peer) else {
            self.outbox
                .push_back(NetworkEvent::RequestFailed { peer, id });
            return;
        };
        let frame = match framing::encode(&request, entry.max_frame_len) {
            Ok(frame) => frame,
            Err(error) => {
                log::debug!("request does not fit the peer's frame limit: {error:?}");
                self.outbox
                    .push_back(NetworkEvent::RequestFailed { peer, id });
                return;
            }
        };

        let open = self.transport.open(&entry.remote, Protocol::Request);
        let limit = self.transport.sleep(self.config.request_timeout);
        let max_frame_len = self.local.max_frame_len;
        self.tasks.push(Box::pin(async move {
            let exchange = async {
                let mut stream = open.await?;
                stream.write_all(&frame).await?;
                // Nothing more to say on this stream; let the peer see the
                // end of the request while the response is read.
                stream.close().await?;
                read_frame::<_, Response>(&mut stream, max_frame_len).await
            };
            let result = timeout(limit, exchange)
                .await
                .unwrap_or(Err(NetworkError::Timeout));
            Done::Answered { peer, id, result }
        }));
    }

    fn on_transport(&mut self, event: TransportEvent<T::Stream>) {
        match event {
            TransportEvent::Connected { remote, dialer } => {
                if !self.links.contains_key(&remote) && !self.start_handshake(&remote) {
                    return;
                }
                if dialer && matches!(self.links.get(&remote), Some(Link::Handshaking { .. })) {
                    self.send_hello(remote);
                }
            }
            TransportEvent::Disconnected { remote } => self.drop_link(&remote),
            TransportEvent::LocalAddress(address) => {
                self.outbox
                    .push_back(NetworkEvent::LocalAddress { address });
            }
            TransportEvent::Stream {
                remote,
                protocol: Protocol::Hello,
                mut stream,
            } => {
                if !self.links.contains_key(&remote) && !self.start_handshake(&remote) {
                    return;
                }
                let limit = self.transport.sleep(self.config.handshake_timeout);
                self.tasks.push(Box::pin(async move {
                    let result = timeout(
                        limit,
                        read_frame::<_, NodeHello>(&mut stream, MAX_HELLO_LEN),
                    )
                    .await
                    .unwrap_or(Err(NetworkError::Timeout))
                    .map(|hello| (hello, stream));
                    Done::HelloRead { remote, result }
                }));
            }
            TransportEvent::Stream {
                remote,
                protocol: Protocol::Request,
                stream,
            } => match self.links.get_mut(&remote) {
                Some(Link::Ready { .. }) => self.read_request(remote, stream),
                Some(Link::Handshaking { queued, .. }) if queued.len() < MAX_QUEUED_STREAMS => {
                    queued.push(stream);
                }
                _ => {}
            },
        }
    }

    fn start_handshake(&mut self, remote: &[u8]) -> bool {
        if self.links.len() >= self.config.max_peers {
            log::debug!("refusing handshake at the connection limit");
            self.transport.disconnect(remote);
            return false;
        }
        let epoch = self.next_epoch;
        self.next_epoch += 1;
        self.links.insert(
            remote.to_vec(),
            Link::Handshaking {
                epoch,
                queued: Vec::new(),
            },
        );

        let deadline = self.transport.sleep(self.config.handshake_timeout);
        let remote = remote.to_vec();
        self.tasks.push(Box::pin(async move {
            deadline.await;
            Done::HandshakeDeadline { remote, epoch }
        }));
        true
    }

    fn send_hello(&mut self, remote: Vec<u8>) {
        let open = self.transport.open(&remote, Protocol::Hello);
        let limit = self.transport.sleep(self.config.handshake_timeout);
        let hello = self.hello.clone();
        self.tasks.push(Box::pin(async move {
            let exchange = async {
                let mut stream = open.await?;
                write_frame(&mut stream, &hello, MAX_HELLO_LEN).await?;
                stream.close().await?;
                read_frame::<_, HelloResponse>(&mut stream, MAX_HELLO_LEN).await
            };
            let result = timeout(limit, exchange)
                .await
                .unwrap_or(Err(NetworkError::Timeout));
            Done::Dialed { remote, result }
        }));
    }

    fn read_request(&mut self, remote: Vec<u8>, mut stream: T::Stream) {
        let limit = self.transport.sleep(self.config.request_timeout);
        let max_frame_len = self.local.max_frame_len;
        self.tasks.push(Box::pin(async move {
            let result = timeout(limit, read_frame::<_, Request>(&mut stream, max_frame_len))
                .await
                .unwrap_or(Err(NetworkError::Timeout))
                .map(|request| (request, stream));
            Done::RequestRead { remote, result }
        }));
    }

    fn on_done(&mut self, done: Done<T::Stream>) {
        match done {
            Done::Nothing => {}
            Done::Dialed { remote, result } => {
                let outcome = match result {
                    Ok(HelloResponse::Accepted(hello)) => self
                        .verify(&hello, &remote)
                        .and_then(|info| self.register(&remote, info))
                        .map_err(NetworkError::Hello),
                    Ok(HelloResponse::Rejected(reason)) => Err(NetworkError::Hello(reason)),
                    Err(error) => Err(error),
                };
                if let Err(error) = outcome {
                    log::debug!("hello to a peer failed: {error}");
                    self.transport.disconnect(&remote);
                    self.drop_link(&remote);
                }
            }
            Done::HelloRead { remote, result } => {
                let (hello, mut stream) = match result {
                    Ok(read) => read,
                    Err(error) => {
                        log::debug!("could not read a peer's hello: {error}");
                        self.transport.disconnect(&remote);
                        self.drop_link(&remote);
                        return;
                    }
                };
                // The connection may have gone away while the hello was read.
                if !self.links.contains_key(&remote) {
                    return;
                }

                let outcome = self
                    .verify(&hello, &remote)
                    .and_then(|info| self.register(&remote, info));
                let response = match outcome {
                    Ok(()) => HelloResponse::Accepted(self.hello.clone()),
                    Err(reason) => {
                        log::debug!("refusing a peer's hello: {reason:?}");
                        HelloResponse::Rejected(reason)
                    }
                };
                let refused = outcome.is_err();
                let limit = self.transport.sleep(self.config.handshake_timeout);
                self.tasks.push(Box::pin(async move {
                    let write = async {
                        write_frame(&mut stream, &response, MAX_HELLO_LEN).await?;
                        stream.close().await?;
                        Ok::<_, NetworkError>(())
                    };
                    let _ = timeout(limit, write).await;
                    if refused {
                        Done::Refused { remote }
                    } else {
                        Done::Nothing
                    }
                }));
            }
            Done::Refused { remote } => {
                if matches!(self.links.get(&remote), Some(Link::Handshaking { .. })) {
                    self.transport.disconnect(&remote);
                    self.drop_link(&remote);
                }
            }
            Done::HandshakeDeadline { remote, epoch } => {
                let expired = matches!(
                    self.links.get(&remote),
                    Some(Link::Handshaking { epoch: current, .. }) if *current == epoch
                );
                if expired {
                    log::debug!("a connection did not complete the hello in time");
                    self.transport.disconnect(&remote);
                    self.drop_link(&remote);
                }
            }
            Done::RequestRead { remote, result } => {
                let Some(Link::Ready { peer }) = self.links.get(&remote) else {
                    return;
                };
                let peer = *peer;
                match result {
                    Ok((request, stream)) => {
                        let id = self.next_inbound_id;
                        self.next_inbound_id += 1;
                        self.inbound.insert(id, Inbound { peer, stream });
                        self.outbox
                            .push_back(NetworkEvent::Request { peer, id, request });

                        let deadline = self.transport.sleep(self.config.request_timeout);
                        self.tasks.push(Box::pin(async move {
                            deadline.await;
                            Done::InboundExpired { id }
                        }));
                    }
                    Err(error) => log::debug!("could not read a request: {error}"),
                }
            }
            Done::Answered { peer, id, result } => match result {
                Ok(response) => {
                    self.outbox
                        .push_back(NetworkEvent::Response { peer, id, response })
                }
                Err(error) => {
                    log::debug!("request failed: {error}");
                    self.outbox
                        .push_back(NetworkEvent::RequestFailed { peer, id });
                }
            },
            Done::InboundExpired { id } => {
                self.inbound.remove(&id);
            }
        }
    }

    fn verify(&self, hello: &NodeHello, remote: &[u8]) -> Result<PeerInfo, HelloReject> {
        hello::verify(hello, &self.local, &self.local_peer, remote)
    }

    /// Marks the connection to `remote` as belonging to the peer in `info`.
    fn register(&mut self, remote: &[u8], info: PeerInfo) -> Result<(), HelloReject> {
        match self.peers.get(&info.peer) {
            Some(existing) if existing.remote == remote => return Ok(()),
            Some(_) => return Err(HelloReject::AlreadyConnected),
            None => {}
        }
        if self.peers.len() >= self.config.max_peers {
            return Err(HelloReject::TooManyPeers);
        }

        let peer = info.peer;
        let previous = self.links.insert(remote.to_vec(), Link::Ready { peer });
        self.peers.insert(
            peer,
            PeerEntry {
                remote: remote.to_vec(),
                max_frame_len: info.max_frame_len,
            },
        );
        self.outbox.push_back(NetworkEvent::PeerConnected { info });

        if let Some(Link::Handshaking { queued, .. }) = previous {
            for stream in queued {
                self.read_request(remote.to_vec(), stream);
            }
        }
        Ok(())
    }

    fn drop_link(&mut self, remote: &[u8]) {
        if let Some(Link::Ready { peer }) = self.links.remove(remote) {
            self.peers.remove(&peer);
            self.inbound.retain(|_, inbound| inbound.peer != peer);
            self.outbox
                .push_back(NetworkEvent::PeerDisconnected { peer });
        }
    }
}

/// Runs `future`, giving up when `limit` completes first.
async fn timeout<F: Future>(limit: BoxFuture<()>, future: F) -> Option<F::Output> {
    futures::pin_mut!(future);
    match future::select(future, limit).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}
