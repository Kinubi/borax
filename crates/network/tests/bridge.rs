//! One node on two transports, joined with `MultiNetwork`.
#![cfg(all(feature = "libp2p", feature = "libp2p-lite", feature = "iroh"))]

mod common;

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use common::{identity, local_node, node, round_trip};
use rust_proof_core::crypto::Identity;
use rust_proof_network::driver::NetworkEvent;
use rust_proof_network::iroh::{self, IrohConfig, IrohNetwork, Reach, SecretKey};
use rust_proof_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork};
use rust_proof_network::lite::{LiteConfig, LiteNetwork, Platform};
use rust_proof_network::multi::MultiNetwork;
use rust_proof_network::service::BoxFuture;
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};

struct TokioPlatform;

impl Platform for TokioPlatform {
    type Socket = Compat<TcpStream>;

    fn connect(&self, address: SocketAddr) -> BoxFuture<io::Result<Self::Socket>> {
        Box::pin(async move { Ok(TcpStream::connect(address).await?.compat()) })
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

#[tokio::test]
async fn a_dual_stack_node_serves_peers_on_both_transports() {
    let (bridge, embedded, roaming) = (identity(1), identity(2), identity(3));

    // The bridge node: libp2p on one side, iroh on the other.
    let mut libp2p_config = Libp2pConfig::new(Keypair::generate_ed25519());
    libp2p_config.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    let mut libp2p_side = Libp2pNetwork::new(&bridge, local_node(), libp2p_config).unwrap();
    let tcp_port = libp2p_side.listen_addrs().await.unwrap()[0]
        .iter()
        .find_map(|part| match part {
            libp2p::multiaddr::Protocol::Tcp(port) => Some(port),
            _ => None,
        })
        .unwrap();

    let mut iroh_config = IrohConfig::new(SecretKey::generate());
    iroh_config.reach = Reach::Direct;
    let endpoint = iroh::bind(&iroh_config).await.unwrap();
    let iroh_address = endpoint.addr();
    let iroh_side = IrohNetwork::new(endpoint, &bridge, local_node(), iroh_config).unwrap();

    let mut multi = MultiNetwork::new();
    let (commands, driver_commands) = async_channel::bounded(16);
    let (driver_events, events) = async_channel::bounded(16);
    tokio::spawn(libp2p_side.run(driver_commands, driver_events));
    multi.add(commands, events);
    let (commands, driver_commands) = async_channel::bounded(16);
    let (driver_events, events) = async_channel::bounded(16);
    tokio::spawn(iroh_side.run(driver_commands, driver_events));
    multi.add(commands, events);

    let (bridge_node, commands, events) = node(&bridge);
    tokio::spawn(multi.run(commands, events));

    // An embedded node reaches the bridge over the lite stack.
    let lite_config = LiteConfig {
        dial: vec![SocketAddr::from(([127, 0, 0, 1], tcp_port))],
        ..LiteConfig::default()
    };
    let lite = LiteNetwork::new(TokioPlatform, &embedded, local_node(), lite_config).unwrap();
    let (embedded_node, commands, events) = node(&embedded);
    tokio::spawn(lite.run(commands, events));

    // A node without a public address reaches it over iroh.
    let mut iroh_config = IrohConfig::new(SecretKey::generate());
    iroh_config.reach = Reach::Direct;
    iroh_config.dial = vec![iroh_address];
    let endpoint = iroh::bind(&iroh_config).await.unwrap();
    let roaming_network = IrohNetwork::new(endpoint, &roaming, local_node(), iroh_config).unwrap();
    let (roaming_node, commands, events) = node(&roaming);
    tokio::spawn(roaming_network.run(commands, events));

    // The bridge sees both as ordinary peers.
    let mut seen = Vec::new();
    for _ in 0..2 {
        let NetworkEvent::PeerConnected { info } = bridge_node.event().await else {
            panic!("expected a connection");
        };
        seen.push(info.peer);
    }
    seen.sort();
    let mut expected = vec![embedded.peer_id(), roaming.peer_id()];
    expected.sort();
    assert_eq!(seen, expected);
    assert_eq!(embedded_node.connected().await.peer, bridge_node.peer);
    assert_eq!(roaming_node.connected().await.peer, bridge_node.peer);

    // Requests flow in every direction through the one command channel.
    round_trip(&bridge_node, &embedded_node, 1).await;
    round_trip(&bridge_node, &roaming_node, 2).await;
    round_trip(&embedded_node, &bridge_node, 3).await;
    round_trip(&roaming_node, &bridge_node, 4).await;
}
