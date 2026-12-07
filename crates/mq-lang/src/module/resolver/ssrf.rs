//! SSRF (server-side request forgery) defenses shared by every outbound HTTP path in this
//! crate: HTTP module imports (`http_resolver.rs`) and the `http` builtin
//! (`eval/builtin/http.rs`).
//!
//! [`is_global_ip`] has no I/O dependencies. `SsrfSafeResolver`/`ssrf_safe_agent` additionally
//! require a concrete `ureq` transport, so they're gated behind `http-import-ureq` (HTTP module
//! imports) or `http` (the `http` builtin): either one pulls in `ureq`.

/// Returns `true` if `url` uses the `https://` scheme (case-insensitive).
pub fn is_https(url: &str) -> bool {
    url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// Returns `true` if `ip` is publicly routable.
///
/// Rejects loopback, private, link-local (which includes the `169.254.169.254` cloud metadata
/// endpoint), multicast, unspecified, and documentation/benchmark ranges (unique-local as well
/// for IPv6). Used to filter DNS resolution results so an allowlisted hostname can't be pointed
/// (directly, or via a later DNS rebind) at an internal address.
pub fn is_global_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            !(octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
                || (octets[0] == 198 && (18..=19).contains(&octets[1]))
                || octets[0] >= 240
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_documentation())
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_global_ip(std::net::IpAddr::V4(mapped));
            }
            let segments = v6.segments();
            let v4_from = |hi: u16, lo: u16| {
                let [a, b] = hi.to_be_bytes();
                let [c, d] = lo.to_be_bytes();
                std::net::Ipv4Addr::new(a, b, c, d)
            };
            // Forms that embed an IPv4 address: judge the embedded address.
            let embedded = if segments[..6] == [0; 6]
                || (segments[0] == 0x64 && segments[1] == 0xff9b && segments[2..6] == [0; 4])
            {
                Some(v4_from(segments[6], segments[7])) // IPv4-compatible, NAT64
            } else if segments[0] == 0x2002 {
                Some(v4_from(segments[1], segments[2])) // 6to4
            } else {
                None
            };
            if let Some(v4) = embedded {
                return is_global_ip(std::net::IpAddr::V4(v4));
            }
            !(v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || (segments[0] & 0xffc0) == 0xfec0 // deprecated site-local
                || (segments[0] == 0x2001 && segments[1] == 0x0db8) // documentation
                || (segments[0] == 0x2001 && segments[1] == 0) // Teredo
                || (segments[0] == 0x2001 && segments[1] == 2 && segments[2] == 0) // benchmarking
                || (segments[0] == 0x64 && segments[1] == 0xff9b && segments[2] == 1) // local-use NAT64
                || (segments[0] == 0x100 && segments[1..4] == [0; 3]) // discard
                || (segments[0] == 0x100 && segments[1..3] == [0; 2] && segments[3] == 1) // dummy prefix
                || (segments[0] == 0x2001 && matches!(segments[1] & 0xfff0, 0x10 | 0x20)) // ORCHID, ORCHIDv2
                || (segments[0] == 0x3fff && segments[1] & 0xf000 == 0) // documentation
                || segments[0] == 0x5f00) // SRv6 SIDs
        }
    }
}

/// DNS resolver that drops any resolved address that isn't publicly routable.
///
/// Domain allowlisting only checks the *name* in the URL; without this, an
/// allowlisted domain could still resolve (at connect time, or via a later
/// DNS rebind) to a loopback/private/link-local address and reach internal
/// services. Filtering at the resolver level pins the connection to the
/// addresses validated here, so a later re-resolution can't smuggle in an
/// internal address.
#[cfg(any(feature = "http-import-ureq", feature = "http"))]
#[derive(Debug, Default)]
pub(crate) struct SsrfSafeResolver(ureq::unversioned::resolver::DefaultResolver);

#[cfg(any(feature = "http-import-ureq", feature = "http"))]
impl ureq::unversioned::resolver::Resolver for SsrfSafeResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let resolved = self.0.resolve(uri, config, timeout)?;

        let mut safe = self.empty();
        for addr in resolved.iter() {
            if is_global_ip(addr.ip()) {
                safe.push(*addr);
            }
        }

        if safe.is_empty() {
            Err(ureq::Error::HostNotFound)
        } else {
            Ok(safe)
        }
    }
}

