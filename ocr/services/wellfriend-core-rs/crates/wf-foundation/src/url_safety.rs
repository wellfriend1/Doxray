//! `src/lib/tools/public-url-safety.cjs`: the public-hostname check every
//! outbound URL a customer supplies goes through before a connection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// `normalizeHostnameForAddressCheck(value)`.
pub fn normalize_hostname(value: &str) -> String {
    let mut hostname = js_trim(value).to_lowercase();
    if hostname.starts_with('[') && hostname.ends_with(']') && hostname.len() >= 2 {
        hostname = hostname[1..hostname.len() - 1].to_owned();
    }
    if let Some(zone) = hostname.find('%') {
        hostname.truncate(zone);
    }
    if hostname.ends_with('.') {
        hostname.pop();
    }
    hostname
}

use crate::js::trim as js_trim;

/// `isLocalHostname(value)`.
pub fn is_local_hostname(value: &str) -> bool {
    let hostname = normalize_hostname(value);
    hostname == "localhost"
        || hostname == "localhost.localdomain"
        || hostname.ends_with(".localhost")
}

/// `net.isIP(value)`: 4, 6 or 0.
pub fn ip_family(value: &str) -> u8 {
    match value.parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => 4,
        Ok(IpAddr::V6(_)) => 6,
        Err(_) => 0,
    }
}

/// `Number.parseInt(part, 10)`: leading decimal digits after optional
/// whitespace and sign; `None` for `NaN`.
fn parse_int(part: &str) -> Option<i64> {
    let text = js_trim(part);
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    let value: i64 = digits[..end].parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `ipv4Parts(address)`.
fn ipv4_parts(address: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = address.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0_u8; 4];
    for (slot, part) in out.iter_mut().zip(parts) {
        let value = parse_int(part)?;
        if !(0..=255).contains(&value) {
            return None;
        }
        *slot = value as u8;
    }
    Some(out)
}

/// `mappedIPv4FromIPv6(address)`: mapped and IPv4-compatible forms.
pub fn mapped_ipv4_from_ipv6(address: &str) -> Option<String> {
    let normalized = normalize_hostname(address);
    let prefix = ["::ffff:", "0:0:0:0:0:ffff:", "::", "0:0:0:0:0:0:"]
        .into_iter()
        .find(|prefix| normalized.starts_with(prefix))?;
    let tail = &normalized[prefix.len()..];
    if tail.contains('.') {
        return ipv4_parts(tail).map(|p| format!("{}.{}.{}.{}", p[0], p[1], p[2], p[3]));
    }
    let (high, low) = tail.split_once(':')?;
    let hex = |group: &str| {
        (!group.is_empty() && group.len() <= 4 && group.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(group, 16).ok())
            .flatten()
    };
    let (high, low) = (hex(high)?, hex(low)?);
    Some(format!(
        "{}.{}.{}.{}",
        (high >> 8) & 0xff,
        high & 0xff,
        (low >> 8) & 0xff,
        low & 0xff
    ))
}

/// `isPrivateIPv4(address)`: anything that is not four octets is private.
pub fn is_private_ipv4(address: &str) -> bool {
    let Some([a, b, c, d]) = ipv4_parts(address) else {
        return true;
    };
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && (b == 168 || b == 0))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113)
        || a >= 224
        || (a == 255 && b == 255 && c == 255 && d == 255)
}

/// `isPrivateIPv6(address)`.
pub fn is_private_ipv6(address: &str) -> bool {
    let normalized = normalize_hostname(address);
    if let Some(mapped) = mapped_ipv4_from_ipv6(&normalized) {
        return is_private_ipv4(&mapped);
    }
    if normalized.starts_with("::ffff:") || normalized.starts_with("0:0:0:0:0:ffff:") {
        return true;
    }
    if normalized == "::1" || normalized == "::" {
        return true;
    }
    if let Ok(parsed) = normalized.parse::<Ipv6Addr>()
        && let Some(private) = translated_ipv6_is_private(&parsed)
    {
        return private;
    }
    let first = normalized.split(':').next().unwrap_or_default();
    let first = if first.is_empty() { "0" } else { first };
    let end = first
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(first.len());
    if end > 0
        && let Ok(group) = i64::from_str_radix(&first[..end], 16)
        && ((group & 0xfe00) == 0xfc00 || (group & 0xffc0) == 0xfe80 || (group & 0xff00) == 0xff00)
    {
        return true;
    }
    normalized.starts_with("2001:db8:")
        || normalized == "2001:db8::"
        || normalized.starts_with("2002:")
}

