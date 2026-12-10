//! A small libp2p-compatible stack for constrained devices.
//!
//! It implements just enough of libp2p to be a peer of the full
//! [`libp2p`](crate::libp2p) driver: TCP, multistream-select, the Noise XX
//! handshake, Yamux, and the ping responder. There is no swarm, no
//! behaviour tree and no task spawning. The whole driver is one future, so
//! it runs on a single-threaded executor on a microcontroller as well as on
//! Tokio.
//!
//! The stack does not open sockets itself. A [`Platform`] does that, which
//! keeps this module free of any particular operating system or async
//! runtime.

mod identity;
mod multistream;
mod noise;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{self, Either};
use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use futures::stream::{BoxStream, FuturesUnordered, Stream, StreamExt};

use borax_core::crypto::Identity;

use crate::discovery::{PeerAddress, TRANSPORT_LIBP2P};
use crate::driver::{CommandReceiver, EventSender};
use crate::error::NetworkError;
use crate::hello::LocalNode;
use crate::service::{BoxFuture, Protocol, Service, ServiceConfig, Transport, TransportEvent};
use crate::wire::{HELLO_PROTOCOL, REQUEST_PROTOCOL};

pub use identity::LiteIdentity;
pub use libp2p_identity::PeerId;

const YAMUX_PROTOCOL: &str = "/yamux/1.0.0";
const PING_PROTOCOL: &str = "/ipfs/ping/1.0.0";
const PING_LEN: usize = 32;
const MAX_STREAMS_PER_CONNECTION: usize = 32;

/// What the lite stack needs from the system it runs on.
pub trait Platform: Send + 'static {
    /// A connected TCP socket.
    type Socket: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// Opens a TCP connection.
    fn connect(&self, address: SocketAddr) -> BoxFuture<io::Result<Self::Socket>>;

    /// A future that completes after `duration`.
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
}

/// Settings for [`LiteNetwork`].
#[derive(Debug, Clone)]
pub struct LiteConfig {
    /// Nodes to connect to and stay connected to.
    pub dial: Vec<SocketAddr>,
    /// How often to retry nodes from `dial` that are not connected.
    pub redial_interval: Duration,
    /// How long a connection may take to become usable, from the TCP
    /// connect to the end of the Yamux negotiation.
    pub connect_timeout: Duration,
    /// Connections beyond this many are refused.
    pub max_connections: usize,
    /// Socket addresses to tell other nodes to reach this one at. Only
    /// useful together with [`LiteNetwork::with_incoming`]. The stack
    /// cannot work these out itself, because it never sees the listener.
    pub advertise: Vec<SocketAddr>,
    pub service: ServiceConfig,
}

impl Default for LiteConfig {
    fn default() -> Self {
        Self {
            dial: Vec::new(),
            redial_interval: Duration::from_secs(15),
            connect_timeout: Duration::from_secs(20),
            max_connections: 8,
            advertise: Vec::new(),
            service: ServiceConfig {
                max_peers: 8,
                ..ServiceConfig::default()
            },
        }
    }
}

/// A Borax network driver over the lite stack.
pub struct LiteNetwork<P: Platform> {
    service: Service<LiteTransport<P>>,
}

impl<P: Platform> LiteNetwork<P> {
    /// Creates the driver. Nothing happens until [`run`](Self::run) is
    /// polled.
    ///
    /// The node's chain `identity` doubles as its libp2p identity; see
    /// [`LiteIdentity`]. It is used for two signatures here and not kept.
    pub fn new(
        platform: P,
        identity: &dyn Identity,
        local: LocalNode,
        config: LiteConfig,
    ) -> Result<Self, NetworkError> {
        let service_config = config.service.clone();
        let transport = LiteTransport::new(platform, LiteIdentity::new(identity)?, config);
        Ok(Self {
            service: Service::new(transport, identity, local, service_config)?,
        })
    }

    /// Also accept connections. `sockets` yields each accepted TCP socket;
    /// binding and accepting is left to the caller.
    pub fn with_incoming<I>(mut self, sockets: I) -> Self
    where
        I: Stream<Item = io::Result<P::Socket>> + Send + 'static,
    {
        self.service.transport_mut().incoming = Some(sockets.boxed());
        self
    }

    /// The libp2p peer id other nodes see for this one. Appended to a
    /// listening address as `/p2p/<peer id>` it gives full nodes something
    /// to dial.
    pub fn peer_id(&self) -> PeerId {
        self.service.transport().identity.peer_id()
    }

    /// Runs the driver. See [`Service::run`] for when this returns.
    pub async fn run(
        self,
        commands: CommandReceiver,
        events: EventSender,
    ) -> Result<(), NetworkError> {
        self.service.run(commands, events).await
    }
}

