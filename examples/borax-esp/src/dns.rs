//! Name lookups for iroh through the system resolver.
//!
//! iroh's own resolver has a call chain too deep for a microcontroller's
//! stacks. This one asks lwIP instead, on Tokio's blocking thread so the
//! event loop keeps running. It cannot look up TXT records, which only
//! iroh's DNS address lookup needs.
//!
//! Adapted from the ESP32-P4 example in
//! <https://github.com/n0-computer/iroh-esp32-example> (MIT OR Apache-2.0).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use iroh::dns::{BoxIter, DnsError, Resolver, TxtRecordData};
use n0_error::e;
use n0_future::boxed::BoxFuture;

#[derive(Debug, Clone)]
pub struct SystemResolver;

async fn lookup(host: String) -> Result<Vec<IpAddr>, DnsError> {
    let name = host.strip_suffix('.').unwrap_or(&host).to_string();
    let found = tokio::task::spawn_blocking(move || format!("{name}:0").to_socket_addrs())
        .await
        .map_err(|_| e!(DnsError::NoResponse))?
        .map_err(|error| {
            log::debug!("could not resolve {host}: {error}");
            e!(DnsError::NoResponse)
        })?;
    Ok(found.map(|address| address.ip()).collect())
}

impl Resolver for SystemResolver {
    fn lookup_ipv4(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv4Addr>, DnsError>> {
        Box::pin(async move {
            let found: Vec<Ipv4Addr> = lookup(host)
                .await?
                .into_iter()
                .filter_map(|ip| match ip {
                    IpAddr::V4(ip) => Some(ip),
                    IpAddr::V6(_) => None,
                })
                .collect();
            if found.is_empty() {
                return Err(e!(DnsError::NoResponse));
            }
            Ok(Box::new(found.into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv6Addr>, DnsError>> {
        Box::pin(async move {
            let found: Vec<Ipv6Addr> = lookup(host)
                .await?
                .into_iter()
                .filter_map(|ip| match ip {
                    IpAddr::V6(ip) => Some(ip),
                    IpAddr::V4(_) => None,
                })
                .collect();
            if found.is_empty() {
                return Err(e!(DnsError::NoResponse));
            }
            Ok(Box::new(found.into_iter()) as BoxIter<Ipv6Addr>)
        })
    }

    fn lookup_txt(&self, _host: String) -> BoxFuture<Result<BoxIter<TxtRecordData>, DnsError>> {
        Box::pin(async move { Err(e!(DnsError::NoResponse)) })
    }

    fn clear_cache(&self) {}

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(self.clone())
    }
}
