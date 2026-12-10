use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use rp_runtime::node::{self, NodeOptions};
use rp_runtime::{genesis, keys};
use rust_proof_core::crypto::{Identity, SoftwareIdentity};
use rust_proof_core::genesis::Genesis;
use rust_proof_core::hex;
use rust_proof_network::libp2p::Multiaddr;
use rust_proof_node::config::NodeConfig;

/// A rust-proof node.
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
    #[arg(long)]
    peer: Vec<Multiaddr>,
    /// Also join the iroh network, so that nodes without a reachable
    /// address can connect to this one.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh: bool,
    /// iroh endpoint to stay connected to, as an endpoint id, optionally
    /// followed by @ip:port. Implies --iroh. May be repeated.
    #[cfg(feature = "iroh")]
    #[arg(long, value_parser = parse_iroh_peer)]
    iroh_peer: Vec<rust_proof_network::iroh::EndpointAddr>,
    /// With iroh, do not use the public relays or address lookup.
    #[cfg(feature = "iroh")]
    #[arg(long)]
    iroh_direct: bool,
    /// Keep only this many recent blocks on disk.
    #[arg(long)]
    block_retention: Option<u64>,
}

#[cfg(feature = "iroh")]
fn parse_iroh_peer(text: &str) -> Result<rust_proof_network::iroh::EndpointAddr, String> {
    use rust_proof_network::iroh::{EndpointAddr, EndpointId};

    let (id, address) = match text.split_once('@') {
        Some((id, address)) => (id, Some(address)),
        None => (text, None),
    };
    let id: EndpointId = id
        .parse()
        .map_err(|_| format!("`{id}` is not an endpoint id"))?;
    let mut endpoint = EndpointAddr::new(id);
    if let Some(address) = address {
        let address = address
            .parse()
            .map_err(|_| format!("`{address}` is not a socket address"))?;
        endpoint = endpoint.with_ip_addr(address);
    }
    Ok(endpoint)
}

fn identity_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("identity.key")
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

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
        "start the chain with: rp-runtime run --data-dir {} --genesis {} --validator",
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
    let iroh = (args.iroh || !args.iroh_peer.is_empty()).then_some(node::IrohOptions {
        peers: args.iroh_peer,
        direct_only: args.iroh_direct,
    });

    let running = node::start(NodeOptions {
        data_dir: args.data_dir,
        genesis: chain,
        identity,
        node: NodeConfig {
            produce_blocks: args.validator,
            block_retention: args.block_retention,
            ..NodeConfig::default()
        },
        listen: args.listen,
        peers: args.peer,
        #[cfg(feature = "iroh")]
        iroh,
    })
    .await?;

    for address in &running.listen_addrs {
        println!("libp2p address: {address}");
    }
    #[cfg(feature = "iroh")]
    if let Some(address) = &running.iroh_addr {
        println!("iroh endpoint:  {}", address.id);
    }

    // The runner already logs what the node does; here we only wait for
    // Ctrl-C or for the node to stop on its own.
    let commands = running.commands.clone();
    tokio::select! {
        result = running.wait() => result,
        _ = tokio::signal::ctrl_c() => {
            log::info!("shutting down");
            let _ = commands.send(rust_proof_node::runner::LocalCommand::Shutdown).await;
            Ok(())
        }
    }
}
