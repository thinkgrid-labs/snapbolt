//! Outbound network policy (SSRF defence).
//!
//! Three layers, all required:
//! 1. [`validate_url`] — scheme, credentials, host allowlist and IP-literal checks,
//!    applied to the requested URL **and every redirect hop**.
//! 2. [`SafeResolver`] — DNS answers are filtered through [`is_forbidden_ip`] and the
//!    connection is made to the vetted address, so DNS rebinding cannot swap in an
//!    internal address after the check.
//! 3. The HTTP client ignores proxy environment variables, so resolution and
//!    connection always go through (2).

use crate::config::Config;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use url::{Host, Url};

/// Why a URL was rejected by the network policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    /// Malformed or unsupported URL (scheme, credentials, missing host).
    Invalid(&'static str),
    /// Host not in `ALLOWED_DOMAINS`.
    DomainNotAllowed,
    /// Host is, or resolves only to, a loopback/private/reserved address.
    ForbiddenAddress,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyError::Invalid(why) => write!(f, "invalid URL: {why}"),
            PolicyError::DomainNotAllowed => f.write_str("domain not in ALLOWED_DOMAINS"),
            PolicyError::ForbiddenAddress => {
                f.write_str("destination address is private or reserved")
            }
        }
    }
}

impl std::error::Error for PolicyError {}

fn is_forbidden_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_unspecified()          // 0.0.0.0
        || a == 0                // 0.0.0.0/8 "this network"
        || ip.is_loopback()      // 127.0.0.0/8
        || ip.is_private()       // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local()    // 169.254/16 (cloud metadata)
        || (a == 100 && (64..=127).contains(&b)) // 100.64/10 CGNAT
        || (a == 192 && b == 0 && c == 0)        // 192.0.0.0/24 IETF protocol assignments
        || (a == 192 && b == 0 && c == 2)        // TEST-NET-1
        || (a == 198 && (18..=19).contains(&b))  // 198.18/15 benchmarking
        || (a == 198 && b == 51 && c == 100)     // TEST-NET-2
        || (a == 203 && b == 0 && c == 113)      // TEST-NET-3
        || ip.is_multicast()     // 224/4
        || a >= 240 // 240/4 reserved + broadcast
}

fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4); // ::ffff:a.b.c.d
    }
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        // 64:ff9b::/96 NAT64
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    if s[0] == 0x2002 {
        // 2002::/16 6to4
        return Some(Ipv4Addr::new(
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ));
    }
    if s[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() && !ip.is_unspecified() {
        // ::a.b.c.d (deprecated IPv4-compatible)
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    None
}

fn is_forbidden_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = embedded_v4(ip) {
        return is_forbidden_v4(v4);
    }
    let s0 = ip.segments()[0];
    ip.is_unspecified()                 // ::
        || ip.is_loopback()             // ::1
        || ip.is_multicast()            // ff00::/8
        || ip.is_unique_local()         // fc00::/7
        || ip.is_unicast_link_local()   // fe80::/10
        || (s0 & 0xffc0) == 0xfec0      // fec0::/10 site-local (deprecated)
        || (s0 == 0x2001 && ip.segments()[1] == 0x0db8) // 2001:db8::/32 documentation
        || s0 == 0x0100 // 100::/64 discard (conservatively whole 100::/16)
}

/// True for addresses an image fetch must never connect to: loopback, private,
/// link-local (incl. cloud metadata), CGNAT, multicast, documentation and other
/// reserved ranges — including IPv4 addresses embedded in IPv6.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => is_forbidden_v6(v6),
    }
}

/// Checks one URL (the request or a redirect target) against the policy.
pub fn validate_url(url: &Url, config: &Config) -> Result<(), PolicyError> {
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(PolicyError::Invalid("only http and https URLs are allowed")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PolicyError::Invalid("credentials in URLs are not allowed"));
    }
    let host = url.host().ok_or(PolicyError::Invalid("URL has no host"))?;
    let host_str = match &host {
        Host::Domain(d) => d.to_string(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    };
    if !config.is_domain_allowed(&host_str) {
        return Err(PolicyError::DomainNotAllowed);
    }
    // The configured origin is trusted: the operator chose it explicitly (it may be
    // the app itself on loopback, or a bucket on a private network). Trust covers
    // that origin only: same scheme, host and port, under its base path. The
    // resolver exempts the origin's host name from the address filter, so any other
    // URL on that host (another port or path) is refused outright; otherwise it
    // would reach private services the policy exists to protect.
    let origin_host = config
        .origin
        .as_ref()
        .and_then(|o| o.host_str())
        .is_some_and(|o| o.eq_ignore_ascii_case(&host_str));
    let trusted_origin = origin_host && config.within_origin(url);
    if origin_host && !trusted_origin && !config.allow_private_networks {
        return Err(PolicyError::ForbiddenAddress);
    }
    if !config.allow_private_networks && !trusted_origin {
        let literal = match host {
            Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
            Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
            Host::Domain(_) => None,
        };
        // IP literals never reach the resolver, so they are checked here.
        if literal.is_some_and(is_forbidden_ip) {
            return Err(PolicyError::ForbiddenAddress);
        }
    }
    Ok(())
}

