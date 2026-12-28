# borax-node

The node engine for the Borax proof-of-stake chain.

`borax-core` defines what a valid block is. This crate does everything
else a node has to do: follow the chain, choose between forks, keep a
transaction pool, sync with peers, propose blocks when it is a validator,
and report validators that sign two blocks for one slot.

It is `no_std + alloc`. It never opens a socket, touches a file or spawns a
thread, so the same engine runs on a server and on a microcontroller. A host
program, called a runtime here, supplies the three things the engine cannot
do itself:

| the runtime provides | as |
|---|---|
| durable storage | an implementation of `store::KeyValueStore` |
| a network | any transport that speaks the `borax-network` driver contract |
| time | an implementation of `runner::Platform` (a clock and a sleep) |

## Using it

Most runtimes only need `runner::run`:

```rust,ignore
use borax_node::config::NodeConfig;
use borax_node::engine::NodeEngine;
use borax_node::runner::{self, NodeChannels};

let engine = NodeEngine::new(&genesis, Box::new(store), Box::new(identity), NodeConfig::default())?;

// The transport gives you one end of each network channel.
let channels = NodeChannels { network_events, network_commands, local_commands, notifications };
runner::run(engine, platform, channels).await?;
```

`local_commands` lets the host submit transactions or shut the node down.
`notifications` reports what the node is doing (new head, block produced,
peer dropped, and so on); reading it is optional.

If you want to drive the node yourself, for a simulation or a test, use the
engine directly. It is a plain state machine:

```rust
use borax_core::crypto::SoftwareIdentity;
use borax_core::genesis::Genesis;
use borax_node::config::NodeConfig;
use borax_node::engine::{NodeEngine, NodeInput};
use borax_node::store::MemoryStore;

let genesis = Genesis::development();
let validator = SoftwareIdentity::new(Genesis::development_signing_key());
let config = NodeConfig { produce_blocks: true, ..NodeConfig::default() };

let mut node = NodeEngine::new(
    &genesis,
    Box::new(MemoryStore::new()),
    Box::new(validator),
    config,
)
.unwrap();

let slot_ms = genesis.params.slot_duration_ms;
node.step(slot_ms, NodeInput::Tick);
node.step(2 * slot_ms, NodeInput::Tick);
assert_eq!(node.status().head_height, 2);
```

Every call to `step` takes the current time and one input (a timer tick, a
network event, or a locally submitted transaction) and returns the commands
to send to the network and the notifications to show. `next_wake_ms` says
when the next tick is needed.

## What the engine does

**Fork choice.** Blocks above the last finalized block are kept in memory
as a tree. The head is the highest block; ties go to the earlier slot, then
to the lower hash. A block is final once it is `finality_depth` blocks below
the head, and branches that do not descend from it are discarded.

**Storage.** Blocks are written as they are accepted. Every
`snapshot_interval` finalized blocks the engine stores the full state at
that block; on restart it loads the snapshot and replays the blocks above
it. With `block_retention` set, old blocks are deleted, which keeps flash
usage flat on small devices at the cost of not being able to serve peers
that sync from genesis.

**Sync.** One block download runs at a time. The node prefers reliable
sources, then higher tips. Failed downloads cool down for one request timeout
while another peer can take over. If a peer announces a block on a fork the node has not seen, the node
fetches that fork from the last finalized height.

**Checkpoint bootstrap.** For a fresh store, set `NodeConfig::trusted_checkpoint`
to a pin obtained independently from a trusted operator's `Chain::checkpoint_pin()`.
Only the latest finalized snapshot is served. The node verifies the pin,
signature and roots before installing it and syncing later blocks. This skips
historical validation; leave the pin unset to replay from genesis instead.
`max_checkpoint_bytes` caps the encoded bundle (8 MiB by default, 256 KiB
with `embedded()`). Budget additional memory for decoded state and storage
reads. Zero disables serving and must not be used to download a checkpoint.

**Transaction pool.** Transactions are queued per sender in sequence order
and offered to block production by fee. A transaction with the same sender
and sequence replaces a pending one only if it pays a higher fee. When the
pool is full the cheapest transaction is evicted. Transactions in blocks
that lose a reorganisation go back into the pool.

**Block production.** Transactions are selected to fit `max_frame_len`
including header and protocol overhead. With `produce_blocks` enabled, the node proposes in
the slots where its identity is the selected validator. The last proposed
slot is stored before the block leaves the node, so a restart cannot cause a
second, conflicting proposal for the same slot.

**Slashing.** The engine remembers one signed header per validator and slot.
A second, different header is evidence of equivocation, and the engine
submits a slash transaction containing both.

**Peer limits.** `max_connections` caps connected identities across transports.
Exceeding `requests_per_second` in a one-second window or sending an invalid
block causes disconnection and a temporary ban for `ban_duration_ms`.

**Peer discovery.** The engine collects the addresses its transports
report, signs them into a record, and answers `Peers` requests with that
record and those of its connected peers. It asks one peer for records on
connecting and once per `discovery_interval_ms` after that, keeps up to
`max_known_peers` of them, and dials known nodes while fewer than
`target_peers` are connected. Unreachable nodes are retried with growing
gaps and then forgotten. Setting `discovery_interval_ms` to `None` turns
all of this off. Signed records are saved on change and verified again on
restart, so discovery can resume without an active bootstrap connection.

## Configuration

`NodeConfig` holds per-node settings: frame and page sizes, block retention,
snapshot interval, pool capacity, the request timeout and peer discovery.
None of them
affect consensus. `NodeConfig::embedded()` is a starting point for
constrained devices.

## Limits

- Nodes need a wall clock that is roughly right, because slots are derived
  from the time since genesis. Blocks more than one slot in the future are
  ignored.
- Finality is a local depth rule, not a vote. Two halves of a network that
  are separated for longer than `finality_depth` blocks will not merge
  again on their own.
- Pruned and checkpoint-bootstrapped nodes cannot serve full genesis replay.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you state otherwise, any contribution you submit
for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.
