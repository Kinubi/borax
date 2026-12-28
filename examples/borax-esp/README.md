# borax-esp

A Borax node for the ESP32-P4.

This is the same node as `borax-runtime`, built from the same crates. Block
validation, fork choice, sync, the transaction pool and block production
are the shared code in `borax-core` and `borax-node`, unchanged.
The firmware only supplies the parts that differ on a microcontroller:

| part | desktop | here |
|---|---|---|
| storage | sled | the NVS flash partition (`src/store.rs`) |
| identity | key file | a key in eFuse, or in NVS (`src/identity.rs`) |
| network | rust-libp2p, optionally iroh | iroh, with a pure-Rust TLS backend (`src/crypto.rs`) |
| clock | system time | system time, set by SNTP (`src/wifi.rs`) |
| settings | command line | build-time environment (`src/config.rs`) |

The device is a full peer: it validates every block itself, can serve
blocks to others, and can be a validator. It talks to other iroh endpoints:
other devices, and any `borax-runtime` node started with `--iroh`. Such a
node is also on libp2p and passes blocks and transactions between the two,
which is how the device reaches the rest of the network.

## Hardware

Written for an ESP32-P4 board with an ESP32-C6 providing Wi-Fi over
ESP-Hosted (SDIO), 16 MB of flash and in-package PSRAM. iroh and Tokio use
far more memory than the lite TCP stack the firmware had in version 0.1,
and the heap lives in PSRAM. Other ESP-IDF targets should need
changes only in `sdkconfig.defaults`, `Cargo.toml` (`mcu`) and
`.cargo/config.toml` (`target`).

## Building and flashing

You need the ESP Rust toolchain (`espup`), `espflash` and `ldproxy`. The
first build downloads and builds ESP-IDF, which takes a while.

Settings are compiled in:

| variable | meaning |
|---|---|
| `WIFI_SSID`, `WIFI_PASS` | the network to join (WPA2) |
| `BORAX_PEERS` | nodes to stay connected to: comma-separated iroh addresses, each an endpoint id followed by `@ip:port` or `@host:port` |
| `BORAX_GENESIS` | path to the chain's genesis file. Without it the firmware joins the built-in development chain |
| `BORAX_VALIDATOR` | `1` to propose blocks when this device is selected |
| `BORAX_PORT` | UDP port of the device's iroh endpoint; 4001 if unset |

A complete session with a development chain looks like this. On a computer
on the same network, start a node with iroh enabled and without the public
relays:

```sh
cargo run -p borax-runtime -- run --dev --validator --iroh --iroh-direct \
    --iroh-port 4002
```

It prints its iroh endpoint id, and an `iroh address` line for each
network interface in the form the device needs. Then, from this directory, build, flash and
watch the device, giving it that id and the computer's address, or a host
name the device can resolve, and iroh port:

```sh
WIFI_SSID=mynetwork WIFI_PASS=secret \
BORAX_PEERS=<endpoint id>@192.168.0.10:4002 cargo run
```

The device joins the network, sets its clock, connects to the node, syncs
the chain and then follows it block by block, logging each new head.

When the node starts and every 60 seconds thereafter, the info log reports
free, minimum free and largest contiguous memory for internal RAM and PSRAM,
minimum remaining node stack, Wi-Fi RSSI and NVS entries used versus total.
Unavailable Wi-Fi or NVS readings appear as `N/A`.

It also works the other way round, which helps when the computer's
firewall refuses inbound connections. The device logs its own address at
startup as `iroh address <endpoint id>@<ip>:<port>`. Flash it without
`BORAX_PEERS` and give that address to the desktop node:

```sh
cargo run -p borax-runtime -- run --dev --validator --iroh-direct \
    --iroh-peer <endpoint id>@192.168.0.104:4001
```

The endpoint id comes from a key created on first boot and kept in flash,
and the port is fixed, so the address stays the same across restarts.

This directory is its own cargo workspace with its own target and
toolchain, so cargo commands must be run from here, or through the
`build-esp` and `run-esp` aliases at the repository root.

## Things to know

**The clock matters.** Slots are derived from wall-clock time. The device
waits for SNTP before starting the node and cannot run without a time
server. Wi-Fi retries back off from one second to one minute. Startup retries
time queries until the clock is set. Once running, the device checks the link
every five seconds and restarts SNTP after reconnecting or two hours without
a successful update. A changed DHCP address restarts the node from NVS to
advertise the new address; pending in-memory transactions are lost on restart.
Unchanged chain records are not rewritten to flash.

**Storage is small and bounded.** The node keeps the last 256 blocks and a
state snapshot (`NodeConfig::embedded()`), in a 1 MiB NVS partition defined
in `partitions.csv`. It can restart from that, but it cannot serve the full
history to a node that syncs from genesis. NVS limits keys to 15
characters, so each record is stored under a digest of its real key.

**Identity.** If an ECDSA key is provisioned in eFuse and the chip is
revision 3.0 or later, the node signs with the hardware ECDSA peripheral
and the private key is never in memory. Otherwise it generates a key on
first boot and stores it in NVS in the clear. The same key is the device's
account on the chain. The log prints the address at startup; send coins to
it and stake from it like any other account. The iroh endpoint has a
second key of its own, because iroh needs an Ed25519 key and the chain key
is P-256; it is stored in NVS.

**Blocks must fit in memory.** The device accepts frames up to 64 KiB.
A chain meant to include devices should keep `max_block_transactions` low
enough that a full block stays under that.

**Direct connections only.** The endpoint is set up without iroh's relay
servers and address lookup, so peers must be given with a socket address
and the device must be able to exchange UDP with them. Using the relays
means making TLS connections to them, and the firmware does not yet carry
what it needs to verify their certificates. iroh's own ESP32 example turns
that verification off; this firmware does not, and goes without relays
instead.

**The TLS backend is pure Rust.** iroh's usual one does not build for this
chip. `src/crypto.rs` and the `rustls-rustcrypto` fork it wraps come from
iroh's ESP32 example. They have not been audited, and the fork is a git
dependency on a branch its authors describe as experimental.

**One runtime thread.** The node and the network stack run on a
single-threaded Tokio runtime on a thread with a 96 KiB stack. Tokio keeps
one more small thread for name lookups.

**Builds are slow.** Link-time optimisation is on in every profile, because
without it the firmware does not fit the chip's instruction RAM. The image
is about 4.4 MiB, in a 6 MiB app partition.
