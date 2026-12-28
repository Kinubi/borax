//! The driver for desktop and server nodes, built on rust-libp2p.
//!
//! Connections are TCP, secured with Noise and multiplexed with Yamux.
//! The driver stays connected to the addresses it is
//! configured with, and dials others when told to (see
//! [`discovery`](crate::discovery)).
//!
//! The driver needs a Tokio runtime.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use ::libp2p::core::ConnectedPoint;
use ::libp2p::swarm::dial_opts::DialOpts;
use ::libp2p::swarm::{ConnectionId, NetworkBehaviour, SwarmEvent};
use ::libp2p::{StreamProtocol, Swarm, SwarmBuilder, noise, ping, tcp, yamux};
use futures::stream::StreamExt;
use libp2p_stream::{Control, IncomingStreams};

use borax_core::crypto::Identity;

use crate::discovery::{PeerAddress, TRANSPORT_LIBP2P};
use crate::driver::{CommandReceiver, EventSender};
use crate::error::NetworkError;
use crate::hello::LocalNode;
use crate::service::{BoxFuture, Protocol, Service, ServiceConfig, Transport, TransportEvent};
use crate::wire::{HELLO_PROTOCOL, REQUEST_PROTOCOL};

pub use ::libp2p::identity::Keypair;
pub use ::libp2p::{Multiaddr, PeerId};

/// Settings for [`Libp2pNetwork`].
#[derive(Debug, Clone)]
pub struct Libp2pConfig {
    /// The key that identifies this node on the transport. It is separate
    /// from the chain identity and should be kept between restarts so that
    /// the node's addresses stay valid.
    pub keypair: Keypair,
    /// Addresses to accept connections on, for example
    /// `/ip4/0.0.0.0/tcp/4001`.
    pub listen: Vec<Multiaddr>,
    /// Addresses of peers to connect to and stay connected to.
    pub dial: Vec<Multiaddr>,
    /// How often to retry peers from `dial` that are not connected.
    pub redial_interval: Duration,
    /// Addresses to tell other nodes to reach this one at. Leave empty to
    /// use the addresses the listeners are bound to, which is right on a
    /// LAN. Set it when the node sits behind a forwarded port or a
    /// public address that is not on one of its own interfaces.
    pub advertise: Vec<Multiaddr>,
    pub service: ServiceConfig,
}

impl Libp2pConfig {
    /// A configuration that neither listens nor dials.
    pub fn new(keypair: Keypair) -> Self {
        Self {
            keypair,
            listen: Vec::new(),
            dial: Vec::new(),
            redial_interval: Duration::from_secs(15),
            advertise: Vec::new(),
            service: ServiceConfig::default(),
        }
    }
}

/// A Borax network driver over rust-libp2p.
pub struct Libp2pNetwork {
    service: Service<Libp2pTransport>,
}

impl Libp2pNetwork {
    /// Creates the driver and starts listening. Must be called from within a
    /// Tokio runtime. Nothing else happens until [`run`](Self::run) is
    /// polled.
    pub fn new(
        identity: &dyn Identity,
        local: LocalNode,
        config: Libp2pConfig,
    ) -> Result<Self, NetworkError> {
        let service_config = config.service.clone();
        let transport = Libp2pTransport::new(config)?;
        Ok(Self {
            service: Service::new(transport, identity, local, service_config)?,
        })
    }

    /// This node's libp2p peer id.
    pub fn peer_id(&self) -> PeerId {
        *self.service.transport().swarm.local_peer_id()
    }

