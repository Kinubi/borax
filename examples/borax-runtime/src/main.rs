use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use borax_core::crypto::{Identity, SoftwareIdentity};
use borax_core::genesis::Genesis;
use borax_core::hex;
use borax_network::libp2p::Multiaddr;
use borax_runtime::node::{self, NodeOptions};
use borax_runtime::{genesis, keys};
use clap::{Args, Parser, Subcommand};

/// A Borax node.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an identity and a genesis file for a new chain with this node
    /// as its only validator.
    Init(Init),
    /// Run a node.
    Run(Run),
    /// Print the chain address of the identity in a data directory,
    /// creating the identity if there is none.
    Address {
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
}

#[derive(Args)]
struct Init {
    /// Where the node keeps its identity and database.
    #[arg(long, default_value = "data")]
    data_dir: PathBuf,
    /// The genesis file to write.
    #[arg(long, default_value = "genesis.json")]
    genesis: PathBuf,
    /// Distinguishes this chain from others; part of every signature.
    #[arg(long, default_value_t = 1)]
    chain_id: u64,
    /// Spendable coins the validator starts with.
    #[arg(long, default_value_t = 1_000_000)]
    balance: u64,
    /// Coins the validator starts with at stake.
    #[arg(long, default_value_t = 100_000)]
    stake: u64,
}

#[derive(Args)]
struct Run {
    /// Serve unauthenticated /health and /metrics (default bind: 127.0.0.1:9090).
    #[arg(long, num_args = 0..=1, default_missing_value = "127.0.0.1:9090")]
    observability: Option<std::net::SocketAddr>,
    /// Where the node keeps its identity and database.
    #[arg(long, default_value = "data")]
    data_dir: PathBuf,
    /// The genesis file of the chain to join.
    #[arg(long, conflicts_with = "dev")]
    genesis: Option<PathBuf>,
    /// Use the built-in development chain instead of a genesis file. Its
    /// validator key is public; never use it for anything of value.
    #[arg(long)]
    dev: bool,
    /// Propose blocks when this node's identity is selected. With --dev
    /// the node uses the development validator key.
    #[arg(long)]
    validator: bool,
    /// libp2p address to accept connections on. May be repeated.
    #[arg(long, default_value = "/ip4/0.0.0.0/tcp/4001")]
    listen: Vec<Multiaddr>,
    /// libp2p address of a node to stay connected to. May be repeated.
    /// Further nodes are found by asking these.
    #[arg(long)]
    peer: Vec<Multiaddr>,
    /// libp2p address to tell other nodes to reach this one at, for a node
    /// behind a forwarded port. Defaults to the addresses it listens on.
    /// May be repeated.
    #[arg(long)]
    advertise: Vec<Multiaddr>,
    /// Do not look for peers beyond the configured ones, and do not tell
    /// peers about each other.
    #[arg(long)]
    no_discovery: bool,
    /// Also join the iroh network, so that nodes without a reachable
    /// address can connect to this one.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh: bool,
    /// iroh endpoint to stay connected to, as an endpoint id, optionally
    /// followed by @ip:port or @host:port. Implies --iroh. May be repeated.
    #[cfg(feature = "iroh")]
    #[arg(long, value_parser = parse_iroh_peer)]
    iroh_peer: Vec<borax_network::iroh::DialAddress>,
    /// UDP port for the iroh endpoint. Set it on a node that others are
    /// pointed at by address; otherwise the system chooses one.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh_port: Option<u16>,
    /// Where to tell other nodes the iroh endpoint is, as ip:port or
    /// host:port: a public address or DNS name. May be repeated.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh_advertise: Vec<String>,
    /// With iroh, do not use the public relays or address lookup.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh_direct: bool,
    /// Keep only this many recent blocks on disk.
    #[arg(long)]
    block_retention: Option<u64>,
    /// Bootstrap a fresh database from a trusted 32-byte checkpoint pin (hex).
    #[arg(long)]
    trusted_checkpoint: Option<String>,
}

#[cfg(feature = "iroh")]
fn parse_iroh_peer(text: &str) -> Result<borax_network::iroh::DialAddress, String> {
    borax_network::iroh::DialAddress::parse(text)
        .ok_or_else(|| format!("`{text}` is not an endpoint id or id@ip:port"))
}

