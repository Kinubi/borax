//! What the node engine needs from the device: a clock and a timer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use borax_node::runner;

/// The ESP-IDF implementation of the runner's platform trait. Timers come
/// from the Tokio runtime the node runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct EspPlatform;

impl runner::Platform for EspPlatform {
    /// Wall-clock time, which is only meaningful after SNTP has set it.
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64)
    }

    async fn sleep_ms(&self, duration_ms: u64) {
        tokio::time::sleep(Duration::from_millis(duration_ms)).await;
    }
}
