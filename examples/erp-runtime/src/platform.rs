//! What the shared crates need from the device: sockets, timers and a
//! clock.

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use embassy_time::Timer;
use rust_proof_network::lite;
use rust_proof_network::service::BoxFuture;
use rust_proof_node::runner;

use crate::socket::TcpStream;

/// The ESP-IDF implementation of both platform traits.
#[derive(Debug, Clone, Copy, Default)]
pub struct EspPlatform;

impl lite::Platform for EspPlatform {
    type Socket = TcpStream;

    fn connect(&self, address: SocketAddr) -> BoxFuture<io::Result<Self::Socket>> {
        Box::pin(TcpStream::connect(address))
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(Timer::after(embassy_time::Duration::from_millis(
            duration.as_millis() as u64,
        )))
    }
}

impl runner::Platform for EspPlatform {
    /// Wall-clock time, which is only meaningful after SNTP has set it.
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64)
    }

    async fn sleep_ms(&self, duration_ms: u64) {
        Timer::after(embassy_time::Duration::from_millis(duration_ms)).await;
    }
}
