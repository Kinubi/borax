//! Optional, unauthenticated HTTP endpoints for local monitoring.

use std::fmt::Write;
use std::time::Duration;

use async_channel::Sender;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use borax_node::nodestats::NodeStats;
use borax_node::runner::LocalCommand;
use tokio::net::TcpListener;

use crate::node::request_stats;

/// Serve until the caller drops the server future or the listener fails.
pub async fn serve(listener: TcpListener, commands: Sender<LocalCommand>) -> std::io::Result<()> {
    let app = Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .with_state(commands);
    axum::serve(listener, app).await
}

async fn snapshot(commands: &Sender<LocalCommand>) -> Result<NodeStats, StatusCode> {
    match tokio::time::timeout(Duration::from_secs(2), request_stats(commands)).await {
        Ok(Ok(stats)) => Ok(stats),
        Ok(Err(error)) => {
            log::warn!("node statistics unavailable: {error}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
        Err(_) => {
            log::warn!("node statistics request timed out");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

async fn health(State(commands): State<Sender<LocalCommand>>) -> Result<&'static str, StatusCode> {
    snapshot(&commands).await?;
    Ok("ok\n")
}

async fn metrics(
    State(commands): State<Sender<LocalCommand>>,
) -> Result<impl IntoResponse, StatusCode> {
    let stats = snapshot(&commands).await?;
    let counters = stats.node_counters;
    let mut body = String::new();
    for (name, value) in [
        ("head_height", Some(stats.head_height)),
        ("finalized_height", Some(stats.finalized_height)),
        ("connected_peers", Some(stats.connected_peers as u64)),
        ("known_peers", Some(stats.known_peers as u64)),
        (
            "pending_transactions",
            Some(stats.pending_transactions as u64),
        ),
        ("sync_target", stats.sync_target),
    ] {
        if let Some(value) = value {
            writeln!(body, "# TYPE borax_{name} gauge\nborax_{name} {value}").unwrap();
        }
    }
    writeln!(
        body,
        "# TYPE borax_uptime_seconds gauge\nborax_uptime_seconds {}.{:03}",
        stats.uptime_ms / 1000,
        stats.uptime_ms % 1000
    )
    .unwrap();
    for (name, value) in [
        ("blocks_produced", counters.blocks_produced),
        ("blocks_imported", counters.blocks_imported),
        ("reorgs", counters.reorgs),
        ("storage_errors", counters.storage_errors),
        ("transactions_received", counters.transactions_received()),
        ("transactions_accepted", counters.transactions_accepted),
        ("transactions_rejected", counters.transactions_rejected),
        ("transactions_included", counters.transactions_included),
    ] {
        writeln!(
            body,
            "# TYPE borax_{name}_total counter\nborax_{name}_total {value}"
        )
        .unwrap();
    }
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn get_path(addr: std::net::SocketAddr, path: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        response
    }

    #[tokio::test]
    async fn endpoints_query_the_runner_and_report_unavailability() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = async_channel::bounded(1);
        let server = tokio::spawn(serve(listener, tx));
        let runner = tokio::spawn(async move {
            let mut stats = NodeStats {
                uptime_ms: 1005,
                ..Default::default()
            };
            stats.node_counters.transactions_accepted = 3;
            stats.node_counters.transactions_rejected = 2;
            for target in [None, None, Some(42)] {
                stats.sync_target = target;
                let LocalCommand::GetStats(reply) = rx.recv().await.unwrap() else {
                    panic!("expected statistics request");
                };
                reply.try_send(stats).unwrap();
            }
        });
        let health = get_path(addr, "/health").await;
        assert!(health.starts_with("HTTP/1.1 200") && health.ends_with("ok\n"));
        let metrics = get_path(addr, "/metrics").await;
        assert!(metrics.contains("text/plain; version=0.0.4"));
        assert!(metrics.contains("borax_uptime_seconds 1.005\n"));
        assert!(metrics.contains("borax_transactions_received_total 5\n"));
        assert!(!metrics.contains("borax_sync_target"));
        assert!(
            get_path(addr, "/metrics")
                .await
                .contains("borax_sync_target 42\n")
        );
        runner.await.unwrap();
        for path in ["/health", "/metrics"] {
            assert!(get_path(addr, path).await.starts_with("HTTP/1.1 503"));
        }
        server.abort();
    }
}
