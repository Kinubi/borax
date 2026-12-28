# borax-runtime

A Borax node for desktops and servers.

The node's behaviour is in `borax-node` and the transports are in
`borax-network`. This program only chooses the parts for one kind of
machine and connects them: sled for storage, key files for identity, the
system clock for time, libp2p (and optionally iroh) for the network. The
whole assembly is one function, `node::start`, of about a hundred lines.

## Trying it

Start a throwaway chain with one validator:

```sh
cargo run -p borax-runtime -- run --dev --validator
```

`--dev` uses a chain definition that is compiled in, with a validator key
that is public. It is for experiments only.

The node prints its libp2p address. In a second terminal, start a node that
follows it:

```sh
cargo run -p borax-runtime -- run --dev \
    --data-dir data-2 --listen /ip4/0.0.0.0/tcp/4002 \
    --peer /ip4/127.0.0.1/tcp/4001/p2p/<peer id printed by the first node>
```

Stop either node and start it again; it carries on from its database.

## A chain of your own

```sh
# Creates data/identity.key and a genesis file that makes it the validator.
cargo run -p borax-runtime -- init --chain-id 42

# Start the validator.
cargo run -p borax-runtime -- run --genesis genesis.json --validator
```

`genesis.json` holds the chain parameters and the starting accounts. Edit
it before the first start to change the slot length or to add accounts
(`borax-runtime address --data-dir <dir>` prints the address of another
node's identity). Every node must be started with an identical file; nodes
with different files refuse to connect to each other. The chain's clock
starts at `genesis_time_ms`, so create the file shortly before starting.

To add a validator later, send it coins and have it submit a stake
transaction; see the wallet example.

## Commands

```
borax-runtime init     [--data-dir DIR] [--genesis FILE] [--chain-id N] [--balance N] [--stake N]
borax-runtime run      [--data-dir DIR] (--genesis FILE | --dev) [--validator]
                    [--listen ADDR]... [--peer ADDR]...
                    [--advertise ADDR]... [--no-discovery]
                    [--iroh] [--iroh-peer ID[@HOST:PORT]]... [--iroh-port N] [--iroh-advertise HOST:PORT]...
                    [--iroh-direct]
                    [--block-retention N] [--trusted-checkpoint PIN]
                    [--observability [IP:PORT]]
borax-runtime address  [--data-dir DIR]
```

Set `RUST_LOG=debug` for more detail.

`--trusted-checkpoint` starts a fresh database from a trusted operator's
current finalized snapshot instead of verifying history from genesis.
See [joining from a trusted checkpoint](../../docs/deployment.md#joining-from-a-trusted-checkpoint)
for pin verification, rotation and restart instructions.

## Monitoring

HTTP is off by default. Use `run --dev --validator --observability` to
listen on `127.0.0.1:9090`, or specify `--observability 127.0.0.1:9100`.
There is no authentication or TLS. Keep the listener private.

```sh
curl -f http://127.0.0.1:9090/health
curl -f http://127.0.0.1:9090/metrics
```

`/health` checks runner responsiveness, not synchronisation or consensus.
Both endpoints return HTTP 503 if the runner stops or fails to reply within
two seconds. `/metrics` exposes Prometheus text gauges for head and finalised
height, connected and known peers, pending transactions, uptime in seconds
and the sync target (omitted when absent). `borax_*_total` counters reset on
restart. Local blocks also count as imports; transaction counts describe
local activity, not unique transactions across the chain.

## Finding peers

`--peer` names the nodes to stay connected to; one is enough to join. The
node asks its peers which other nodes they are connected to and connects
to some of those as well, so a network holds together when the node
everyone started from goes away.

For that to work a node has to tell others where to reach it. By default
it gives the addresses it listens on, which is right on a LAN. Behind a
router with a forwarded port, pass the outside address:

```sh
borax-runtime run --genesis genesis.json --peer <address> \
    --advertise /ip4/203.0.113.7/tcp/4001
```

Signed peer records survive restarts in the node database. `--no-discovery`
ignores the cache and restricts outbound connections to configured peers.

## Two networks at once

With `--iroh` the node also listens on an iroh endpoint and prints its
endpoint id. A node elsewhere, with no open port, can then join with:

```sh
borax-runtime run --genesis genesis.json --listen /ip4/127.0.0.1/tcp/0 \
    --iroh-peer <endpoint id>
```

An `--iroh-peer` may also carry where to find the endpoint, as
`<endpoint id>@<ip or host name>:<port>`. For that to stay valid, start
the node being pointed at with `--iroh-port N`, which fixes its UDP port. `--iroh-advertise HOST:PORT` makes the node
give that public address or DNS name to others in place of its local
addresses.

The first node is now a peer on both networks. Blocks from its libp2p
peers, including embedded devices running `borax-esp`, reach its iroh
peers and the other way round, because it validates and re-announces
everything it accepts. No separate bridge program is involved.

Build with `--no-default-features` to leave iroh out and shorten the
build.

## Files in the data directory

| file | contents |
|---|---|
| `identity.key` | the node's chain key; this is what holds its coins and stake |
| `libp2p.key` | the key behind its libp2p peer id |
| `iroh.key` | the key behind its iroh endpoint id |
| `db/` | blocks and state |

Key files are hex and are not encrypted. Protect the directory accordingly.

## Using it as a base

The crate is also a library. `node::start` returns a handle with a channel
for submitting transactions and a channel of notifications, so another
program can embed a node:

```rust,ignore
let running = borax_runtime::node::start(options).await?;
while let Ok(notification) = running.notifications.recv().await {
    // update a UI, feed an indexer, ...
}
```

To change one of the parts, copy `node::start` and replace it: implement
`KeyValueStore` for another database, pass a different `Identity`, or add
a transport to the `MultiNetwork`.