/// DNS resolver that drops forbidden addresses from every answer
/// (except for the configured, trusted origin host).
#[derive(Debug, Clone)]
pub struct SafeResolver {
    pub allow_private_networks: bool,
    pub trusted_host: Option<String>,
}

impl Resolve for SafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let allow_private = self.allow_private_networks
            || self
                .trusted_host
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(&host));
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| allow_private || !is_forbidden_ip(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(PolicyError::ForbiddenAddress)
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Builds the outbound HTTP client with the policy wired in.
pub fn build_client(config: Arc<Config>) -> anyhow::Result<reqwest::Client> {
    let redirect_cfg = config.clone();
    let max_redirects = config.max_redirects;
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > max_redirects {
            return attempt.error("too many redirects");
        }
        match validate_url(attempt.url(), &redirect_cfg) {
            Ok(()) => attempt.follow(),
            Err(e) => attempt.error(e),
        }
    });
    Ok(reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(SafeResolver {
            allow_private_networks: config.allow_private_networks,
            trusted_host: config
                .origin
                .as_ref()
                .and_then(|o| o.host_str())
                .map(str::to_string),
        }))
        .redirect(policy)
        .connect_timeout(config.connect_timeout)
        .timeout(config.fetch_timeout)
        .user_agent(concat!("snapbolt-server/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(allowed: &[&str], allow_private: bool) -> Config {
        Config {
            allowed_domains: allowed.iter().map(|s| s.to_string()).collect(),
            allow_private_networks: allow_private,
            ..Config::default()
        }
    }

    #[test]
    fn forbidden_ipv4_ranges() {
        for ip in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            assert!(
                is_forbidden_ip(ip.parse().unwrap()),
                "{ip} should be forbidden"
            );
        }
    }

    #[test]
    fn allowed_public_ipv4() {
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
        ] {
            assert!(
                !is_forbidden_ip(ip.parse().unwrap()),
                "{ip} should be allowed"
            );
        }
    }

    #[test]
    fn forbidden_ipv6_ranges_and_embedded_v4() {
        for ip in [
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "::127.0.0.1",
            "100::1",
        ] {
            assert!(
                is_forbidden_ip(ip.parse().unwrap()),
                "{ip} should be forbidden"
            );
        }
        for ip in [
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::",
        ] {
            assert!(
                !is_forbidden_ip(ip.parse().unwrap()),
                "{ip} should be allowed"
            );
        }
    }

    #[test]
    fn validate_url_rules() {
        let c = cfg(&[], false);
        let check = |u: &str| validate_url(&Url::parse(u).unwrap(), &c);
        assert_eq!(check("https://cdn.example.com/a.jpg"), Ok(()));
        assert!(matches!(
            check("ftp://example.com/a.jpg"),
            Err(PolicyError::Invalid(_))
        ));
        assert!(matches!(
            check("file:///etc/passwd"),
            Err(PolicyError::Invalid(_))
        ));
        assert!(matches!(
            check("data:image/png;base64,AAAA"),
            Err(PolicyError::Invalid(_))
        ));
        assert!(matches!(
            check("http://user:pw@example.com/"),
            Err(PolicyError::Invalid(_))
        ));
        assert_eq!(
            check("http://127.0.0.1/"),
            Err(PolicyError::ForbiddenAddress)
        );
        assert_eq!(
            check("http://0x7f000001/"),
            Err(PolicyError::ForbiddenAddress)
        );
        assert_eq!(
            check("http://2130706433/"),
            Err(PolicyError::ForbiddenAddress)
        );
        assert_eq!(
            check("http://[::ffff:7f00:1]/"),
            Err(PolicyError::ForbiddenAddress)
        );
        assert_eq!(
            check("http://169.254.169.254/latest/"),
            Err(PolicyError::ForbiddenAddress)
        );
    }

    #[test]
    fn allowlist_and_private_override() {
        let c = cfg(&["example.com"], false);
        let check = |u: &str| validate_url(&Url::parse(u).unwrap(), &c);
        assert_eq!(check("https://img.example.com/a"), Ok(()));
        assert_eq!(check("https://EXAMPLE.com./a"), Ok(()));
        assert_eq!(
            check("https://notexample.com/a"),
            Err(PolicyError::DomainNotAllowed)
        );
        assert_eq!(
            check("https://example.com.evil.net/a"),
            Err(PolicyError::DomainNotAllowed)
        );

        let dev = cfg(&[], true);
        assert_eq!(
            validate_url(&Url::parse("http://127.0.0.1:8080/").unwrap(), &dev),
            Ok(())
        );
    }

    #[tokio::test]
    async fn resolver_rejects_names_resolving_to_loopback() {
        let r = SafeResolver {
            allow_private_networks: false,
            trusted_host: None,
        };
        let err = r.resolve("localhost".parse().unwrap()).await.err();
        assert!(
            err.is_some(),
            "localhost must not resolve under the default policy"
        );

        let dev = SafeResolver {
            allow_private_networks: true,
            trusted_host: None,
        };
        assert!(dev.resolve("localhost".parse().unwrap()).await.is_ok());

        let origin = SafeResolver {
            allow_private_networks: false,
            trusted_host: Some("localhost".into()),
        };
        assert!(origin.resolve("localhost".parse().unwrap()).await.is_ok());
    }
}
