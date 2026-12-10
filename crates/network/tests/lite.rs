#![cfg(feature = "libp2p-lite")]

mod common;

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use borax_network::lite::{LiteConfig, LiteNetwork, Platform};
use borax_network::service::BoxFuture;
use common::{exercise, identity, local_node, node};
use futures::stream;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};

/// The lite stack on Tokio sockets.
struct TokioPlatform;

impl Platform for TokioPlatform {
    type Socket = Compat<TcpStream>;

    fn connect(&self, address: SocketAddr) -> BoxFuture<io::Result<Self::Socket>> {
        Box::pin(async move {
            let socket = TcpStream::connect(address).await?;
            socket.set_nodelay(true)?;
            Ok(socket.compat())
        })
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

fn dialing(address: SocketAddr) -> LiteConfig {
    LiteConfig {
        dial: vec![address],
        redial_interval: Duration::from_millis(300),
        ..LiteConfig::default()
    }
}

#[cfg(feature = "libp2p")]
mod with_libp2p {
    use super::*;
    use borax_network::driver::NetworkCommand;
    use borax_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork, Multiaddr};

    fn socket_addr(address: &Multiaddr) -> SocketAddr {
        use libp2p::multiaddr::Protocol;
        let mut ip = None;
        let mut port = None;
        for part in address.iter() {
            match part {
                Protocol::Ip4(v4) => ip = Some(v4.into()),
                Protocol::Tcp(p) => port = Some(p),
                _ => {}
            }
        }
        SocketAddr::new(ip.unwrap(), port.unwrap())
    }

    #[tokio::test]
    async fn lite_node_dials_a_libp2p_node() {
        let (full, small) = (identity(1), identity(2));

        let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
        config.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        let mut network = Libp2pNetwork::new(&full, local_node(), config).unwrap();
        let address = socket_addr(&network.listen_addrs().await.unwrap()[0]);
        let (full_node, commands, events) = node(&full);
        tokio::spawn(network.run(commands, events));

        let lite = LiteNetwork::new(TokioPlatform, &small, local_node(), dialing(address)).unwrap();
        let (lite_node, commands, events) = node(&small);
        tokio::spawn(lite.run(commands, events));

        // `exercise` ends with the full node dropping the lite node, which
        // then dials again.
        exercise(&full_node, &lite_node).await;
        assert_eq!(full_node.connected().await.peer, lite_node.peer);
        assert_eq!(lite_node.connected().await.peer, full_node.peer);
        exercise_again(&lite_node, &full_node).await;
    }

    #[tokio::test]
    async fn libp2p_node_dials_a_lite_node() {
        let (full, small) = (identity(1), identity(2));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let lite = LiteNetwork::new(TokioPlatform, &small, local_node(), LiteConfig::default())
            .unwrap()
            .with_incoming(accepting(listener));
        let lite_peer_id = lite.peer_id();
        let (lite_node, commands, events) = node(&small);
        tokio::spawn(lite.run(commands, events));

        // Dialling with the peer id in the address checks that the lite
        // node proves the identity it advertises.
        let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
        config.dial = vec![
            format!("/ip4/127.0.0.1/tcp/{port}/p2p/{lite_peer_id}")
                .parse()
                .unwrap(),
        ];
        let network = Libp2pNetwork::new(&full, local_node(), config).unwrap();
        let (full_node, commands, events) = node(&full);
        tokio::spawn(network.run(commands, events));

        exercise(&lite_node, &full_node).await;
    }

    #[tokio::test]
    async fn each_stack_dials_what_the_other_advertises() {
        let (full, small) = (identity(1), identity(2));

        // A libp2p node advertises its listener; the lite node dials it.
        let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
        config.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        let network = Libp2pNetwork::new(&full, local_node(), config).unwrap();
        let (full_node, commands, events) = node(&full);
        tokio::spawn(network.run(commands, events));
        let full_address = full_node.local_address().await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LiteConfig {
            advertise: vec![listener.local_addr().unwrap()],
            ..LiteConfig::default()
        };
        let lite = LiteNetwork::new(TokioPlatform, &small, local_node(), config)
            .unwrap()
            .with_incoming(accepting(listener));
        let (lite_node, commands, events) = node(&small);
        tokio::spawn(lite.run(commands, events));
        let lite_address = lite_node.local_address().await;

        lite_node.dial(full_address, &full_node).await;
        exercise_again(&lite_node, &full_node).await;

        // And the other way round, after the first connection is closed.
        full_node
            .send(NetworkCommand::Disconnect {
                peer: lite_node.peer,
            })
            .await;
        assert_eq!(lite_node.disconnected().await, full_node.peer);
        assert_eq!(full_node.disconnected().await, lite_node.peer);
        full_node.dial(lite_address, &lite_node).await;
        exercise_again(&full_node, &lite_node).await;
    }

    /// Requests still work on a connection made by redialling.
    async fn exercise_again(a: &common::Node, b: &common::Node) {
        common::round_trip(a, b, 21).await;
        common::round_trip(b, a, 22).await;
    }
}

fn accepting(listener: TcpListener) -> impl futures::Stream<Item = io::Result<Compat<TcpStream>>> {
    stream::unfold(listener, |listener| async move {
        let accepted = listener.accept().await.map(|(socket, _)| socket.compat());
        Some((accepted, listener))
    })
}

#[tokio::test]
async fn two_lite_nodes_connect_and_talk() {
    let (alice, bob) = (identity(1), identity(2));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let network_a = LiteNetwork::new(TokioPlatform, &alice, local_node(), LiteConfig::default())
        .unwrap()
        .with_incoming(accepting(listener));
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let network_b = LiteNetwork::new(TokioPlatform, &bob, local_node(), dialing(address)).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    exercise(&node_a, &node_b).await;
}
