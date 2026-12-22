//! URL and address checks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// Normalizes what the model passed to `navigate`: adds `https://` when there is no scheme.
///
/// Returns `None` for the history keywords `back`, `forward` and `reload`.
pub fn normalize(raw: &str) -> Result<Option<Url>, String> {
    let trimmed = raw.trim();
    if matches!(trimmed, "back" | "forward" | "reload") {
        return Ok(None);
    }
    match Url::parse(trimmed) {
        Ok(u) => Ok(Some(u)),
        Err(url::ParseError::RelativeUrlWithoutBase) => Url::parse(&format!("https://{trimmed}"))
            .map(Some)
            .map_err(|e| format!("invalid URL {trimmed:?}: {e}")),
        Err(e) => Err(format!("invalid URL {trimmed:?}: {e}")),
    }
}

/// Whether an address is not on the public internet.
#[must_use]
pub fn is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => non_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return non_public_v4(v4);
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || v6 == Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0)
        }
    }
}

fn non_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // CGNAT 100.64.0.0/10
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 240
}

/// Whether a host name or literal points at the local machine or a private network.
#[must_use]
pub fn host_is_internal(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => is_non_public(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_non_public(IpAddr::V6(*ip)),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost"
                || name.ends_with(".localhost")
                || name.ends_with(".local")
                || name.ends_with(".internal")
                || name == "metadata.google.internal"
                // Decimal or hex IPv4 forms like 2130706433 are parsed as hosts by browsers.
                || name.parse::<u32>().is_ok()
                || name.starts_with("0x")
        }
    }
}

/// `*.example.com` matches `example.com` and its subdomains; `example.com` matches only itself.
#[must_use]
pub fn domain_matches(pattern: &str, host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let pattern = pattern.trim().to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(base) => host == base || host.ends_with(&format!(".{base}")),
        None => host == pattern,
    }
}

/// Second-level labels under which registrations are made one level deeper
/// (`shop.com.vn` is a site, not `com.vn`). A short list instead of the public suffix list:
/// enough to tell "same site" from "another site" for the risk signals.
const SECOND_LEVEL: [&str; 14] = [
    "com", "net", "org", "edu", "gov", "co", "ac", "info", "biz", "name", "pro", "int", "mil",
    "health",
];

/// The registrable domain of a host (`www.shop.com.vn` → `shop.com.vn`); IP literals and
/// single labels are their own site.
#[must_use]
pub fn site_of(host: &str) -> String {
    let host = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host.parse::<IpAddr>().is_ok() {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    if n <= 2 {
        return host;
    }
    let take = if labels[n - 1].len() == 2 && SECOND_LEVEL.contains(&labels[n - 2]) {
        3
    } else {
        2
    };
    labels[n - take..].join(".")
}

#[cfg(test)]
mod tests {
    #[test]
    fn sites_are_registrable_domains() {
        assert_eq!(site_of("www.shop.com.vn"), "shop.com.vn");
        assert_eq!(site_of("a.b.example.com"), "example.com");
        assert_eq!(site_of("bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("news.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("localhost"), "localhost");
        assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
        assert_eq!(site_of("[::1]"), "::1");
        assert_eq!(site_of("EXAMPLE.org."), "example.org");
    }

    use super::*;

    #[test]
    fn normalizes_navigate_targets() {
        assert_eq!(
            normalize("example.com").unwrap().unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(normalize("back").unwrap(), None);
        assert!(normalize("http://[::1").is_err());
    }

    #[test]
    fn classifies_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.0.1",
        ] {
            assert!(
                is_non_public(ip.parse().unwrap()),
                "{ip} should be internal"
            );
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(!is_non_public(ip.parse().unwrap()), "{ip} should be public");
        }
    }

    #[test]
    fn matches_domain_patterns() {
        assert!(domain_matches("*.bank.example", "bank.example"));
        assert!(domain_matches("*.bank.example", "www.bank.example"));
        assert!(!domain_matches("*.bank.example", "notbank.example"));
        assert!(domain_matches("shop.vn", "SHOP.vn."));
        assert!(!domain_matches("shop.vn", "a.shop.vn"));
    }
}
