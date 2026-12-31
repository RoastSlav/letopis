//! The SSRF guard: only http and https, and never an address inside the private or local
//! networks unless the settings allow it (tests, local development). The check returns the
//! vetted addresses for a domain name so the fetcher can pin them for the hop.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use letopis_core::error::FetchError;
use url::Url;

/// Checks a URL before any request goes out and returns the vetted addresses
/// for a domain name — empty for a literal IP or when private addresses are
/// allowed. The fetcher pins the returned addresses for the hop, so a DNS answer
/// cannot change between the check and the connect that follows.
pub(crate) async fn check(url: &Url, allow_private: bool) -> Result<Vec<SocketAddr>, FetchError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(not_allowed(format!(
            "scheme {:?} is not http or https",
            url.scheme()
        )));
    }
    let Some(host) = url.host_str() else {
        return Err(not_allowed("no host in the URL".to_string()));
    };
    if allow_private {
        return Ok(Vec::new());
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| not_allowed("no port in the URL".to_string()))?;
    let kind = url
        .host()
        .ok_or_else(|| not_allowed("no host in the URL".to_string()))?
        .to_owned();
    let addresses = match &kind {
        // Literal addresses need no DNS, brackets included.
        url::Host::Ipv4(v4) => vec![SocketAddr::new(IpAddr::V4(*v4), port)],
        url::Host::Ipv6(v6) => vec![SocketAddr::new(IpAddr::V6(*v6), port)],
        _ => tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| FetchError::Network {
                message: format!("could not resolve {host}: {e}"),
            })?
            .collect(),
    };
    vet(host, &addresses, kind)
}

/// The vetting half of [`check`], pure so its tests need no DNS: every address
/// must be public; a name with no address is a network error; a literal address
/// — decided by the `url::Host` itself — is its own host, so nothing is returned
/// to pin.
fn vet(
    host: &str,
    addresses: &[SocketAddr],
    kind: url::Host<String>,
) -> Result<Vec<SocketAddr>, FetchError> {
    if addresses.is_empty() {
        return Err(FetchError::Network {
            message: format!("could not resolve {host}: no addresses"),
        });
    }
    for address in addresses {
        if is_forbidden(address.ip()) {
            return Err(not_allowed(format!(
                "{host} resolves to a private, loopback or local address"
            )));
        }
    }
    if matches!(kind, url::Host::Ipv4(_) | url::Host::Ipv6(_)) {
        return Ok(Vec::new());
    }
    Ok(addresses.to_vec())
}

/// The error every refusal uses, so prompts can say why.
fn not_allowed(reason: String) -> FetchError {
    FetchError::NotAllowed { reason }
}

/// Addresses the guard refuses: loopback, private, link-local, unique-local and
/// unspecified.
fn is_forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => {
            // An IPv4-mapped address (`::ffff:127.0.0.1`) is judged by its embedded v4.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_v4(v4);
            }
            v6.is_loopback() || v6.is_unspecified() || v6.is_unique_local() || is_link_local(v6)
        }
    }
}

/// The v4 half of [`is_forbidden`]: loopback, private, link-local and unspecified.
fn is_forbidden_v4(v4: Ipv4Addr) -> bool {
    v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
}

/// `fe80::/10`, the IPv6 link-local range (std has no `is_link_local` for v6).
fn is_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `url::Host` of a URL, built the real way (a name and a literal go
    /// through `Url::parse`, never a hand-made flag).
    fn host_of(url: &str) -> url::Host<String> {
        Url::parse(url).unwrap().host().unwrap().to_owned()
    }

    /// Two public addresses of a name come back both, in order.
    #[test]
    fn a_name_keeps_its_public_addresses_in_order() {
        let addresses = vec![
            "93.184.216.34:443".parse().unwrap(),
            "93.184.215.34:443".parse().unwrap(),
        ];
        let result = vet("example.test", &addresses, host_of("http://example.test")).unwrap();
        assert_eq!(result, addresses);
    }

    /// A private address anywhere in the list refuses the name, even after a
    /// public one.
    #[test]
    fn a_private_address_after_a_public_one_is_refused() {
        let addresses = vec![
            "93.184.216.34:443".parse().unwrap(),
            "10.0.0.1:443".parse().unwrap(),
        ];
        let error = vet("example.test", &addresses, host_of("http://example.test")).unwrap_err();
        assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");
    }

    /// A name with no address is a network error naming the host.
    #[test]
    fn no_addresses_is_a_network_error() {
        let error = vet("example.test", &[], host_of("http://example.test")).unwrap_err();
        assert_eq!(
            error,
            FetchError::Network {
                message: "could not resolve example.test: no addresses".to_string()
            }
        );
    }

    /// A public literal is its own host: nothing to pin, empty.
    #[test]
    fn a_public_literal_needs_no_pinning() {
        let addresses = vec!["93.184.216.34:443".parse().unwrap()];
        let result = vet("93.184.216.34", &addresses, host_of("http://93.184.216.34")).unwrap();
        assert_eq!(result, Vec::new());
    }

    /// A private literal is refused like a private name.
    #[test]
    fn a_private_literal_is_refused() {
        let addresses = vec!["127.0.0.1:443".parse().unwrap()];
        let error = vet("127.0.0.1", &addresses, host_of("http://127.0.0.1")).unwrap_err();
        assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");
    }
}
