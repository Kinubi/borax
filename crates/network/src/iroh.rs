//! The driver for nodes that cannot accept inbound connections, built on
//! iroh.
//!
//! iroh connects two endpoints by their public keys. It tries a direct
//! QUIC connection first, with hole punching, and falls back to a relay
//! server, so a node behind a home router is reachable without port
//! forwarding. Connections are encrypted and authenticated by iroh; the
//! Borax hello then binds the endpoint id to a chain key.
//!
//! Each request travels on its own QUIC stream. Since QUIC streams carry no
//! protocol name, the first byte on a stream says whether it is a hello or
//! a request.
//!
//! The driver needs a Tokio runtime.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use ::iroh::endpoint::{Builder, Connection, RecvStream, SendStream, presets};
use futures::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tokio_util::sync::{CancellationToken, DropGuard};

use borax_core::crypto::Identity;

use crate::discovery::{PeerAddress, TRANSPORT_IROH};
use crate::driver::{CommandReceiver, EventSender};
use crate::error::NetworkError;
use crate::hello::LocalNode;
use crate::service::{BoxFuture, Protocol, Service, ServiceConfig, Transport, TransportEvent};
use crate::wire::ALPN;

pub use ::iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
pub use rustls::crypto::CryptoProvider;

const HELLO_TAG: u8 = 0;
const REQUEST_TAG: u8 = 1;
const STREAM_TAG_TIMEOUT: Duration = Duration::from_secs(10);

/// How an endpoint finds and reaches others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Use the public relay servers and address lookup run by the iroh
    /// project. Peers can be dialled by endpoint id alone.
    Public,
    /// Direct connections only. Peers must be dialled with socket
    /// addresses. Suitable for a LAN, or for tests.
    Direct,
}

/// Settings for [`IrohNetwork`].
#[derive(Debug, Clone)]
pub struct IrohConfig {
    /// The key that identifies this endpoint. It is separate from the chain
    /// identity and should be kept between restarts so that the endpoint id
    /// stays the same.
    pub secret_key: SecretKey,
    pub reach: Reach,
    /// The UDP port to bind. `None` lets the system choose one, which is
    /// fine for a node that only dials out. A node others are pointed at
    /// by address needs a fixed port.
    pub port: Option<u16>,
    /// Where to tell other nodes this endpoint is, each as `ip:port` or
    /// `host:port`. With [`Reach::Direct`] these replace the local socket
    /// addresses the endpoint would otherwise give out, which is needed
    /// behind a forwarded port, for a DNS name, and on platforms where
    /// iroh cannot list the network interfaces. With [`Reach::Public`]
    /// they are given out as well as the bare endpoint id.
    pub advertise: Vec<String>,
    /// Endpoints to connect to and stay connected to.
    pub dial: Vec<DialAddress>,
    /// How long to wait before reconnecting to an endpoint from `dial`.
    pub redial_interval: Duration,
    /// The TLS implementation to use. `None` selects iroh's usual one,
    /// which exists only when this crate is built with the `iroh` feature;
    /// with `iroh-core` alone a provider must be given here.
    pub crypto_provider: Option<Arc<CryptoProvider>>,
    pub service: ServiceConfig,
}

impl IrohConfig {
    /// A configuration that accepts connections and dials nobody.
    pub fn new(secret_key: SecretKey) -> Self {
        Self {
            secret_key,
            reach: Reach::Public,
            port: None,
            advertise: Vec::new(),
            dial: Vec::new(),
            redial_interval: Duration::from_secs(15),
            crypto_provider: None,
            service: ServiceConfig::default(),
        }
    }
}

/// An iroh endpoint to dial: its id and, optionally, where to find it.
///
/// Written as an endpoint id, optionally followed by `@ip:port` or
/// `@host:port`. This is the form iroh addresses take in a
/// [`PeerAddress`]. A host name is looked up each time the endpoint is
/// dialled, so the endpoint can move to another address without anyone
/// who dials it being reconfigured.
///
/// The endpoint id is always required. It is the endpoint's public key,
/// and it is what a connection is authenticated against, so a host name
/// that has been pointed somewhere else cannot stand in for the endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialAddress {
    address: EndpointAddr,
    host: Option<(String, u16)>,
}

impl DialAddress {
    /// Reads an address in the form described on [`DialAddress`].
    pub fn parse(text: &str) -> Option<Self> {
        let (id, location) = match text.split_once('@') {
            Some((id, location)) => (id, Some(location)),
            None => (text, None),
        };
        let address = EndpointAddr::new(id.parse::<EndpointId>().ok()?);
        let Some(location) = location else {
            return Some(address.into());
        };
        if let Ok(socket) = location.parse() {
            return Some(address.with_ip_addr(socket).into());
        }
        let (host, port) = location.rsplit_once(':')?;
        let valid = !host.is_empty()
            && host.len() <= 253
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        valid.then_some(Self {
            address,
            host: Some((host.to_owned(), port.parse().ok()?)),
        })
    }

