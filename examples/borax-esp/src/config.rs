//! Settings fixed when the firmware is built.
//!
//! A microcontroller has no command line, so everything a desktop node
//! takes as arguments is read from environment variables at build time:
//!
//! | variable        | meaning                                              |
//! |-----------------|------------------------------------------------------|
//! | `WIFI_SSID`     | network to join (required)                           |
//! | `WIFI_PASS`     | its password (required)                              |
//! | `BORAX_PEERS`     | nodes to stay connected to: comma-separated iroh addresses, each an endpoint id followed by `@ip:port` or `@host:port` |
//! | `BORAX_GENESIS`   | path to the chain's genesis file; the development chain if unset |
//! | `BORAX_VALIDATOR` | set to `1` to propose blocks                         |
//! | `BORAX_PORT`      | UDP port the iroh endpoint binds; 4001 if unset      |

use borax_core::genesis::Genesis;
use borax_network::iroh::DialAddress;

use crate::Error;

const GENESIS_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/genesis.json"));

/// Build-time configuration.
pub struct Config {
    pub wifi_ssid: &'static str,
    pub wifi_password: &'static str,
    /// iroh endpoints to stay connected to.
    pub peers: Vec<DialAddress>,
    pub genesis: Genesis,
    pub validator: bool,
    /// UDP port for the iroh endpoint. Fixed, so that the device's address
    /// stays the same across restarts.
    pub port: u16,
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

        let mut peers = Vec::new();
        for peer in option_env!("BORAX_PEERS").unwrap_or("").split(',') {
            let peer = peer.trim();
            if peer.is_empty() {
                continue;
            }
            // The firmware has no address lookup, so an endpoint id on its
            // own could never be dialled.
            peers.push(
                DialAddress::parse(peer)
                    .filter(DialAddress::has_location)
                    .ok_or(Error::Config(
                        "BORAX_PEERS has an entry that is not ID@HOST:PORT",
                    ))?,
            );
        }

        Ok(Self {
            wifi_ssid: option_env!("WIFI_SSID").ok_or(Error::Config("WIFI_SSID was not set"))?,
            wifi_password: option_env!("WIFI_PASS")
                .ok_or(Error::Config("WIFI_PASS was not set"))?,
            peers,
            genesis,
            validator: option_env!("BORAX_VALIDATOR") == Some("1"),
            port: match option_env!("BORAX_PORT") {
                Some(port) => port
                    .parse()
                    .map_err(|_| Error::Config("BORAX_PORT is not a port number"))?,
                None => 4001,
            },
        })
    }
}
