//! Egress control beyond the navigation check: what the browser is started with.
//!
//! Every request a page makes is checked by the executor's request guard
//! ([`rp_core::Policy::check_request`], then [`rp_core::Policy::check_resolved`] on the
//! addresses the host resolves to). The guard sees requests of the page and its same-site
//! frames; an egress proxy (`network.proxy`) also covers frames from other sites and
//! workers, and resolves names itself, so a name cannot resolve to one address for the check
//! and another for the connection.

use crate::config::NetworkConfig;

/// Chrome flags for the network settings: the proxy, with nothing bypassing it (not even
/// loopback).
#[must_use]
pub fn chrome_args(network: &NetworkConfig) -> Vec<String> {
    if network.proxy.trim().is_empty() {
        return Vec::new();
    }
    vec![
        format!("--proxy-server={}", network.proxy.trim()),
        "--proxy-bypass-list=<-loopback>".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_covers_all_traffic() {
        let mut n = NetworkConfig::default();
        assert!(chrome_args(&n).is_empty());
        n.proxy = "http://127.0.0.1:3128".into();
        assert_eq!(
            chrome_args(&n),
            vec![
                "--proxy-server=http://127.0.0.1:3128".to_owned(),
                "--proxy-bypass-list=<-loopback>".to_owned()
            ]
        );
    }
}
