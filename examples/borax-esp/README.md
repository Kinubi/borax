# borax-esp

A Borax node for the ESP32-P4.

> **Status.** The firmware is being moved from the TCP stack it used in
> version 0.1 to iroh, and does not build against the crates at this
> revision. The last revision at which it builds and runs is the `v0.1.0`
> tag. The rest of this page describes that version.

This is the same node as `borax-runtime`, built from the same crates. Block
validation, fork choice, sync, the transaction pool and block production
are the shared code in `borax-core` and `borax-node`, unchanged.
The firmware only supplies the parts that differ on a microcontroller:

| part | desktop | here |
|---|---|---|
| storage | sled | the NVS flash partition (`src/store.rs`) |
| identity | key file | a key in eFuse, or in NVS (`src/identity.rs`) |
| network | rust-libp2p | the `lite` stack from `borax-network` over ESP-IDF sockets (`src/socket.rs`) |
| clock | system time | system time, set by SNTP (`src/wifi.rs`) |
| settings | command line | build-time environment (`src/config.rs`) |

The device is a full peer: it validates every block itself, can serve
blocks to others, and can be a validator. It talks directly to `borax-runtime`
nodes, because the lite stack speaks the same libp2p protocols.

## Hardware

Written for an ESP32-P4 board with an ESP32-C6 providing Wi-Fi over
ESP-Hosted (SDIO), and 16 MB of flash. Other ESP-IDF targets should need
changes only in `sdkconfig.defaults`, `Cargo.toml` (`mcu`) and
`.cargo/config.toml` (`target`).

## Building and flashing

You need the ESP Rust toolchain (`espup`), `espflash` and `ldproxy`. The
first build downloads and builds ESP-IDF, which takes a while.

Settings are compiled in:

| variable | meaning |
|---|---|
| `WIFI_SSID`, `WIFI_PASS` | the network to join (WPA2) |
| `BORAX_PEERS` | nodes to connect to, as comma-separated `host:port` |
| `BORAX_GENESIS` | path to the chain's genesis file. Without it the firmware joins the built-in development chain |
| `BORAX_VALIDATOR` | `1` to propose blocks when this device is selected |
| `BORAX_LISTEN` | a TCP port to accept connections on. The device then also tells other nodes the address Wi-Fi gave it, so nodes it was not configured with can connect |

A complete session with a development chain looks like this. On a computer
on the same network, start a node that listens on all interfaces:

```sh
cargo run -p borax-runtime -- run --dev --validator
```

Then, from this directory, build, flash and watch the device:

```sh
WIFI_SSID=mynetwork WIFI_PASS=secret BORAX_PEERS=192.168.0.10:4001 cargo run
```

The device joins the network, sets its clock, connects to the node, syncs
the chain and then follows it block by block, logging each new head.

This directory is its own cargo workspace with its own target and
toolchain, so cargo commands must be run from here, or through the
`build-esp` and `run-esp` aliases at the repository root.

## Things to know

**The clock matters.** Slots are derived from wall-clock time. The device
waits for SNTP before starting the node and cannot run without a time
server.

**Storage is small and bounded.** The node keeps the last 256 blocks and a
state snapshot (`NodeConfig::embedded()`), in a 1 MiB NVS partition defined
in `partitions.csv`. It can restart from that, but it cannot serve the full
history to a node that syncs from genesis. NVS limits keys to 15
characters, so each record is stored under a digest of its real key.

**Identity.** If an ECDSA key is provisioned in eFuse and the chip is
revision 3.0 or later, the node signs with the hardware ECDSA peripheral
and the private key is never in memory. Otherwise it generates a key on
first boot and stores it in NVS in the clear. The same key is the device's
account on the chain and its libp2p identity. The log prints the address at
startup; send coins to it and stake from it like any other account.

**Blocks must fit in memory.** The device accepts frames up to 64 KiB.
A chain meant to include devices should keep `max_block_transactions` low
enough that a full block stays under that.

**One thread.** The node and the network stack run as two futures on one
thread with a 96 KiB stack. Nothing is spawned.
