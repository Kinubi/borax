# Release validation

The [CI workflow](../.github/workflows/ci.yml) runs workspace tests and lint,
checks transport features independently and builds the portable libraries for
bare metal. The socket suite also runs without iroh. It stops a follower,
waits for two more validator blocks and checks catch-up from disk. The node
simulation separates validators for 12 slots with a 16-block finality depth
and checks the original shared hash after convergence. This does not cover
conflicting finalised histories.

## ESP32-P4

From `examples/borax-esp`, use the [firmware setup](../examples/borax-esp/README.md)
and record the toolchain and revision alongside the results:

```sh
git rev-parse HEAD
rustc -Vv
cargo fmt --check
cargo clippy --locked -- -D warnings
cargo build --release --locked
```

Local build: nightly 1.99.0 (375b1431b), `riscv32imafc-esp-espidf`.
The following observations are from an earlier runtime-resilience board run,
not a hardware test of the release build. Starting at height 403, the board
reported 397 KiB free internal RAM, 32,571 KiB free PSRAM, 62 KiB minimum
remaining stack and 3,639/32,256 NVS entries. During a Wi-Fi outage the
reported heap minima reached 396 and 32,569 KiB. Link loss was detected in
1.28 s; the same IP returned after 39.79 s. SNTP restarted. The trace did
not establish a successful clock update or subsequent block catch-up.

## Seven-day soak (pending)

1. Run two desktop validators and three ESP32 followers on the same genesis.
   Record identities, revision, build profile, configuration and initial hashes.
   Collect desktop metrics and serial logs every minute. Separate startup
   samples from steady state. Health alone does not demonstrate progress.
2. Interrupt Wi-Fi, restore it with both unchanged and changed DHCP leases,
   withhold and restore NTP, and power-cycle one follower at a time. Verify
   clock agreement and new blocks after recovery. Record outage duration,
   catch-up time, failures and manual intervention.
3. After pruning, bootstrap a fresh desktop follower with an independently
   pinned checkpoint as described in the [deployment guide](deployment.md).
   The ESP example does not expose a checkpoint pin. Compare full canonical
   hashes at a common finalised height before pruning, not just heights.
4. Report minimum heap, largest block and stack headroom. Sum written and
   skipped chain blob bytes over matching intervals and divide by imported
   blocks for a linear workload. The first sample includes startup. Skipped
   bytes estimate redundant writes avoided; these counts exclude deletes,
   NVS metadata, garbage collection and physical erase cycles. NVS occupancy
   is not a write counter. No board write baseline has yet been collected.
