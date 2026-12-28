# Deploying a Borax network

This guide takes you from nothing to a running network: a chain
definition, a few validators on servers, and laptops, wallets and embedded
boards joining from elsewhere. It assumes you can administer a Linux
machine and have read the [README](../README.md).

Read [What this is not ready for](#what-this-is-not-ready-for) before you
put anything of value on a chain.

For recovery checks and measurement limits, see the [release validation guide](validation.md).

## The parts

| part | what it is | how many |
|---|---|---|
| genesis file | the definition of the chain: parameters and starting accounts | one, identical on every node |
| validators | always-on nodes with stake, which take turns proposing blocks | one or more |
| bootstrap nodes | nodes at stable, published addresses that newcomers connect to first | two or three; validators can double as these |
| followers | nodes that keep and check the chain but do not propose | any number |
| wallets | programs that hold a key and talk to a node | any number |

The programs are the examples in this repository. There are no prebuilt
binaries; build them from source on, or for, the machines that run them:

```sh
git clone https://github.com/Kinubi/borax
cd borax
cargo build --release -p borax-runtime -p borax-wallet
# target/release/borax-runtime and target/release/borax-wallet
```

The rest of this guide calls them `borax-runtime` and `borax-wallet` as if
they were on the `PATH`.

## 1. Create the chain

On the machine that will be the first validator:

```sh
borax-runtime init --data-dir /var/lib/borax --genesis genesis.json --chain-id 42
```

This creates the node's identity in `/var/lib/borax/identity.key` and
writes a `genesis.json` in which that identity owns every coin and is the
only validator. `--balance` and `--stake` set the two amounts.

Edit `genesis.json` before the first start if you want to change the
chain. Nothing in it can be changed afterwards.

| field | meaning |
|---|---|
| `chain_id` | Part of every signature. Pick a number no other chain you use has. |
| `genesis_time_ms` | When slot 0 starts, as unix time in milliseconds. |
| `slot_duration_ms` | Length of a slot. One block can be proposed per slot. |
| `epoch_length` | Slots per epoch. The validator set changes at epoch boundaries. |
| `min_stake` | Smallest stake that makes an account a validator. |
| `unstake_lock_epochs` | How long withdrawn stake stays locked. |
| `block_reward` | Coins created for the proposer of each block. |
| `max_block_transactions` | Cap on transactions per block. |
| `finality_depth` | Blocks this far below the head are treated as final. |
| `accounts` | Starting balances and stakes, by address. |

To start with several validators, collect each one's address and add an
account for it with a stake of at least `min_stake`. On each of the other
machines:

```sh
borax-runtime address --data-dir /var/lib/borax
```

prints the address, creating the identity if there is none yet.

Two things to get right:

- Every node must have a byte-for-byte equivalent chain definition. Nodes
  whose genesis differs refuse each other at the handshake, silently
  unless you run with `RUST_LOG=debug`.
- `init` sets `genesis_time_ms` to the moment it runs. If the validators
  start hours later, the chain begins with a long run of empty slots,
  which is harmless. If you want a tidy start, set the field to a time
  shortly in the future and start the validators before it.

Distribute `genesis.json` to everyone who will run a node or a wallet. It
contains no secrets.

## 2. Run the validators

Each validator needs:

- a data directory on persistent storage;
- an inbound TCP port, 4001 by default, open in the host firewall and any
  cloud firewall in front of it;
- a clock kept right by NTP or chrony. Slots are derived from wall-clock
  time, and blocks more than one slot in the future are ignored;
- its address in the genesis file with stake, or stake added later (see
  [Adding a validator](#adding-a-validator)).

Start the first one:

```sh
borax-runtime run \
    --data-dir /var/lib/borax \
    --genesis /etc/borax/genesis.json \
    --validator \
    --listen /ip4/0.0.0.0/tcp/4001 \
    --advertise /ip4/203.0.113.7/tcp/4001
```

`--advertise` is the address other machines should use to reach this one.
Give it whenever the public address is not on one of the machine's own
interfaces, which is the usual case on cloud hosts and behind routers.
Without it the node tells its peers the addresses it is bound to.

The node prints its full address, ending in `/p2p/<peer id>`. The peer id
comes from `libp2p.key` in the data directory and stays the same as long
as that file does. Start the other validators with the first one as their
peer:

```sh
borax-runtime run \
    --data-dir /var/lib/borax \
    --genesis /etc/borax/genesis.json \
    --validator \
    --advertise /ip4/203.0.113.8/tcp/4001 \
    --peer /ip4/203.0.113.7/tcp/4001/p2p/<peer id of the first>
```

One `--peer` is enough to join. Nodes exchange signed address records and
connect to each other on their own, so the validators end up meshed
without each being told about all the others. Giving two or three
`--peer` addresses still makes sense: it removes the dependence on one
machine being up when a node starts.

### Keeping it running

Run the node under a service manager so that it restarts after a crash or
a reboot. A systemd unit, as a starting point:

```ini
[Unit]
Description=Borax node
After=network-online.target time-sync.target
Wants=network-online.target time-sync.target

[Service]
User=borax
ExecStart=/usr/local/bin/borax-runtime run \
    --data-dir /var/lib/borax \
    --genesis /etc/borax/genesis.json \
    --validator \
    --advertise /ip4/203.0.113.7/tcp/4001 \
    --peer /ip4/203.0.113.8/tcp/4001/p2p/<peer id>
Restart=always
RestartSec=5
StateDirectory=borax

[Install]
WantedBy=multi-user.target
```

A node that is stopped and started again continues from its database. It
records the last slot it proposed in before the block leaves the machine,
so a restart cannot make it propose twice for one slot.

Never run two nodes with the same `identity.key` as validators at the
same time. They would both propose in the same slots, which is exactly
what the slashing rule punishes: anyone who sees both blocks can submit
the proof, and the stake is lost.

### Protecting the keys

`identity.key` is the validator's account: its coins, its stake and its
right to propose. It is a hex file and is not encrypted. Restrict the data
directory to the service user, keep an offline copy, and treat a machine
whose file may have leaked as compromised.

`libp2p.key` and `iroh.key` only identify the node on the network. Losing
them changes the node's addresses and nothing else.

## 3. Publish the bootstrap addresses

Pick two or three nodes that will stay up at stable addresses and publish
their full addresses, peer id included, next to the genesis file. These
are what newcomers pass to `--peer`. A bootstrap node does nothing
special; it is an ordinary node that people know how to find.

A node is only handed to others if it advertises an address, so check
that each bootstrap node was started with the right `--advertise`.

### Letting in nodes behind NAT

A laptop on a home network usually cannot accept connections and may not
be able to reach port 4001 through a restrictive firewall. Start at least
one bootstrap node with `--iroh` as well:

```sh
borax-runtime run ... --iroh
```

It prints an iroh endpoint id. Nodes anywhere can then join by that id
alone, through hole punching or a relay, and the bootstrap node passes
blocks and transactions between the two networks as part of its normal
work. By default this uses the public relays and address lookup run by
the iroh project; `--iroh-direct` turns that off for networks that must
not depend on them, at the cost of needing socket addresses again.

A bootstrap node that others reach by address rather than by id alone
needs a fixed iroh port, and can be given a DNS name:

```sh
borax-runtime run ... --iroh --iroh-port 4002 \
    --iroh-advertise bridge.example.com:4002
```

Others then name it as `<endpoint id>@bridge.example.com:4002`, and the
node hands that same address to peers who ask it whom else to connect to. The name
is looked up each time they connect, so the node can move to another
address without anyone being reconfigured. The endpoint id is still
required: it is the node's public key and what the connection is checked
against, so a DNS name that has been pointed elsewhere cannot stand in for
the node.

## 4. Join as a follower

A follower keeps the chain and checks every block, and can serve wallets
and other nodes.

With a reachable address:

```sh
borax-runtime run --genesis genesis.json \
    --advertise /ip4/<public address>/tcp/4001 \
    --peer <bootstrap address>
```

From behind NAT:

```sh
borax-runtime run --genesis genesis.json \
    --listen /ip4/127.0.0.1/tcp/4001 \
    --iroh-peer <endpoint id of a bootstrap node>
```

The second form listens on the loopback interface only, which is enough
for a wallet on the same machine.

`--block-retention N` keeps only the last `N` blocks on disk. A node
started that way cannot serve the full history to a node that syncs from
genesis. Keep an archival node for independent verification from genesis.

### Joining from a trusted checkpoint

By default a new node verifies the chain from genesis. If only pruned peers
are available, an operator can instead vouch for a finalized snapshot. On a
trusted source running this version, find the latest `checkpoint at height
H: PIN` log line (also printed on restart once a snapshot exists). Confirm
the chain and height with the operator over an authenticated channel. **Do
not take the pin from an arbitrary peer.** The pin authenticates the bytes,
not the history leading up to them. It is not a block hash or a vote.

```sh
borax-runtime run --genesis genesis.json --data-dir fresh-follower \
    --peer "$SOURCE_MULTIADDR" --trusted-checkpoint "$PIN"
```

Use the 64 hex digits from the log and a fresh data directory. The source
serves only its current snapshot. If it rotates before download finishes,
confirm a new pin and restart the still-empty follower with it. A node
waiting for a pin does not propose blocks or silently switch to genesis
replay. To replay instead, omit the flag and use a fresh store and a peer
with full history.

After installation the node downloads newer blocks normally. Keep the same
pin or omit it on restart. A different pin cannot overwrite an initialized
chain. A node bootstrapped this way cannot supply earlier history, even
without `--block-retention`.

## 5. Use a wallet

A wallet needs the genesis file and the address of a node it trusts for
balances; the key never leaves the machine.

```sh
borax-wallet new
borax-wallet --genesis genesis.json --node /ip4/127.0.0.1/tcp/4001 balance
borax-wallet --genesis genesis.json transfer <address> 500
```

At the start every coin belongs to the accounts in the genesis file, so
the first transfers come from those keys:

```sh
borax-wallet --genesis genesis.json --key /var/lib/borax/identity.key \
    transfer <address> 50000
```

### Adding a validator

An account with at least `min_stake` at stake becomes a validator from the
next epoch.

```sh
# On the new machine: its address.
borax-runtime address --data-dir /var/lib/borax

# From an account with coins: fund it.
borax-wallet --genesis genesis.json transfer <node address> 50000

# With the node's own key: stake.
borax-wallet --genesis genesis.json --key /var/lib/borax/identity.key stake 20000

# Run it as a validator.
borax-runtime run --data-dir /var/lib/borax --genesis genesis.json \
    --validator --advertise <its address> --peer <bootstrap address>
```

Let the node finish syncing before its first epoch as a validator, or it
will miss its slots.

To retire a validator, `borax-wallet ... unstake <amount>` first. The
stake stops counting at once and returns to the balance after
`unstake_lock_epochs` epochs. Then stop the node.

## 6. Embedded nodes

`borax-esp` is a full node for ESP32 boards. Its settings are compiled
into the firmware:

```sh
cd examples/borax-esp
WIFI_SSID=... WIFI_PASS=... \
BORAX_GENESIS=/path/to/genesis.json \
BORAX_PEERS=<endpoint id>@bridge.example.com:4002 \
cargo run
```

The board joins Wi-Fi, sets its clock by SNTP, connects to the peers and
follows the chain, keeping the last 256 blocks. It speaks iroh only, and
for now without relays or address lookup, so `BORAX_PEERS` must name iroh
endpoints by id and by `host:port` or `ip:port`, and the board must be able
to exchange UDP with them. The peer to give it is a node started with `--iroh`: a
bootstrap node on the internet, or a desktop node on the same LAN. That
node is on libp2p as well and carries blocks and transactions between the
board and everyone else. From that one peer the board learns the iroh
addresses of others and connects to them itself.

The board logs its own iroh address at startup. Its endpoint id is kept in
flash and its port is fixed, so the address can be given to other nodes as
an `--iroh-peer`.

See the [borax-esp README](../examples/borax-esp/README.md) for hardware
and key storage.

## Checking that it works

For local monitoring, add `--observability` to `borax-runtime run`.
Probe `http://127.0.0.1:9090/health` for runner responsiveness and scrape
`/metrics` with Prometheus. See the [monitoring guide](../examples/borax-runtime/README.md#monitoring).
Check chain progress independently:

```sh
borax-wallet --genesis genesis.json --node <address> status
```

prints the node's head, slot and finalized height. On a healthy network:

- the head height grows by about one per slot while all validators are
  up, and more slowly when some are down, since their slots stay empty;
- every node reports the same head hash at the same height, give or take
  the newest block;
- the node's log shows `peer ... connected as Node` for each peer, and a
  `head` line per block.

`RUST_LOG=debug` shows why connections fail. The common causes:

| symptom | usual cause |
|---|---|
| no peers at all | firewall on the listening side, or a wrong peer id in `--peer` |
| connects, then drops at once | different genesis files |
| a node is never found by others | it has no `--advertise` and is not reachable at the addresses it listens on |
| follower stays at height 0 | check clock, history availability, and whether a peer still serves the requested pin |
| validator never proposes | not started with `--validator`, or its stake is below `min_stake`, or it staked in the current epoch |

## Upgrading

Stop the node, replace the binary, start it. The database and keys carry
over.

That is safe for changes that do not touch consensus. A change to how
blocks or transactions are validated has to reach every validator before
it takes effect, and there is no mechanism for scheduling that: no
version signalling and no activation height. Until one exists, the only
way to change the rules of a running chain is to stop all validators,
upgrade them, and start them together.

## What this is not ready for

Borax 0.1 is suitable for learning, experiments and private test
networks. It has not been audited. In particular:

- **Finality is a depth rule, not a vote.** Two parts of a network that
  are separated for longer than `finality_depth` blocks each finalize
  their own chain and will not merge again without someone wiping one
  side.
- **Keys are stored unencrypted**, and there is no support for hardware
  signers on servers.
- **Checkpoint trust is manual.** Without a trusted pin, new nodes need
  a peer with full history.
- **Monitoring is unauthenticated.** Keep the optional HTTP listener on
  loopback or behind an authenticated proxy.
- **Peer discovery limits what one malicious peer can do, not what many
  can.** A node whose first contacts are all hostile can be kept from the
  honest network; give nodes more than one bootstrap address.
- **Cached addresses can go stale.** Signed addresses survive restarts,
  but keep several reachable bootstrap peers configured. `--no-discovery`
  bypasses the cache.

[architecture.md](architecture.md) describes the design behind each of
these.