    /// The endpoint this address is for.
    pub fn id(&self) -> EndpointId {
        self.address.id
    }

    /// Whether the address says where the endpoint is, as a socket address
    /// or a host name. An address without one can only be dialled by an
    /// endpoint with address lookup, that is, with [`Reach::Public`].
    pub fn has_location(&self) -> bool {
        self.host.is_some() || self.address.ip_addrs().next().is_some()
    }

    /// The address to hand to iroh, with the host name, if there is one,
    /// looked up now.
    pub async fn resolve(&self) -> io::Result<EndpointAddr> {
        let Some((host, port)) = self.host.clone() else {
            return Ok(self.address.clone());
        };
        // The system resolver blocks, and is the one resolver every
        // platform this driver runs on has.
        let sockets = tokio::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port))
                .map(|sockets| sockets.collect::<Vec<_>>())
        })
        .await
        .map_err(io::Error::other)??;
        if sockets.is_empty() {
            return Err(io::Error::other("the host name has no address"));
        }
        Ok(sockets
            .into_iter()
            .fold(self.address.clone(), EndpointAddr::with_ip_addr))
    }
}

impl From<EndpointAddr> for DialAddress {
    fn from(address: EndpointAddr) -> Self {
        Self {
            address,
            host: None,
        }
    }
}

/// The addresses to give other nodes for `endpoint`: the bare endpoint id
/// with [`Reach::Public`], where address lookup does the rest, and one
/// `id@ip:port` per local socket address with [`Reach::Direct`]. Locations
/// from [`IrohConfig::advertise`] take the place of the local addresses.
fn advertised(endpoint: &Endpoint, reach: Reach, advertise: &[String]) -> Vec<PeerAddress> {
    let address = endpoint.addr();
    let configured: Vec<PeerAddress> = advertise
        .iter()
        .map(|location| format!("{}@{location}", address.id))
        .filter(|text| {
            let valid = DialAddress::parse(text).is_some_and(|parsed| parsed.has_location());
            if !valid {
                log::warn!("not advertising {text}: not an ip:port or host:port");
            }
            valid
        })
        .map(|text| PeerAddress::new(TRANSPORT_IROH, text))
        .collect();
    match reach {
        Reach::Public => {
            let mut addresses = vec![PeerAddress::new(TRANSPORT_IROH, address.id.to_string())];
            addresses.extend(configured);
            addresses
        }
        Reach::Direct if !configured.is_empty() => configured,
        Reach::Direct => address
            .ip_addrs()
            .filter(|socket| !socket.ip().is_unspecified())
            .map(|socket| PeerAddress::new(TRANSPORT_IROH, format!("{}@{socket}", address.id)))
            .collect(),
    }
}

/// An endpoint builder for `reach` with iroh's own crypto backend.
#[cfg(feature = "iroh")]
fn builder_for(reach: Reach, _has_provider: bool) -> Result<Builder, NetworkError> {
    Ok(match reach {
        Reach::Public => Endpoint::builder(presets::N0),
        Reach::Direct => Endpoint::builder(presets::Minimal),
    })
}

/// An endpoint builder for `reach` that leaves the crypto backend to the
/// caller. For [`Reach::Public`] it sets up what iroh's own preset would.
#[cfg(not(feature = "iroh"))]
fn builder_for(reach: Reach, has_provider: bool) -> Result<Builder, NetworkError> {
    use ::iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};

    if !has_provider {
        return Err(NetworkError::Config(
            "built without a crypto backend: set IrohConfig::crypto_provider".into(),
        ));
    }
    let builder = Endpoint::builder(presets::Empty);
    Ok(match reach {
        Reach::Public => builder
            .address_lookup(PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns())
            .relay_mode(::iroh::endpoint::default_relay_mode()),
        Reach::Direct => builder,
    })
}

/// Binds an iroh endpoint set up for the Borax protocol.
///
/// This is separate from [`IrohNetwork::new`] so that the endpoint's
/// address can be read, printed or published before the driver starts.
pub async fn bind(config: &IrohConfig) -> Result<Endpoint, NetworkError> {
    let mut builder = builder_for(config.reach, config.crypto_provider.is_some())?;
    if let Some(provider) = &config.crypto_provider {
        builder = builder.crypto_provider(provider.clone());
    }
    if let Some(port) = config.port {
        builder = builder
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
            .map_err(|error| NetworkError::Config(error.to_string()))?;
    }
    builder
        .secret_key(config.secret_key.clone())
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(|error| NetworkError::Config(error.to_string()))
}