fn identity_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("identity.key")
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,iroh=warn,tracing=warn"),
    )
    .init();

    match Cli::parse().command {
        Command::Init(args) => init(args),
        Command::Address { data_dir } => {
            let identity = keys::load_or_create_identity(&identity_path(&data_dir))?;
            println!("{}", hex::encode(&identity.public_key_bytes()));
            Ok(())
        }
        Command::Run(args) => run(args).await,
    }
}

fn init(args: Init) -> Result<()> {
    if args.genesis.exists() {
        bail!("{} already exists", args.genesis.display());
    }
    let identity = keys::load_or_create_identity(&identity_path(&args.data_dir))?;
    let new_chain = genesis::single_validator(
        args.chain_id,
        identity.verifying_key(),
        args.balance,
        args.stake,
    );
    genesis::write(&args.genesis, &new_chain)?;

    println!("wrote {}", args.genesis.display());
    println!(
        "validator address {}",
        hex::encode(&identity.public_key_bytes())
    );
    println!(
        "start the chain with: borax-runtime run --data-dir {} --genesis {} --validator",
        args.data_dir.display(),
        args.genesis.display()
    );
    Ok(())
}

async fn run(args: Run) -> Result<()> {
    let (chain, identity) = if args.dev {
        let identity = if args.validator {
            log::warn!("using the public development validator key");
            SoftwareIdentity::new(Genesis::development_signing_key())
        } else {
            keys::load_or_create_identity(&identity_path(&args.data_dir))?
        };
        (Genesis::development(), identity)
    } else {
        let path = args
            .genesis
            .as_ref()
            .context("give either --genesis <file> or --dev")?;
        (
            genesis::read(path)?,
            keys::load_or_create_identity(&identity_path(&args.data_dir))?,
        )
    };

    #[cfg(feature = "iroh")]
    let iroh = (args.iroh || !args.iroh_peer.is_empty() || !args.iroh_advertise.is_empty())
        .then_some(node::IrohOptions {
            peers: args.iroh_peer,
            direct_only: args.iroh_direct,
            port: args.iroh_port,
            advertise: args.iroh_advertise,
        });

    let mut options = NodeOptions::new(args.data_dir, chain, identity);
    options.node.produce_blocks = args.validator;
    options.node.block_retention = args.block_retention;
    if let Some(pin) = args.trusted_checkpoint {
        options.node.trusted_checkpoint =
            Some(hex::decode_array(&pin).context("expected a 32-byte hexadecimal checkpoint pin")?);
    }
    options.listen = args.listen;
    options.peers = args.peer;
    options.advertise = args.advertise;
    if args.no_discovery {
        options.node.discovery_interval_ms = None;
    }
    #[cfg(feature = "iroh")]
    {
        options.iroh = iroh;
    }
    let listener = match args.observability {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("could not bind observability server at {addr}"))?,
        ),
        None => None,
    };
    let running = node::start(options).await?;

    for address in &running.listen_addrs {
        println!("libp2p address: {address}");
    }
    #[cfg(feature = "iroh")]
    if let Some(address) = &running.iroh_addr {
        println!("iroh endpoint:  {}", address.id);
        // What a node without address lookup, such as an embedded one,
        // needs in order to dial this node.
        for socket in address
            .ip_addrs()
            .filter(|socket| !socket.ip().is_unspecified())
        {
            println!("iroh address:   {}@{socket}", address.id);
        }
    }

    let commands = running.commands.clone();
    let http = async {
        let Some(listener) = listener else {
            return std::future::pending().await;
        };
        log::info!(
            "observability listening on http://{}",
            listener.local_addr()?
        );
        borax_runtime::observability::serve(listener, commands.clone())
            .await
            .context("observability server stopped")
    };
    tokio::select! {
        result = http => result,
        result = running.wait() => result,
        _ = tokio::signal::ctrl_c() => {
            log::info!("shutting down");
            let _ = commands.send(borax_node::runner::LocalCommand::Shutdown).await;
            Ok(())
        }
    }
}