type Muxer<S> = yamux::Connection<noise::NoiseStream<S>>;

/// The outcome of securing and multiplexing one TCP connection.
struct Upgrade<S> {
    /// Index into the dial targets, for connections to a configured node.
    target: Option<usize>,
    /// Whether the local side opened the connection.
    dialer: bool,
    result: io::Result<(Vec<u8>, Muxer<S>)>,
}

#[derive(Debug, PartialEq, Eq)]
enum TargetState {
    Idle,
    Dialing,
    Connected(Vec<u8>),
}

struct Connection<S> {
    muxer: Muxer<S>,
    /// Whether the local side opened the connection.
    dialer: bool,
    /// Requests for outbound streams that the muxer has not yet granted.
    opens: VecDeque<oneshot::Sender<io::Result<yamux::Stream>>>,
}

struct LiteTransport<P: Platform> {
    platform: P,
    identity: Arc<LiteIdentity>,
    targets: Vec<(SocketAddr, TargetState)>,
    redial_interval: Duration,
    connect_timeout: Duration,
    max_connections: usize,
    redial: BoxFuture<()>,
    incoming: Option<BoxStream<'static, io::Result<P::Socket>>>,
    upgrading: FuturesUnordered<BoxFuture<Upgrade<P::Socket>>>,
    connections: HashMap<Vec<u8>, Connection<P::Socket>>,
    /// Inbound streams agreeing on a protocol, ping streams being served,
    /// and connections being closed. `None` means nothing to report.
    background: FuturesUnordered<BoxFuture<Option<TransportEvent<yamux::Stream>>>>,
    pending: VecDeque<TransportEvent<yamux::Stream>>,
    waker: Option<Waker>,
}

impl<P: Platform> LiteTransport<P> {
    fn new(platform: P, identity: LiteIdentity, config: LiteConfig) -> Self {
        let peer_id = identity.peer_id();
        let pending = config
            .advertise
            .iter()
            .map(|socket| {
                let family = if socket.is_ipv4() { "ip4" } else { "ip6" };
                TransportEvent::LocalAddress(PeerAddress::new(
                    TRANSPORT_LIBP2P,
                    format!(
                        "/{family}/{}/tcp/{}/p2p/{peer_id}",
                        socket.ip(),
                        socket.port()
                    ),
                ))
            })
            .collect();
        Self {
            platform,
            identity: Arc::new(identity),
            targets: config
                .dial
                .into_iter()
                .map(|address| (address, TargetState::Idle))
                .collect(),
            redial_interval: config.redial_interval,
            connect_timeout: config.connect_timeout,
            max_connections: config.max_connections,
            // Ready at once, so the first poll dials.
            redial: Box::pin(future::ready(())),
            incoming: None,
            upgrading: FuturesUnordered::new(),
            connections: HashMap::new(),
            background: FuturesUnordered::new(),
            pending,
            waker: None,
        }
    }

    fn dial_target(&mut self, index: usize) {
        self.targets[index].1 = TargetState::Dialing;
        self.connect(self.targets[index].0, Some(index));
    }

    fn connect(&mut self, address: SocketAddr, target: Option<usize>) {
        let connect = self.platform.connect(address);
        let limit = self.platform.sleep(self.connect_timeout);
        let identity = self.identity.clone();
        self.upgrading.push(Box::pin(async move {
            let upgrade = async {
                let mut socket = connect.await?;
                multistream::dialer_select(&mut socket, noise::NOISE_PROTOCOL).await?;
                let mut secured = noise::upgrade_outbound(socket, &identity).await?;
                multistream::dialer_select(&mut secured.stream, YAMUX_PROTOCOL).await?;
                Ok((
                    secured.remote,
                    yamux::Connection::new(secured.stream, yamux_config(), yamux::Mode::Client),
                ))
            };
            Upgrade {
                target,
                dialer: true,
                result: timeout(limit, upgrade).await,
            }
        }));
    }

    fn accept(&mut self, mut socket: P::Socket) {
        let limit = self.platform.sleep(self.connect_timeout);
        let identity = self.identity.clone();
        self.upgrading.push(Box::pin(async move {
            let upgrade = async {
                multistream::listener_select(&mut socket, &[noise::NOISE_PROTOCOL]).await?;
                let mut secured = noise::upgrade_inbound(socket, &identity).await?;
                multistream::listener_select(&mut secured.stream, &[YAMUX_PROTOCOL]).await?;
                Ok((
                    secured.remote,
                    yamux::Connection::new(secured.stream, yamux_config(), yamux::Mode::Server),
                ))
            };
            Upgrade {
                target: None,
                dialer: false,
                result: timeout(limit, upgrade).await,
            }
        }));
    }

