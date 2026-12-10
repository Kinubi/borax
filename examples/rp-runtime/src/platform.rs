//! The clock the node engine runs on.

use std::time::Duration;

use rust_proof_node::runner::Platform;

use crate::genesis::unix_time_ms;

/// System time and Tokio timers.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioPlatform;

impl Platform for TokioPlatform {
    fn now_ms(&self) -> u64 {
        unix_time_ms()
    }

    async fn sleep_ms(&self, duration_ms: u64) {
        tokio::time::sleep(Duration::from_millis(duration_ms)).await;
    }
}