/// Builds a `ureq::Agent` hardened against SSRF: bounds every request to `timeout`, optionally
/// restricts to `https://` (`https_only`), disables proxies and automatic redirects (so neither
/// can bypass allowlist/IP checks), and resolves DNS through
/// [`SsrfSafeResolver`] so only publicly routable addresses are ever connected to.
///
/// Shared by the HTTP module-import fetcher and the `http` builtin.
#[cfg(any(feature = "http-import-ureq", feature = "http"))]
pub(crate) fn ssrf_safe_agent(timeout: std::time::Duration, https_only: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .https_only(https_only)
        // A proxy can resolve the destination itself, bypassing our DNS filter.
        .proxy(None)
        .max_redirects(0)
        .build();
    ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        SsrfSafeResolver::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("https://a.com", true)]
    #[case("HTTPS://a.com", true)]
    #[case("HtTpS://a.com", true)]
    #[case("http://a.com", false)]
    #[case("https:/a.com", false)]
    #[case("héllo", false)]
    fn is_https_ignores_scheme_case(#[case] url: &str, #[case] expected: bool) {
        assert_eq!(is_https(url), expected);
    }

    #[test]
    #[cfg(any(feature = "http-import-ureq", feature = "http"))]
    fn ssrf_safe_agent_never_uses_an_ambient_proxy() {
        let agent = ssrf_safe_agent(std::time::Duration::from_secs(1), true);
        assert!(agent.config().proxy().is_none());
    }

    #[rstest]
    #[case("127.0.0.1", false)]
    #[case("10.0.0.1", false)]
    #[case("172.16.0.1", false)]
    #[case("192.168.1.1", false)]
    #[case("169.254.169.254", false)] // cloud metadata endpoint
    #[case("0.0.0.0", false)]
    #[case("0.1.2.3", false)]
    #[case("100.64.0.1", false)] // shared address space
    #[case("100.127.255.254", false)]
    #[case("192.0.0.8", false)] // protocol assignments
    #[case("192.88.99.1", false)] // deprecated 6to4 relay
    #[case("198.18.0.1", false)] // benchmarking
    #[case("198.19.255.254", false)]
    #[case("240.0.0.1", false)]
    #[case("224.0.0.1", false)]
    #[case("255.255.255.255", false)]
    #[case("8.8.8.8", true)]
    #[case("93.184.216.34", true)]
    #[case("::1", false)]
    #[case("fc00::1", false)]
    #[case("fe80::1", false)]
    #[case("fec0::1", false)]
    #[case("2001:db8::1", false)]
    #[case("::ffff:127.0.0.1", false)] // IPv4-mapped loopback bypass
    #[case("::ffff:8.8.8.8", true)]
    #[case("2001:4860:4860::8888", true)]
    #[case("64:ff9b::7f00:1", false)] // NAT64 loopback
    #[case("64:ff9b::a9fe:a9fe", false)] // NAT64 metadata endpoint
    #[case("64:ff9b::808:808", true)]
    #[case("64:ff9b:1::1", false)]
    #[case("2002:7f00:1::", false)] // 6to4 loopback
    #[case("2002:808:808::", true)]
    #[case("2001:0:4136:e378:8000:63bf:3fff:fdd2", false)] // Teredo
    #[case("100::1", false)]
    #[case("2001:2::1", false)]
    #[case("::127.0.0.1", false)] // IPv4-compatible
    #[case("::8.8.8.8", true)]
    fn test_is_global_ip(#[case] ip: &str, #[case] expected: bool) {
        assert_eq!(is_global_ip(ip.parse().unwrap()), expected);
    }

    /// IANA special-purpose address registries (RFC 6890 and successors) as `(prefix, globally
    /// reachable)`. The most specific entry wins, so exceptions nested in a blocked range are listed.
    const SPECIAL_PURPOSE: &[(&str, bool)] = &[
        // IPv4
        ("0.0.0.0/8", false),
        ("0.0.0.0/32", false),
        ("10.0.0.0/8", false),
        ("100.64.0.0/10", false),
        ("127.0.0.0/8", false),
        ("169.254.0.0/16", false),
        ("172.16.0.0/12", false),
        ("192.0.0.0/24", false),
        ("192.0.0.0/29", false),
        ("192.0.0.8/32", false),
        ("192.0.0.9/32", false),  // PCP anycast, blocked with the rest of the /24
        ("192.0.0.10/32", false), // TURN anycast, blocked with the rest of the /24
        ("192.0.0.170/32", false),
        ("192.0.0.171/32", false),
        ("192.0.2.0/24", false),
        ("192.31.196.0/24", true), // AS112-v4
        ("192.52.193.0/24", true), // AMT
        ("192.88.99.0/24", false),
        ("192.168.0.0/16", false),
        ("192.175.48.0/24", true), // direct delegation AS112
        ("198.18.0.0/15", false),
        ("198.51.100.0/24", false),
        ("203.0.113.0/24", false),
        ("224.0.0.0/4", false),
        ("240.0.0.0/4", false),
        ("255.255.255.255/32", false),
        // IPv6
        ("::/128", false),
        ("::1/128", false),
        ("64:ff9b:1::/48", false),
        ("100::/64", false),
        ("100:0:0:1::/64", false),
        ("2001::/32", false),
        ("2001:1::1/128", true), // PCP anycast
        ("2001:1::2/128", true), // TURN anycast
        ("2001:1::3/128", true), // DNS-SD SRP anycast
        ("2001:2::/48", false),
        ("2001:3::/32", true),     // AMT
        ("2001:4:112::/48", true), // AS112-v6
        ("2001:10::/28", false),
        ("2001:20::/28", false),
        ("2001:30::/28", true), // Drone Remote ID
        ("2001:db8::/32", false),
        ("3fff::/20", false),
        ("5f00::/16", false),
        ("fc00::/7", false),
        ("fe80::/10", false),
        ("fec0::/10", false),
        ("ff00::/8", false),
    ];

    fn table() -> Vec<(ipnet::IpNet, bool)> {
        SPECIAL_PURPOSE.iter().map(|(n, g)| (n.parse().unwrap(), *g)).collect()
    }

    /// Reference verdict from the registry via `ipnet`, independent of `is_global_ip`.
    fn reference_is_global(ip: std::net::IpAddr, table: &[(ipnet::IpNet, bool)]) -> bool {
        use std::net::IpAddr;
        if let IpAddr::V6(v6) = ip {
            let embedded = |v4: [u8; 4]| reference_is_global(IpAddr::V4(v4.into()), table);
            let o = v6.octets();
            // IPv4-mapped, IPv4-compatible, NAT64 well-known prefix: judge the embedded IPv4.
            if o[..10] == [0; 10] && o[10] == 0xff && o[11] == 0xff
                || o[..12] == [0; 12]
                || o[..12] == [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0]
            {
                return embedded([o[12], o[13], o[14], o[15]]);
            }
            // 6to4
            if o[0] == 0x20 && o[1] == 0x02 {
                return embedded([o[2], o[3], o[4], o[5]]);
            }
        }
        table
            .iter()
            .filter(|(net, _)| net.contains(&ip))
            .max_by_key(|(net, _)| net.prefix_len())
            .map(|(_, global)| *global)
            .unwrap_or(true)
    }

    #[test]
    fn rfc6890_registry_edges_match_expected_verdict() {
        let table = table();
        for (net, global) in &table {
            for ip in [net.network(), net.broadcast()] {
                // Nets nested in a more specific entry are covered by that entry's own row.
                let expected = reference_is_global(ip, &table);
                assert_eq!(is_global_ip(ip), expected, "{net} edge {ip}");
                if table.iter().all(|(other, _)| other == net || !other.contains(&ip)) {
                    assert_eq!(expected, *global, "{net} table self-check at {ip}");
                }
            }
        }
    }

    #[rstest]
    #[case("8.8.8.7")]
    #[case("9.255.255.255")]
    #[case("11.0.0.0")]
    #[case("100.63.255.255")]
    #[case("100.128.0.0")]
    #[case("126.255.255.255")]
    #[case("128.0.0.0")]
    #[case("169.253.255.255")]
    #[case("169.255.0.0")]
    #[case("172.15.255.255")]
    #[case("172.32.0.0")]
    #[case("192.0.1.0")]
    #[case("192.167.255.255")]
    #[case("192.169.0.0")]
    #[case("198.17.255.255")]
    #[case("198.20.0.0")]
    #[case("223.255.255.255")]
    #[case("2001:4860::1")]
    #[case("2001:200::1")]
    #[case("2a00::1")]
    #[case("2606:4700::1111")]
    fn addresses_just_outside_blocked_ranges_are_global(#[case] ip: &str) {
        assert!(is_global_ip(ip.parse().unwrap()), "{ip}");
    }

    #[rstest]
    #[case("::ffff:10.0.0.1")]
    #[case("::ffff:169.254.169.254")]
    #[case("::ffff:a9fe:a9fe")]
    #[case("0:0:0:0:0:ffff:7f00:1")]
    #[case("::10.0.0.1")]
    #[case("64:ff9b::10.0.0.1")]
    #[case("64:ff9b::c0a8:1")]
    #[case("2002:a00:1::")] // 6to4 of 10.0.1.0
    #[case("2002:a9fe:a9fe::1")] // 6to4 of the metadata endpoint
    #[case("2002:c0a8:101::")]
    #[case("::")]
    #[case("::2")]
    fn embedded_ipv4_in_ipv6_is_judged_by_inner_address(#[case] ip: &str) {
        assert!(!is_global_ip(ip.parse().unwrap()), "{ip}");
    }

    fn arb_ip() -> impl proptest::strategy::Strategy<Value = std::net::IpAddr> {
        use proptest::prelude::*;
        let n = SPECIAL_PURPOSE.len();
        prop_oneof![
            any::<u32>().prop_map(|v| std::net::IpAddr::V4(v.into())),
            any::<u128>().prop_map(|v| std::net::IpAddr::V6(v.into())),
            // Biased toward registry prefixes, with random host bits.
            (0..n, any::<u128>()).prop_map(|(i, host)| {
                let net: ipnet::IpNet = SPECIAL_PURPOSE[i].0.parse().unwrap();
                match net {
                    ipnet::IpNet::V4(n) => {
                        let mask = u32::from(n.hostmask());
                        std::net::IpAddr::V4((u32::from(n.network()) | (host as u32 & mask)).into())
                    }
                    ipnet::IpNet::V6(n) => {
                        let mask = u128::from(n.hostmask());
                        std::net::IpAddr::V6((u128::from(n.network()) | (host & mask)).into())
                    }
                }
            }),
        ]
    }

    proptest::proptest! {
        #[test]
        fn is_global_ip_agrees_with_ipnet_reference(ip in arb_ip()) {
            let table = table();
            proptest::prop_assert_eq!(is_global_ip(ip), reference_is_global(ip, &table), "{}", ip);
        }
    }
}
