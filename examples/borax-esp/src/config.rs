//! Settings fixed when the firmware is built.
//!
//! A microcontroller has no command line, so everything a desktop node
//! takes as arguments is read from environment variables at build time:
//!
//! | variable        | meaning                                              |
//! |-----------------|------------------------------------------------------|
//! | `WIFI_SSID`     | network to join (required)                           |
//! | `WIFI_PASS`     | its password (required)                              |
//! | `BORAX_PEERS`     | nodes to dial: comma-separated `host:port` (required to be of any use) |
//! | `BORAX_GENESIS`   | path to the chain's genesis file; the development chain if unset |
//! | `BORAX_VALIDATOR` | set to `1` to propose blocks                         |
//! | `BORAX_LISTEN`    | TCP port to accept connections on; none if unset     |

use std::net::{SocketAddr, ToSocketAddrs};

use borax_core::genesis::Genesis;

use crate::Error;

const GENESIS_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/genesis.json"));

/// Build-time configuration.
pub struct Config {
    pub wifi_ssid: &'static str,
    pub wifi_password: &'static str,
    /// As written in `BORAX_PEERS`; resolved once the network is up.
    pub peers: Vec<&'static str>,
    pub genesis: Genesis,
    pub validator: bool,
    pub listen_port: Option<u16>,
}

impl Config {
    pub fn from_build_env() -> Result<Self, Error> {
        let genesis = if GENESIS_JSON.trim().is_empty() {
            log::warn!("no BORAX_GENESIS at build time; using the development chain");
            Genesis::development()
        } else {
            let genesis: Genesis = serde_json::from_str(GENESIS_JSON)
                .map_err(|_| Error::Config("the built-in genesis file is not valid"))?;
            genesis
                .validate()
                .map_err(|_| Error::Config("the built-in genesis file is not usable"))?;
            genesis
        };

        let listen_port = match option_env!("BORAX_LISTEN") {
            Some(port) => Some(
                port.parse()
                    .map_err(|_| Error::Config("BORAX_LISTEN is not a port number"))?,
            ),
            None => None,
        };

        Ok(Self {
            wifi_ssid: option_env!("WIFI_SSID").ok_or(Error::Config("WIFI_SSID was not set"))?,
            wifi_password: option_env!("WIFI_PASS")
                .ok_or(Error::Config("WIFI_PASS was not set"))?,
            peers: option_env!("BORAX_PEERS")
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|peer| !peer.is_empty())
                .collect(),
            genesis,
            validator: option_env!("BORAX_VALIDATOR") == Some("1"),
            listen_port,
        })
    }

    /// Looks up the configured peers. Names that do not resolve are
    /// skipped with a warning.
    pub fn resolve_peers(&self) -> Vec<SocketAddr> {
        let mut resolved = Vec::new();
        for peer in &self.peers {
            match peer.to_socket_addrs() {
                Ok(mut addresses) => match addresses.find(SocketAddr::is_ipv4) {
                    Some(address) => resolved.push(address),
                    None => log::warn!("peer {peer} has no IPv4 address"),
                },
                Err(error) => log::warn!("could not resolve peer {peer}: {error}"),
            }
        }
        resolved
    }
}
