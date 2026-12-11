//! One node on two transports, joined with `MultiNetwork`.
#![cfg(all(feature = "libp2p", feature = "iroh"))]

mod common;

use borax_core::crypto::Identity;
use borax_network::driver::NetworkEvent;
use borax_network::iroh::{self, IrohConfig, IrohNetwork, Reach, SecretKey};
use borax_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork};
use borax_network::multi::MultiNetwork;
use common::{identity, local_node, node, round_trip};

#[tokio::test]
async fn a_dual_stack_node_serves_peers_on_both_transports() {
    let (bridge, server, roaming) = (identity(1), identity(2), identity(3));

    // The bridge node: libp2p on one side, iroh on the other.
    let mut libp2p_config = Libp2pConfig::new(Keypair::generate_ed25519());
    libp2p_config.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    let mut libp2p_side = Libp2pNetwork::new(&bridge, local_node(), libp2p_config).unwrap();
    let libp2p_addresses = libp2p_side.listen_addrs().await.unwrap();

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

    // A server reaches the bridge over libp2p.
    let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
    config.dial = libp2p_addresses;
    let server_network = Libp2pNetwork::new(&server, local_node(), config).unwrap();
    let (server_node, commands, events) = node(&server);
    tokio::spawn(server_network.run(commands, events));

    // A node without a public address, or an embedded device, reaches it
    // over iroh.
    let mut iroh_config = IrohConfig::new(SecretKey::generate());
    iroh_config.reach = Reach::Direct;
    iroh_config.dial = vec![iroh_address.into()];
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
    let mut expected = vec![server.peer_id(), roaming.peer_id()];
    expected.sort();
    assert_eq!(seen, expected);
    assert_eq!(server_node.connected().await.peer, bridge_node.peer);
    assert_eq!(roaming_node.connected().await.peer, bridge_node.peer);

    // Requests flow in every direction through the one command channel.
    round_trip(&bridge_node, &server_node, 1).await;
    round_trip(&bridge_node, &roaming_node, 2).await;
    round_trip(&server_node, &bridge_node, 3).await;
    round_trip(&roaming_node, &bridge_node, 4).await;
}