/// Looks `address` up if it names a host, then connects to it.
async fn connect(endpoint: &Endpoint, address: &DialAddress) -> io::Result<Connection> {
    let resolved = address.resolve().await?;
    endpoint
        .connect(resolved, ALPN)
        .await
        .map_err(io::Error::other)
}

/// A Borax network driver over iroh.
pub struct IrohNetwork {
    service: Service<IrohTransport>,
}

impl IrohNetwork {
    /// Creates the driver on an endpoint from [`bind`] and starts accepting
    /// and dialling in the background. Must be called from within a Tokio
    /// runtime. Events are only delivered once [`run`](Self::run) is
    /// polled.
    pub fn new(
        endpoint: Endpoint,
        identity: &dyn Identity,
        local: LocalNode,
        config: IrohConfig,
    ) -> Result<Self, NetworkError> {
        let service_config = config.service.clone();
        let transport = IrohTransport::new(endpoint, config);
        Ok(Self {
            service: Service::new(transport, identity, local, service_config)?,
        })
    }

    /// The endpoint this driver runs on.
    pub fn endpoint(&self) -> &Endpoint {
        &self.service.transport().endpoint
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

/// One QUIC stream, as a single readable and writable object.
pub struct IrohStream {
    send: Compat<SendStream>,
    recv: Compat<RecvStream>,
}

impl AsyncRead for IrohStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for IrohStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_close(cx)
    }
}

/// What the background tasks tell the transport.
enum Report {
    Connected {
        connection: Connection,
        dialer: bool,
    },
    Closed {
        remote: Vec<u8>,
        stable_id: usize,
    },
    Stream {
        remote: Vec<u8>,
        stable_id: usize,
        protocol: Protocol,
        stream: IrohStream,
    },
}

struct Live {
    connection: Connection,
    dialer: bool,
}

struct IrohTransport {
    endpoint: Endpoint,
    reports: mpsc::UnboundedReceiver<Report>,
    report: mpsc::UnboundedSender<Report>,
    connections: HashMap<Vec<u8>, Live>,
    pending: VecDeque<TransportEvent<IrohStream>>,
    cancel: CancellationToken,
    _cancel_on_drop: DropGuard,
}

impl IrohTransport {
    fn new(endpoint: Endpoint, config: IrohConfig) -> Self {
        let (report, reports) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();

        // Accept connections for as long as the driver lives.
        tokio::spawn(cancel.clone().run_until_cancelled_owned({
            let endpoint = endpoint.clone();
            let report = report.clone();
            async move {
                while let Some(incoming) = endpoint.accept().await {
                    let report = report.clone();
                    tokio::spawn(async move {
                        match incoming.await {
                            Ok(connection) => {
                                let _ = report.send(Report::Connected {
                                    connection,
                                    dialer: false,
                                });
                            }
                            Err(error) => log::debug!("inbound connection failed: {error}"),
                        }
                    });
                }
            }
        }));

        let pending = advertised(&endpoint, config.reach, &config.advertise)
            .into_iter()
            .map(TransportEvent::LocalAddress)
            .collect();

        // Keep one connection to each configured endpoint.
        for address in config.dial {
            let endpoint = endpoint.clone();
            let report = report.clone();
            let interval = config.redial_interval;
            tokio::spawn(cancel.clone().run_until_cancelled_owned(async move {
                loop {
                    match connect(&endpoint, &address).await {
                        Ok(connection) => {
                            let sent = report.send(Report::Connected {
                                connection: connection.clone(),
                                dialer: true,
                            });
                            if sent.is_err() {
                                return;
                            }
                            connection.closed().await;
                        }
                        Err(error) => {
                            log::debug!("could not connect to {}: {error}", address.id())
                        }
                    }
                    tokio::time::sleep(interval).await;
                }
            }));
        }

        Self {
            endpoint,
            reports,
            report,
            connections: HashMap::new(),
            pending,
            _cancel_on_drop: cancel.clone().drop_guard(),
            cancel,
        }
    }

