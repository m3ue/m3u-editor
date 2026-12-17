//! `ExternalIpService`: the server's public (WAN) address, which the header shows while
//! Settings > General's "Output WAN address in menu" is on.

use std::net::{IpAddr, UdpSocket};

use laravel::http::client;
use laravel::prelude::*;

/// The services asked in turn, as the PHP service asks them.
const SERVICES: [&str; 4] = [
    "https://api.ipify.org",
    "https://icanhazip.com",
    "https://ipecho.net/plain",
    "https://checkip.amazonaws.com",
];

const CACHE_KEY: &str = "rust:external_ip";

/// `getExternalIp()`: the first valid address a service answers, cached for an hour.
pub async fn external_ip() -> laravel::Result<Option<String>> {
    if let Some(ip) = laravel::cache::get::<String>(CACHE_KEY).await? {
        return Ok(Some(ip));
    }
    for service in SERVICES {
        let Ok(response) = client::get(service).timeout(5.seconds()).send().await else {
            continue;
        };
        if !response.successful() {
            continue;
        }
        let body = String::from_utf8_lossy(response.bytes()).trim().to_owned();
        if body.parse::<IpAddr>().is_ok() {
            laravel::cache::put(CACHE_KEY, body.clone(), 1.hours()).await?;
            return Ok(Some(body));
        }
    }
    Ok(None)
}

/// `getExternalIpWithFallback()`: the public address, else the server's own.
pub async fn with_fallback() -> laravel::Result<String> {
    Ok(match external_ip().await? {
        Some(ip) => ip,
        None => server_ip().unwrap_or_else(|| "Unable to detect IP".to_owned()),
    })
}

/// `clearCache()`
pub async fn clear() -> laravel::Result<()> {
    laravel::cache::forget(CACHE_KEY).await?;
    Ok(())
}

/// `getServerIp()`: the address the server reaches the internet from (PHP's `SERVER_ADDR`).
/// Connecting a UDP socket only picks the route; nothing is sent.
fn server_ip() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("1.1.1.1:80").ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}
