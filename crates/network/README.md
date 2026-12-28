# borax-network

The network protocol of the Borax chain, and two transports that carry
it.

## The protocol

With default features the crate is `no_std + alloc` and contains only what
every participant has to agree on:

- `wire`: the requests a peer can make (`Status`, `Blocks`, `AnnounceBlock`,
  `AnnounceTransaction`, `Account`, `SubmitTransaction`, `Peers`, `Checkpoint`) and their
  responses.
  Checkpoint requests use byte offsets and require a peer supporting the
  extension. The new variants are appended so existing message tags do not change.
- `hello`: the handshake run once per connection. Each side proves it holds
  a chain key, binds that key to the identity the transport authenticated,
  and states which chain (by genesis hash) it is on and whether it is a
  full node or a client such as a wallet.
- `framing`: how a message is laid out on a byte stream: an unsigned varint
  length followed by the postcard encoding of the message.
- `driver`: the contract between a node and a transport. The node sends
  `NetworkCommand`s and receives `NetworkEvent`s over a pair of channels.
  Peers are identified by their chain key, never by a transport address, so
  the node does not know or care which transport a peer arrived on.

`borax-node` depends on this layer only.

## The transports

| feature | module | what it is |
|---|---|---|
| `libp2p` | `libp2p` | rust-libp2p over TCP with Noise and Yamux. For desktop and server nodes. Needs Tokio. |
| `iroh` | `iroh` | QUIC between endpoints addressed by public key, with hole punching and relay fallback. For nodes that cannot accept inbound connections, and for embedded devices. Needs Tokio. |
| `iroh-core` | `iroh` | The same driver without a crypto backend, for targets the usual one does not build on. See below. |

Both are built the same way: a `service::Transport`, which knows how
to connect to other machines and open streams, wrapped in a
`service::Service`, which runs the hello handshake, tracks peers, sends
requests and enforces frame limits and timeouts. Adding a transport means
implementing `Transport`; everything else is shared.

There is no gossip mesh: a block or transaction is announced with a plain
request to each connected peer.

### iroh on targets its crypto backend does not support

The `iroh` feature uses iroh's usual TLS backend, ring, which contains C
and assembly and does not build for every target; 32-bit RISC-V
microcontrollers are one it does not build for. `iroh-core` is the same
driver with no backend at all. The program supplies one as a rustls
`CryptoProvider`, for example a pure-Rust implementation:

```rust,ignore
let mut config = IrohConfig::new(secret_key);
config.crypto_provider = Some(Arc::new(provider));
let endpoint = borax_network::iroh::bind(&config).await?;
```

With `iroh-core` alone, binding without a provider is an error. With
`iroh`, the field is optional and overrides the built-in backend. Either
way the driver needs Tokio and `std`; `iroh-core` is for devices that
have both, such as ESP32 boards running ESP-IDF.

### Finding peers

A driver stays connected to the addresses it is configured with. Beyond
that, nodes tell each other where they can be reached.

Each driver reports the addresses it accepts connections on
(`NetworkEvent::LocalAddress`). A node signs them into a `PeerRecord` with
its chain key and hands the record, along with those of the nodes it is
connected to, to anyone who sends `Request::Peers`. Whoever receives a
record can ask its drivers to connect (`NetworkCommand::Dial`).

An address is a pair of a transport name and text in that transport's own
format: a multiaddr for `libp2p`; for `iroh` an endpoint id, optionally
followed by `@ip:port` or `@host:port` (`iroh::DialAddress`). A host name
is looked up each time the endpoint is dialled, and the endpoint id is
always required, since it is what the connection is checked against. A
driver dials the addresses of its own transport and ignores the others, so
one record can describe a node that is reachable in several ways, and a
transport added later needs no change to the protocol.

This is deliberately not a DHT. It is a few hundred lines that behave the
same on every transport, including ones that have no notion of Kademlia,
and it is enough for the network sizes this project is aimed at. The crate
only carries the records; deciding whom to remember and whom to dial is
the node's business (see `borax-node`).

Listening on `0.0.0.0` advertises every local interface address, which is
what you want on a LAN. A node behind a forwarded port should set
`Libp2pConfig::advertise` to its public address. An iroh endpoint
advertises its endpoint id, which is enough for others to find it. Set
`IrohConfig::port` on an endpoint that others are pointed at by address,
so that the address stays the same across restarts, and
`IrohConfig::advertise` to give out a public address or DNS name.

### Starting a driver

```rust,ignore
use borax_network::hello::{LocalNode, PeerRole};
use borax_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork};

let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
config.listen = vec!["/ip4/0.0.0.0/tcp/4001".parse()?];
config.dial = vec!["/ip4/203.0.113.7/tcp/4001".parse()?];

let local = LocalNode::new(genesis.block().hash(), PeerRole::Node);
let network = Libp2pNetwork::new(&identity, local, config)?;

let (commands, driver_commands) = async_channel::bounded(64);
let (driver_events, events) = async_channel::bounded(64);
tokio::spawn(network.run(driver_commands, driver_events));

// `commands` and `events` are what borax-node's runner takes.
```

The iroh driver follows the same pattern with its own config type.

The transport key (`Keypair` here, `SecretKey` for iroh) is separate from
the chain identity. Keep it between restarts so the node's address stays
the same.

### Several transports at once

`multi::MultiNetwork` makes any number of drivers look like one:

```rust,ignore
let mut multi = MultiNetwork::new();
multi.add(libp2p_commands, libp2p_events);
multi.add(iroh_commands, iroh_events);
tokio::spawn(multi.run(driver_commands, driver_events));
```

A node set up like this is a peer on both networks. When it receives a
block from an embedded device over iroh it validates it and announces it
to all of its peers, including those on libp2p. That is the whole of the
bridge
between the two: there is no translation step, because every transport
carries identical frames.

### Clients

A wallet does not need the event-driven interface a node uses.
`client::Client` wraps the same channels as "send a request, await the
answer":

```rust,ignore
let local = LocalNode::new(genesis_hash, PeerRole::Client);
// ... start any driver with `local`, then:
let mut client = Client::new(commands, events);
let node = client.node().await?;
let account = client.account(node.peer, my_key).await?;
```

## Protocol identifiers

| transport | purpose | identifier |
|---|---|---|
| libp2p | hello handshake | `/borax/hello/1` |
| libp2p | requests | `/borax/req/1` |
| iroh | ALPN | `borax/1` |

On iroh, the first byte of each stream is `0` for a hello and `1` for a
request.

## Limits

- The hello proves that a chain key and a transport identity belong to the
  same party. Pending handshakes count toward the transport connection
  limit. Request rates, temporary bans and sync scores are node policies.
- Frame sizes are bounded by what each side announces in its hello
  (64 KiB by default). A block that does not fit in a frame cannot be sent;
  producers budget against their local limit. Use compatible limits on all nodes.
- Both drivers need `std` and Tokio. There is no transport for targets
  without them.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you state otherwise, any contribution you submit
for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.