    /// Hands inbound streams on `connection` to the transport until the
    /// connection closes.
    fn watch(&self, connection: Connection) {
        let report = self.report.clone();
        let remote = connection.remote_id().as_bytes().to_vec();
        let stable_id = connection.stable_id();
        tokio::spawn(self.cancel.clone().run_until_cancelled_owned(async move {
            while let Ok((send, mut recv)) = connection.accept_bi().await {
                let report = report.clone();
                let remote = remote.clone();
                tokio::spawn(async move {
                    let mut tag = [0u8; 1];
                    let read = tokio::time::timeout(STREAM_TAG_TIMEOUT, recv.read_exact(&mut tag));
                    let protocol = match read.await {
                        Ok(Ok(())) if tag[0] == HELLO_TAG => Protocol::Hello,
                        Ok(Ok(())) if tag[0] == REQUEST_TAG => Protocol::Request,
                        _ => return,
                    };
                    let _ = report.send(Report::Stream {
                        remote,
                        stable_id,
                        protocol,
                        stream: IrohStream {
                            send: send.compat_write(),
                            recv: recv.compat(),
                        },
                    });
                });
            }
            let _ = report.send(Report::Closed { remote, stable_id });
        }));
    }

    fn on_report(&mut self, report: Report) {
        match report {
            Report::Connected { connection, dialer } => {
                let remote = connection.remote_id().as_bytes().to_vec();
                if let Some(existing) = self.connections.get(&remote) {
                    // Both sides dialled each other. Both must keep the
                    // same connection, so both keep the one opened by the
                    // endpoint with the smaller id.
                    let local_is_smaller = self.local_id() < remote;
                    let keep_new = existing.dialer != dialer && dialer == local_is_smaller;
                    if !keep_new {
                        connection.close(0u32.into(), b"duplicate");
                        return;
                    }
                    existing.connection.close(0u32.into(), b"duplicate");
                    self.pending.push_back(TransportEvent::Disconnected {
                        remote: remote.clone(),
                    });
                }

                self.watch(connection.clone());
                self.connections
                    .insert(remote.clone(), Live { connection, dialer });
                self.pending
                    .push_back(TransportEvent::Connected { remote, dialer });
            }
            Report::Closed { remote, stable_id } => {
                let current = self
                    .connections
                    .get(&remote)
                    .is_some_and(|live| live.connection.stable_id() == stable_id);
                if current {
                    self.connections.remove(&remote);
                    self.pending
                        .push_back(TransportEvent::Disconnected { remote });
                }
            }
            Report::Stream {
                remote,
                stable_id,
                protocol,
                stream,
            } => {
                let current = self
                    .connections
                    .get(&remote)
                    .is_some_and(|live| live.connection.stable_id() == stable_id);
                if current {
                    self.pending.push_back(TransportEvent::Stream {
                        remote,
                        protocol,
                        stream,
                    });
                }
            }
        }
    }
}

impl Transport for IrohTransport {
    type Stream = IrohStream;

    fn local_id(&self) -> Vec<u8> {
        self.endpoint.id().as_bytes().to_vec()
    }

    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<TransportEvent<Self::Stream>>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Poll::Ready(Some(event));
            }
            match self.reports.poll_recv(cx) {
                Poll::Ready(Some(report)) => self.on_report(report),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn open(&mut self, remote: &[u8], protocol: Protocol) -> BoxFuture<io::Result<Self::Stream>> {
        let connection = self
            .connections
            .get(remote)
            .map(|live| live.connection.clone());
        Box::pin(async move {
            let connection = connection.ok_or(io::ErrorKind::NotConnected)?;
            let (mut send, recv) = connection.open_bi().await.map_err(io::Error::other)?;
            // The peer only learns of the stream once something is sent on
            // it, and needs the tag to know what the stream is for.
            let tag = match protocol {
                Protocol::Hello => HELLO_TAG,
                Protocol::Request => REQUEST_TAG,
            };
            send.write_all(&[tag]).await.map_err(io::Error::other)?;
            Ok(IrohStream {
                send: send.compat_write(),
                recv: recv.compat(),
            })
        })
    }

    fn disconnect(&mut self, remote: &[u8]) {
        if let Some(live) = self.connections.remove(remote) {
            live.connection.close(0u32.into(), b"disconnect");
        }
    }

    fn dial(&mut self, address: &PeerAddress) {
        if address.transport != TRANSPORT_IROH {
            return;
        }
        let Some(address) = DialAddress::parse(&address.address) else {
            return;
        };
        if self
            .connections
            .contains_key(address.id().as_bytes().as_slice())
        {
            return;
        }
        let endpoint = self.endpoint.clone();
        let report = self.report.clone();
        tokio::spawn(self.cancel.clone().run_until_cancelled_owned(async move {
            match connect(&endpoint, &address).await {
                Ok(connection) => {
                    let _ = report.send(Report::Connected {
                        connection,
                        dialer: true,
                    });
                }
                Err(error) => log::debug!("could not connect to {}: {error}", address.id()),
            }
        }));
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(tokio::time::sleep(duration))
    }
}
