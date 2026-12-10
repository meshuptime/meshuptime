//! The client address behind a request, for per-address rate limits: the socket peer, unless it
//! is a trusted proxy; then the right-most `X-Forwarded-For` hop that is not itself a trusted
//! proxy (anything left of it could be forged by the client). The admin API and the public
//! status page listener both use it, each with its own list of trusted proxies.

use ipnet::IpNet;
use std::net::{IpAddr, SocketAddr};

/// One `X-Forwarded-For` entry: an address, optionally with a port or IPv6 brackets.
fn parse_hop(hop: &str) -> Option<IpAddr> {
    let hop = hop.trim();
    hop.parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<SocketAddr>().ok().map(|a| a.ip()))
        .or_else(|| {
            hop.strip_prefix('[')
                .and_then(|h| h.strip_suffix(']'))
                .and_then(|h| h.parse::<IpAddr>().ok())
        })
        .map(|ip| ip.to_canonical())
}

/// `xff` holds every `X-Forwarded-For` line in arrival order: some proxies add a line of their
/// own instead of extending the client's. Hops are read right to left, each trusted hop
/// vouching for the one before it, and reading stops at the first untrusted address, so
/// nothing a client wrote further left is ever parsed. An entry that cannot be read stops the
/// walk at the last trusted hop. IPv4-mapped IPv6 addresses count as IPv4.
pub fn resolve_client_ip(peer: IpAddr, xff: &[&str], trusted: &[IpNet]) -> IpAddr {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));
    let mut client = peer.to_canonical();
    if !is_trusted(&client) {
        return client;
    }
    let hops: Vec<&str> = xff
        .iter()
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|hop| !hop.is_empty())
        .collect();
    for hop in hops.iter().rev() {
        let Some(ip) = parse_hop(hop) else {
            return client;
        };
        client = ip;
        if !is_trusted(&ip) {
            return ip;
        }
    }
    client
}

/// The rate-limit key of a client address: IPv4 as is, IPv6 by its /64, the block a single
/// subscriber normally controls.
pub fn rate_key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ip_honours_trusted_proxies_only() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let trusted = vec!["10.0.0.0/8".parse().unwrap()];
        let cases: [(&str, &[&str], &str); 15] = [
            ("203.0.113.9", &["1.2.3.4"], "203.0.113.9"),
            ("10.0.0.2", &["1.2.3.4, 10.0.0.3"], "1.2.3.4"),
            ("10.0.0.2", &["6.6.6.6, 1.2.3.4"], "1.2.3.4"),
            ("10.0.0.2", &["not-an-ip"], "10.0.0.2"),
            ("10.0.0.2", &["1.2.3.4, garbage"], "10.0.0.2"),
            ("10.0.0.2", &[], "10.0.0.2"),
            ("10.0.0.2", &["10.0.0.7"], "10.0.0.7"),
            ("10.0.0.2", &["2001:db8::1"], "2001:db8::1"),
            // A proxy that adds its own line rather than extending the client's.
            ("10.0.0.2", &["6.6.6.6", "1.2.3.4"], "1.2.3.4"),
            // Garbage left of the real client is never read.
            ("10.0.0.2", &["garbage, 1.2.3.4"], "1.2.3.4"),
            // Ports and brackets.
            ("10.0.0.2", &["1.2.3.4:5678"], "1.2.3.4"),
            ("10.0.0.2", &["[2001:db8::1]:443"], "2001:db8::1"),
            ("10.0.0.2", &["[2001:db8::2]"], "2001:db8::2"),
            // An IPv4-mapped peer (listening on [::]) is the IPv4 address.
            ("::ffff:10.0.0.2", &["1.2.3.4"], "1.2.3.4"),
            ("::ffff:203.0.113.9", &["1.2.3.4"], "203.0.113.9"),
        ];
        for (peer, xff, expected) in cases {
            assert_eq!(
                resolve_client_ip(ip(peer), xff, &trusted),
                ip(expected),
                "{peer} {xff:?}"
            );
        }
        assert_eq!(
            resolve_client_ip(ip("10.0.0.2"), &["1.2.3.4"], &[]),
            ip("10.0.0.2")
        );
    }

    #[test]
    fn rate_keys_are_an_ipv4_address_or_an_ipv6_slash_64() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(rate_key(ip("203.0.113.9")), "203.0.113.9");
        assert_eq!(rate_key(ip("::ffff:203.0.113.9")), "203.0.113.9");
        assert_eq!(rate_key(ip("2001:db8:1:2::1")), "2001:db8:1:2::/64");
        assert_eq!(
            rate_key(ip("2001:db8:1:2:ffff::9")),
            rate_key(ip("2001:db8:1:2::1"))
        );
        assert_ne!(
            rate_key(ip("2001:db8:1:3::1")),
            rate_key(ip("2001:db8:1:2::1"))
        );
    }
}