/// IPv6 ranges that stand for an IPv4 address, or for a scope that is never
/// global (the CommonJS helper's `translatedIPv6IsPrivate` judges them alike):
///
/// | Range | Verdict |
/// |---|---|
/// | `64:ff9b::/96` (NAT64, RFC 6052) | the embedded IPv4 (last 32 bits) decides |
/// | `64:ff9b:1::/48` (local-use NAT64, RFC 8215) | private: a local translator, never global |
/// | `2001::/32` (Teredo, RFC 4380) | private when the server IPv4 (bits 32-63) or the client IPv4 (last 32 bits, inverted) is |
/// | `2002::/16` (6to4, RFC 3056) | private (the embedded IPv4, bits 16-47, is never needed to decide: the whole range is refused, as before) |
/// | `fec0::/10` (site-local, deprecated by RFC 3879) | private |
///
/// `None` when the address is in none of them.
fn translated_ipv6_is_private(address: &Ipv6Addr) -> Option<bool> {
    let s = address.segments();
    let v4 = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        Ipv4Addr::new(a, b, c, d).to_string()
    };
    if s[0] & 0xffc0 == 0xfec0 {
        return Some(true);
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return Some(is_private_ipv4(&v4(s[6], s[7])));
    }
    if s[..3] == [0x64, 0xff9b, 1] {
        return Some(true);
    }
    if s[..2] == [0x2001, 0] {
        let server = v4(s[2], s[3]);
        let client = v4(!s[6], !s[7]);
        return Some(is_private_ipv4(&server) || is_private_ipv4(&client));
    }
    if s[0] == 0x2002 {
        return Some(true);
    }
    None
}

/// `isPrivateAddress(address)`: an unparsable address is private.
pub fn is_private_address(address: &str) -> bool {
    let normalized = normalize_hostname(address);
    match ip_family(&normalized) {
        4 => is_private_ipv4(&normalized),
        6 => is_private_ipv6(&normalized),
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAddress {
    pub address: String,
    pub family: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub ok: bool,
    pub reason: Option<&'static str>,
    pub addresses: Vec<ResolvedAddress>,
}

impl Resolution {
    fn refused(reason: &'static str, addresses: Vec<ResolvedAddress>) -> Self {
        Self {
            ok: false,
            reason: Some(reason),
            addresses,
        }
    }
}

/// The `lookup` of `resolvePublicHostname`: `dns.lookup(hostname, { all: true })`.
pub type Lookup = dyn Fn(String) -> futures_lookup::LookupFuture + Send + Sync;

pub mod futures_lookup {
    use std::future::Future;
    use std::net::IpAddr;
    use std::pin::Pin;

    pub type LookupFuture = Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>>;

    /// The system resolver (`getaddrinfo`), as `dns.lookup` uses it.
    pub fn system(hostname: String) -> LookupFuture {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((hostname.as_str(), 0))
                .await?
                .map(|address| address.ip())
                .collect())
        })
    }
}

