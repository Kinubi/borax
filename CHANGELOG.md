# Changelog

## 0.3.0 (unreleased)

- Bootstrap from a pruned peer using an independently trusted checkpoint.
  Genesis replay remains the default. See the [operator guide](docs/deployment.md).
- Persist verified peer addresses, retry stalled downloads with other peers,
  limit requests and connections, and keep produced blocks within frame limits.
- Query node statistics and optionally expose `/health` and `/metrics` with
  `--observability`. The unauthenticated listener defaults to loopback.
- Retry Wi-Fi and clock synchronisation on ESP32, report memory and storage
  usage, and skip unchanged chain writes. A changed IP restarts the node
  from flash and loses pending in-memory transactions.
- See [validation](docs/validation.md) for automated coverage, hardware
  observations and outstanding soak tests.
