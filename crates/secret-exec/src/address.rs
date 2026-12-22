//! Which addresses sandboxed code may connect to: only public ones, so that
//! it cannot reach this machine or its network.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use tokio::net::TcpStream;

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b)) // Shared, and Tailscale.
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19)))
}

/// Whether an address belongs to the public internet.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            // Only 2000::/3 is assigned for public use. Inside it, skip
            // documentation and the ranges that wrap an IPv4 address.
            let [a, b, ..] = ip.segments();
            a & 0xe000 == 0x2000
                && a != 0x2002
                && !(a == 0x2001 && (b == 0 || b == 0xdb8))
                && a != 0x3fff
        }
    }
}

/// Connects to `host:port`. The address that was checked is the one that is
/// used, so a name cannot change in between.
pub async fn connect(address: &str) -> Result<TcpStream, String> {
    // Tests cannot have a server that takes nothing: it would be on this
    // machine, which is out of reach.
    #[cfg(test)]
    if address == "stuck" {
        std::future::pending::<()>().await;
    }
    let (host, port) = address.rsplit_once(':').ok_or("no port was given")?;
    let port: u16 = port.parse().map_err(|_| "the port is not a number")?;
    if matches!(port, 25 | 465 | 587) {
        return Err("sending mail is not allowed".into());
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let found = tokio::net::lookup_host((host, port)).await;
    let found: Vec<SocketAddr> = found.map_err(|e| e.to_string())?.collect();
    let allowed: Vec<SocketAddr> = found.into_iter().filter(|a| is_public(a.ip())).collect();
    if allowed.is_empty() {
        return Err(format!("{host} is not on the public internet"));
    }
    TcpStream::connect(&allowed[..])
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn this_machine_and_its_network_are_out_of_reach() {
        for address in [
            "localhost:5432",
            "127.0.0.1:80",
            "2130706433:80",
            "0x7f.1:80",
            "[::1]:80",
            "[::ffff:127.0.0.1]:80",
            "0.0.0.0:80",
            "10.0.0.1:80",
            "192.168.64.1:80",
            "100.100.100.100:80",
            "169.254.169.254:80",
            "[fe80::1]:80",
            "1.1.1.1:25",
            "nothing",
        ] {
            assert!(connect(address).await.is_err(), "{address}");
        }
    }
}
