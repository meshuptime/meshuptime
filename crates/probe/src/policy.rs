//! Which addresses a probe may connect to.
//!
//! By default only globally routable unicast addresses: never loopback, private, link-local
//! (which includes the cloud metadata address 169.254.169.254), shared (CGNAT), unique local,
//! multicast, documentation, benchmarking or reserved space, nor any IPv6 form that embeds
//! one of those IPv4 addresses (IPv4-mapped, NAT64, 6to4). Operators who monitor internal
//! services open exact ranges with `monitoring.allow_targets`.

use ipnet::IpNet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetPolicy {
    allow: Vec<IpNet>,
}

impl TargetPolicy {
    /// Only globally routable addresses.
    pub fn default_deny() -> TargetPolicy {
        TargetPolicy::default()
    }

    /// Globally routable addresses plus `allow`.
    pub fn allowing(allow: Vec<IpNet>) -> TargetPolicy {
        TargetPolicy { allow }
    }

    pub fn allowed(&self) -> &[IpNet] {
        &self.allow
    }

    pub fn permits(&self, ip: IpAddr) -> bool {
        let canonical = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            IpAddr::V4(_) => ip,
        };
        is_global(canonical)
            || self
                .allow
                .iter()
                .any(|net| net.contains(&canonical) || net.contains(&ip))
    }
}

fn is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => is_global_v6(v6),
    }
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let special = a == 0
        || a == 10
        || a == 127
        || (a == 100 && (b & 0xc0) == 64)
        || (a == 169 && b == 254)
        || (a == 172 && (b & 0xf0) == 16)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b & 0xfe) == 18)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    !special
}

fn embedded_v4(bits: u128, shift: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::try_from((bits >> shift) & 0xffff_ffff).unwrap_or(0))
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    let bits = u128::from(ip);
    let prefix = |len: u32, value: u128| bits >> (128 - len) == value >> (128 - len);
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_global_v4(v4);
    }
    // NAT64 well-known prefix: judged by the IPv4 address it carries.
    if prefix(96, 0x0064_ff9b_0000_0000_0000_0000_0000_0000) {
        return is_global_v4(embedded_v4(bits, 0));
    }
    // 6to4: likewise.
    if prefix(16, 0x2002_0000_0000_0000_0000_0000_0000_0000) {
        return is_global_v4(embedded_v4(bits, 80));
    }
    // Global unicast is 2000::/3, minus IETF protocol assignments (Teredo, benchmarking,
    // ORCHID: 2001::/23) and documentation (2001:db8::/32). Everything else (::/96 forms,
    // discard, unique local, link-local, site-local, multicast, reserved) is not global.
    prefix(3, 0x2000_0000_0000_0000_0000_0000_0000_0000)
        && !prefix(23, 0x2001_0000_0000_0000_0000_0000_0000_0000)
        && !prefix(32, 0x2001_0db8_0000_0000_0000_0000_0000_0000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn non_global_addresses_are_refused_by_default() {
        let policy = TargetPolicy::default_deny();
        let refused = [
            "0.0.0.0",
            "127.0.0.1",
            "127.8.9.10",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.8",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd00:ec2::254",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "2001::1",
            "100::1",
            "fec0::1",
        ];
        for addr in refused {
            assert!(!policy.permits(ip(addr)), "{addr} must be refused");
        }
        let permitted = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2002:101:101::1",
        ];
        for addr in permitted {
            assert!(policy.permits(ip(addr)), "{addr} must be permitted");
        }
    }

    #[test]
    fn allow_list_opens_exact_ranges() {
        let policy = TargetPolicy::allowing(vec![
            "10.20.0.0/16".parse().unwrap(),
            "fd12::/16".parse().unwrap(),
        ]);
        assert!(policy.permits(ip("10.20.3.4")));
        assert!(!policy.permits(ip("10.21.3.4")));
        assert!(policy.permits(ip("fd12::5")));
        assert!(!policy.permits(ip("fd13::5")));
        assert!(!policy.permits(ip("127.0.0.1")));
        assert!(policy.permits(ip("1.1.1.1")));
        // An allowed range also covers its IPv4-mapped IPv6 form.
        assert!(policy.permits(ip("::ffff:10.20.3.4")));
    }
}