    /// Waits until every configured listener is bound and returns the
    /// addresses, each ending in `/p2p/<peer id>` so they can be given to
    /// other nodes as dial addresses.
    pub async fn listen_addrs(&mut self) -> Result<Vec<Multiaddr>, NetworkError> {
        let peer_id = self.peer_id();
        let transport = self.service.transport_mut();
        futures::future::poll_fn(|cx| transport.poll_listening(cx)).await?;
        Ok(transport
            .listen_addrs
            .iter()
            .map(|addr| addr.clone().with_p2p(peer_id).unwrap_or_else(|addr| addr))
            .collect())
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

// The derive generates unreachable calls for uninhabited handler events on
// some Rust versions. Scope the allowance to the generated implementation.
#[allow(unreachable_code)]
mod behaviour {
    use super::{NetworkBehaviour, ping};

    #[derive(NetworkBehaviour)]
    pub(super) struct Behaviour {
        pub(super) stream: libp2p_stream::Behaviour,
        pub(super) ping: ping::Behaviour,
    }
}

use behaviour::{Behaviour, BehaviourEvent};

/// `address` with this node's peer id appended, in the form other nodes
/// dial.
fn peer_address(address: Multiaddr, peer_id: PeerId) -> PeerAddress {
    let address = address.with_p2p(peer_id).unwrap_or_else(|address| address);
    PeerAddress::new(TRANSPORT_LIBP2P, address.to_string())
}

struct DialTarget {
    address: Multiaddr,
    /// Who answered at `address` last time.
    peer: Option<PeerId>,
    /// The dial attempt in progress, if any.
    attempt: Option<ConnectionId>,
}

struct Libp2pTransport {
    swarm: Swarm<Behaviour>,
    control: Control,
    hello_streams: IncomingStreams,
    request_streams: IncomingStreams,
    targets: Vec<DialTarget>,
    redial_interval: Duration,
    redial: Option<Pin<Box<tokio::time::Sleep>>>,
    pending: VecDeque<TransportEvent<::libp2p::Stream>>,
    listeners: usize,
    listen_addrs: Vec<Multiaddr>,
    listen_error: Option<String>,
    /// Whether to report listener addresses as they appear.
    advertise_listeners: bool,
}

impl Libp2pTransport {
    fn new(config: Libp2pConfig) -> Result<Self, NetworkError> {
        let to_config = |error: &dyn std::fmt::Display| NetworkError::Config(error.to_string());

        let mut swarm = SwarmBuilder::with_existing_identity(config.keypair)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(|error| to_config(&error))?
            .with_behaviour(|_| Behaviour {
                stream: libp2p_stream::Behaviour::new(),
                ping: ping::Behaviour::new(ping::Config::new()),
            })
            .map_err(|error| to_config(&error))?
            // Peers stay connected whether or not a request is in flight.
            .with_swarm_config(|swarm| {
                swarm.with_idle_connection_timeout(Duration::from_secs(60 * 60 * 24 * 365))
            })
            .build();

        let mut control = swarm.behaviour().stream.new_control();
        let hello_streams = control
            .accept(StreamProtocol::new(HELLO_PROTOCOL))
            .map_err(|error| to_config(&error))?;
        let request_streams = control
            .accept(StreamProtocol::new(REQUEST_PROTOCOL))
            .map_err(|error| to_config(&error))?;

        let peer_id = *swarm.local_peer_id();
        let advertise_listeners = config.advertise.is_empty();
        let pending = config
            .advertise
            .into_iter()
            .map(|address| TransportEvent::LocalAddress(peer_address(address, peer_id)))
            .collect();

        let listeners = config.listen.len();
        for address in config.listen {
            swarm
                .listen_on(address)
                .map_err(|error| to_config(&error))?;
        }

        Ok(Self {
            swarm,
            control,
            hello_streams,
            request_streams,
            targets: config
                .dial
                .into_iter()
                .map(|address| DialTarget {
                    address,
                    peer: None,
                    attempt: None,
                })
                .collect(),
            redial_interval: config.redial_interval,
            redial: None,
            pending,
            listeners,
            listen_addrs: Vec::new(),
            listen_error: None,
            advertise_listeners,
        })
    }

    /// Drives the swarm until every listener has reported an address.
    fn poll_listening(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), NetworkError>> {
        loop {
            if let Some(error) = self.listen_error.take() {
                return Poll::Ready(Err(NetworkError::Config(error)));
            }
            if self.listen_addrs.len() >= self.listeners {
                return Poll::Ready(Ok(()));
            }
            match self.swarm.poll_next_unpin(cx) {
                Poll::Ready(Some(event)) => self.on_swarm_event(event),
                Poll::Ready(None) => return Poll::Ready(Err(NetworkError::Closed)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn dial_missing(&mut self) {
        for target in &mut self.targets {
            let connected = target
                .peer
                .is_some_and(|peer| self.swarm.is_connected(&peer));
            if connected || target.attempt.is_some() {
                continue;
            }
            let opts = DialOpts::unknown_peer_id()
                .address(target.address.clone())
                .build();
            let attempt = opts.connection_id();
            match self.swarm.dial(opts) {
                Ok(()) => target.attempt = Some(attempt),
                Err(error) => log::debug!("could not dial {}: {error}", target.address),
            }
        }
    }

    fn on_swarm_event(&mut self, event: SwarmEvent<BehaviourEvent>) {
        match event {
            SwarmEvent::NewListenAddr { address, .. } => {
                log::info!("listening on {address}");
                if self.advertise_listeners {
                    let peer_id = *self.swarm.local_peer_id();
                    self.pending.push_back(TransportEvent::LocalAddress(peer_address(
                        address.clone(),
                        peer_id,
                    )));
                }
                self.listen_addrs.push(address);
            }
            SwarmEvent::ListenerClosed {
                reason: Err(error), ..
            } => {
                self.listen_error = Some(error.to_string());
            }
            SwarmEvent::ListenerError { error, .. } => {
                log::warn!("listener error: {error}");
            }
            SwarmEvent::ConnectionEstablished {
                peer_id,
                connection_id,
                endpoint,
                num_established,
                ..
            } => {
                for target in &mut self.targets {
                    if target.attempt == Some(connection_id) {
                        target.attempt = None;
                        target.peer = Some(peer_id);
                    }
                }
                if num_established.get() == 1 {
                    self.pending.push_back(TransportEvent::Connected {
                        remote: peer_id.to_bytes(),
                        dialer: matches!(endpoint, ConnectedPoint::Dialer { .. }),
                    });
                }
            }
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                self.pending.push_back(TransportEvent::Disconnected {
                    remote: peer_id.to_bytes(),
                });
            }
            SwarmEvent::OutgoingConnectionError {
                connection_id,
                error,
                ..
            } => {
                for target in &mut self.targets {
                    if target.attempt == Some(connection_id) {
                        target.attempt = None;
                        log::debug!("dialling {} failed: {error}", target.address);
                    }
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Ping(ping::Event {
                peer,
                result: Err(failure),
                ..
            }))
                // A peer that does not implement ping is still a peer.
                if !matches!(failure, ping::Failure::Unsupported) => {
                    log::debug!("ping to {peer} failed: {failure}");
                    let _ = self.swarm.disconnect_peer_id(peer);
                }
            _ => {}
        }
    }
}

impl Transport for Libp2pTransport {
    type Stream = ::libp2p::Stream;

    fn local_id(&self) -> Vec<u8> {
        self.swarm.local_peer_id().to_bytes()
    }

    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<TransportEvent<Self::Stream>>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Poll::Ready(Some(event));
            }

            // The first poll dials straight away; later ones on the interval.
            let redial = self
                .redial
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::ZERO)));
            if redial.as_mut().poll(cx).is_ready() {
                let next = tokio::time::Instant::now() + self.redial_interval;
                redial.as_mut().reset(next);
                self.dial_missing();
                continue;
            }

            for (protocol, incoming) in [
                (Protocol::Hello, &mut self.hello_streams),
                (Protocol::Request, &mut self.request_streams),
            ] {
                if let Poll::Ready(Some((peer, stream))) = incoming.poll_next_unpin(cx) {
                    return Poll::Ready(Some(TransportEvent::Stream {
                        remote: peer.to_bytes(),
                        protocol,
                        stream,
                    }));
                }
            }

            match self.swarm.poll_next_unpin(cx) {
                Poll::Ready(Some(event)) => self.on_swarm_event(event),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn open(&mut self, remote: &[u8], protocol: Protocol) -> BoxFuture<io::Result<Self::Stream>> {
        let peer = PeerId::from_bytes(remote);
        let mut control = self.control.clone();
        Box::pin(async move {
            let peer = peer.map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            control
                .open_stream(peer, StreamProtocol::new(protocol.name()))
                .await
                .map_err(io::Error::other)
        })
    }

    fn disconnect(&mut self, remote: &[u8]) {
        if let Ok(peer) = PeerId::from_bytes(remote) {
            let _ = self.swarm.disconnect_peer_id(peer);
        }
    }

    fn dial(&mut self, address: &PeerAddress) {
        if address.transport != TRANSPORT_LIBP2P {
            return;
        }
        let Ok(address) = address.address.parse::<Multiaddr>() else {
            return;
        };
        if let Err(error) = self.swarm.dial(address.clone()) {
            log::debug!("could not dial {address}: {error}");
        }
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(tokio::time::sleep(duration))
    }
}