/// `resolvePublicHostname(hostname, { lookup })`.
pub async fn resolve_public_hostname(hostname: &str, lookup: &Lookup) -> Resolution {
    let normalized = normalize_hostname(hostname);
    if normalized.is_empty() {
        return Resolution::refused("missing-hostname", Vec::new());
    }
    if is_local_hostname(&normalized) {
        return Resolution::refused("local-hostname", Vec::new());
    }
    let literal = ip_family(&normalized);
    if literal != 0 {
        let addresses = vec![ResolvedAddress {
            address: normalized.clone(),
            family: literal,
        }];
        if is_private_address(&normalized) {
            return Resolution::refused("private-address", addresses);
        }
        return Resolution {
            ok: true,
            reason: None,
            addresses,
        };
    }
    let answers = match lookup(normalized).await {
        Ok(answers) => answers,
        Err(_) => return Resolution::refused("lookup-failed", Vec::new()),
    };
    if answers.is_empty() {
        return Resolution::refused("lookup-empty", Vec::new());
    }
    let addresses: Vec<ResolvedAddress> = answers
        .into_iter()
        .map(|ip| {
            let address = normalize_hostname(&ip.to_string());
            let family = if ip.is_ipv4() { 4 } else { 6 };
            ResolvedAddress { address, family }
        })
        .collect();
    if addresses
        .iter()
        .any(|entry| is_private_address(&entry.address))
    {
        return Resolution::refused("private-address", addresses);
    }
    Resolution {
        ok: true,
        reason: None,
        addresses,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_like_the_commonjs_helper() {
        for private in [
            "10.0.0.1",
            "127.0.0.1",
            "100.64.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "192.168.1.1",
            "192.0.0.1",
            "198.18.0.1",
            "198.51.100.7",
            "203.0.113.7",
            "224.0.0.1",
            "0.0.0.0",
            "::1",
            "::",
            "::ffff:10.0.0.1",
            "::ffff:a00:1",
            "::10.0.0.1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2002::1",
            "[::1]",
            "fe80::1%eth0",
            "not-an-ip",
        ] {
            assert!(is_private_address(private), "{private}");
        }
        for public in [
            "93.184.216.34",
            "8.8.8.8",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "::808:808",
        ] {
            assert!(!is_private_address(public), "{public}");
        }
        assert_eq!(
            mapped_ipv4_from_ipv6("::ffff:c0a8:101").as_deref(),
            Some("192.168.1.1")
        );
        assert_eq!(normalize_hostname(" Example.COM. "), "example.com");
        assert!(is_local_hostname("api.localhost"));
        assert!(is_local_hostname("LOCALHOST."));
    }

    #[test]
    fn ipv6_ranges_that_embed_an_ipv4_address_are_judged_by_it() {
        for private in [
            // NAT64 well-known prefix: the IPv4 it stands for is private.
            "64:ff9b::10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:0:0:0:0:c0a8:101",
            "[64:ff9b::127.0.0.1]",
            // Local-use NAT64: a local translator, whatever it embeds.
            "64:ff9b:1::8.8.8.8",
            "64:ff9b:1:abcd::808:808",
            // Teredo: a private client (last 32 bits, inverted) or server.
            "2001:0:4136:e378:8000:63bf:f5ff:fffe",
            "2001:0:4136:e378:8000:63bf:80ff:fffe",
            "2001:0:a00:1:8000:63bf:f7f7:f7f7",
            "2001::",
            // 6to4: the embedded IPv4 (bits 16-47) is private, and the whole
            // range stays refused.
            "2002:a00:1::1",
            "2002:7f00:1::",
            "2002:c0a8:101::1",
            "2002:808:808::1",
            // Deprecated site-local.
            "fec0::1",
            "feff::1",
            "fed0:1234::5",
        ] {
            assert!(is_private_address(private), "{private}");
        }
        for public in [
            "64:ff9b::8.8.8.8",
            "64:ff9b::5db8:d822",
            "2001:0:4136:e378:8000:63bf:f7f7:f7f7",
            "2001:4860:4860::8888",
            "2001:1::5",
            "2003::1",
        ] {
            assert!(!is_private_address(public), "{public}");
        }
    }

    #[tokio::test]
    async fn resolves_literals_and_lookups() {
        let never: Box<Lookup> = Box::new(|_| Box::pin(async { panic!("no lookup for literals") }));
        assert!(resolve_public_hostname("93.184.216.34", &*never).await.ok);
        assert_eq!(
            resolve_public_hostname("10.1.2.3", &*never).await.reason,
            Some("private-address")
        );
        assert_eq!(
            resolve_public_hostname("", &*never).await.reason,
            Some("missing-hostname")
        );
        assert_eq!(
            resolve_public_hostname("localhost", &*never).await.reason,
            Some("local-hostname")
        );
        let mixed: Box<Lookup> = Box::new(|_| {
            Box::pin(async {
                Ok(vec![
                    "93.184.216.34".parse().unwrap(),
                    "10.0.0.1".parse().unwrap(),
                ])
            })
        });
        assert_eq!(
            resolve_public_hostname("rebind.example", &*mixed)
                .await
                .reason,
            Some("private-address")
        );
        let empty: Box<Lookup> = Box::new(|_| Box::pin(async { Ok(Vec::new()) }));
        assert_eq!(
            resolve_public_hostname("empty.example", &*empty)
                .await
                .reason,
            Some("lookup-empty")
        );
        let failing: Box<Lookup> =
            Box::new(|_| Box::pin(async { Err(std::io::Error::other("nxdomain")) }));
        assert_eq!(
            resolve_public_hostname("missing.example", &*failing)
                .await
                .reason,
            Some("lookup-failed")
        );
    }
}