    fn on_upgrade(&mut self, upgrade: Upgrade<P::Socket>) {
        let (remote, muxer) = match upgrade.result {
            Ok(established) => established,
            Err(error) => {
                if let Some(index) = upgrade.target {
                    log::debug!("connecting to {} failed: {error}", self.targets[index].0);
                    self.targets[index].1 = TargetState::Idle;
                } else {
                    log::debug!("a connection failed: {error}");
                }
                return;
            }
        };

        if let Some(index) = upgrade.target {
            self.targets[index].1 = TargetState::Connected(remote.clone());
        }
        let dialer = upgrade.dialer;
        let local = self.identity.peer_id().to_bytes();
        if remote == local {
            return;
        }
        match self.connections.get(&remote) {
            Some(existing) => {
                // Both sides dialled each other. Both must keep the same
                // connection, so both keep the one opened by the node with
                // the smaller peer id. Dropping a muxer closes its socket.
                let local_is_smaller = local < remote;
                let keep_new = existing.dialer != dialer && dialer == local_is_smaller;
                if !keep_new {
                    return;
                }
                self.connections.remove(&remote);
                self.pending.push_back(TransportEvent::Disconnected {
                    remote: remote.clone(),
                });
            }
            None if self.connections.len() >= self.max_connections => return,
            None => {}
        }

        self.connections.insert(
            remote.clone(),
            Connection {
                muxer,
                dialer,
                opens: VecDeque::new(),
            },
        );
        self.pending
            .push_back(TransportEvent::Connected { remote, dialer });
    }

    /// Drives one connection. Returns false once it has failed or closed.
    fn poll_connection(
        connection: &mut Connection<P::Socket>,
        cx: &mut Context<'_>,
        mut inbound: impl FnMut(yamux::Stream),
    ) -> bool {
        while !connection.opens.is_empty() {
            match connection.muxer.poll_new_outbound(cx) {
                Poll::Ready(Ok(stream)) => {
                    if let Some(reply) = connection.opens.pop_front() {
                        let _ = reply.send(Ok(stream));
                    }
                }
                Poll::Ready(Err(error)) => {
                    log::debug!("connection failed: {error}");
                    return false;
                }
                Poll::Pending => break,
            }
        }
        loop {
            match connection.muxer.poll_next_inbound(cx) {
                Poll::Ready(Some(Ok(stream))) => inbound(stream),
                Poll::Ready(Some(Err(error))) => {
                    log::debug!("connection failed: {error}");
                    return false;
                }
                Poll::Ready(None) => return false,
                Poll::Pending => return true,
            }
        }
    }

    /// Agrees on a protocol for an inbound stream, and answers pings.
    fn negotiate(&mut self, remote: Vec<u8>, mut stream: yamux::Stream) {
        let limit = self.platform.sleep(self.connect_timeout);
        self.background.push(Box::pin(async move {
            let supported = [HELLO_PROTOCOL, REQUEST_PROTOCOL, PING_PROTOCOL];
            let name = timeout(limit, multistream::listener_select(&mut stream, &supported))
                .await
                .ok()?;
            if let Some(protocol) = Protocol::from_name(name) {
                return Some(TransportEvent::Stream {
                    remote,
                    protocol,
                    stream,
                });
            }

            // Ping: echo each payload until the peer closes the stream or
            // the connection goes away.
            let mut payload = [0u8; PING_LEN];
            while stream.read_exact(&mut payload).await.is_ok() {
                if stream.write_all(&payload).await.is_err() || stream.flush().await.is_err() {
                    break;
                }
            }
            None
        }));
    }

    fn forget(&mut self, remote: &[u8]) {
        for (_, state) in &mut self.targets {
            if matches!(state, TargetState::Connected(peer) if peer == remote) {
                *state = TargetState::Idle;
            }
        }
    }
}

impl<P: Platform> Transport for LiteTransport<P> {
    type Stream = yamux::Stream;

    fn local_id(&self) -> Vec<u8> {
        self.identity.peer_id().to_bytes()
    }

    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<TransportEvent<Self::Stream>>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Poll::Ready(Some(event));
            }
            let mut again = false;

            if self.redial.as_mut().poll(cx).is_ready() {
                self.redial = self.platform.sleep(self.redial_interval);
                for index in 0..self.targets.len() {
                    if self.targets[index].1 == TargetState::Idle {
                        self.dial_target(index);
                    }
                }
                // Poll the new timer so that it wakes this task.
                again = true;
            }

            while let Some(incoming) = &mut self.incoming {
                match incoming.poll_next_unpin(cx) {
                    Poll::Ready(Some(Ok(socket))) => self.accept(socket),
                    Poll::Ready(Some(Err(error))) => log::debug!("accept failed: {error}"),
                    Poll::Ready(None) => self.incoming = None,
                    Poll::Pending => break,
                }
            }

            while let Poll::Ready(Some(upgrade)) = self.upgrading.poll_next_unpin(cx) {
                self.on_upgrade(upgrade);
            }

            let mut inbound = Vec::new();
            let mut closed = Vec::new();
            for (remote, connection) in &mut self.connections {
                let alive = Self::poll_connection(connection, cx, |stream| {
                    inbound.push((remote.clone(), stream));
                });
                if !alive {
                    closed.push(remote.clone());
                }
            }
            for (remote, stream) in inbound {
                self.negotiate(remote, stream);
            }
            for remote in closed {
                self.connections.remove(&remote);
                self.forget(&remote);
                self.pending
                    .push_back(TransportEvent::Disconnected { remote });
            }

            while let Poll::Ready(Some(event)) = self.background.poll_next_unpin(cx) {
                self.pending.extend(event);
            }

            if self.pending.is_empty() && !again {
                self.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
        }
    }

    fn open(&mut self, remote: &[u8], protocol: Protocol) -> BoxFuture<io::Result<Self::Stream>> {
        let (reply, granted) = oneshot::channel();
        match self.connections.get_mut(remote) {
            Some(connection) => connection.opens.push_back(reply),
            None => {
                let _ = reply.send(Err(io::ErrorKind::NotConnected.into()));
            }
        }
        // The muxer grants the stream the next time the transport is polled.
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }

        Box::pin(async move {
            let mut stream = granted
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::ConnectionAborted))??;
            multistream::dialer_select(&mut stream, protocol.name()).await?;
            Ok(stream)
        })
    }

    fn disconnect(&mut self, remote: &[u8]) {
        let Some(mut connection) = self.connections.remove(remote) else {
            return;
        };
        self.forget(remote);

        // Say goodbye properly, but do not wait long for it.
        let limit = self.platform.sleep(Duration::from_secs(2));
        self.background.push(Box::pin(async move {
            let close = future::poll_fn(|cx| connection.muxer.poll_close(cx));
            let _ = timeout(limit, async { close.await.map_err(io::Error::other) }).await;
            None
        }));
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    fn dial(&mut self, address: &PeerAddress) {
        if address.transport != TRANSPORT_LIBP2P {
            return;
        }
        let Some(socket) = socket_address(&address.address) else {
            return;
        };
        // A configured node is dialled on the redial timer already.
        let busy = self.upgrading.len() >= self.max_connections
            || self.connections.len() >= self.max_connections
            || self.targets.iter().any(|(target, _)| *target == socket);
        if busy {
            return;
        }
        self.connect(socket, None);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        self.platform.sleep(duration)
    }
}

/// Reads the socket address out of a multiaddr written as
/// `/ip4/<address>/tcp/<port>` or `/ip6/<address>/tcp/<port>`, with or
/// without a trailing `/p2p/<peer id>`. The peer id is not needed: the
/// Noise handshake establishes who answered, and the hello who they are on
/// the chain.
fn socket_address(multiaddr: &str) -> Option<SocketAddr> {
    let mut parts = multiaddr.strip_prefix('/')?.split('/');
    let family = parts.next()?;
    let ip: std::net::IpAddr = parts.next()?.parse().ok()?;
    let matches_family = match family {
        "ip4" => ip.is_ipv4(),
        "ip6" => ip.is_ipv6(),
        _ => false,
    };
    if !matches_family || parts.next()? != "tcp" {
        return None;
    }
    let port = parts.next()?.parse().ok()?;
    match (parts.next(), parts.next(), parts.next()) {
        (None, ..) | (Some("p2p"), Some(_), None) => Some(SocketAddr::new(ip, port)),
        _ => None,
    }
}

fn yamux_config() -> yamux::Config {
    let mut config = yamux::Config::default();
    config.set_max_num_streams(MAX_STREAMS_PER_CONNECTION);
    config
}

/// Runs `future`, failing with a timeout error when `limit` completes
/// first.
async fn timeout<T>(
    limit: BoxFuture<()>,
    future: impl std::future::Future<Output = io::Result<T>>,
) -> io::Result<T> {
    futures::pin_mut!(future);
    match future::select(future, limit).await {
        Either::Left((output, _)) => output,
        Either::Right(_) => Err(io::ErrorKind::TimedOut.into()),
    }
}
