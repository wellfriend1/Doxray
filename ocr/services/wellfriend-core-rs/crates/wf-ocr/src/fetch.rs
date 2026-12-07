//! URL input for `POST /jobs` (architecture §13.2, §16): the document is
//! fetched server-side by an SSRF-safe fetcher.
//!
//! - HTTPS only (plain HTTP only while the core runs in test mode), no
//!   credentials in the URL;
//! - the host must resolve to public addresses only, by the core's check
//!   (`wf_foundation::url_safety::resolve_public_hostname`: no private,
//!   loopback, link-local, carrier-grade NAT, metadata or documentation
//!   ranges);
//! - DNS is resolved once per hop and the connection is pinned to the
//!   checked addresses (`resolve_to_addrs`), so a second lookup cannot
//!   rebind the name to an internal address between the check and the
//!   connection;
//! - redirects are followed by hand, at most [`MAX_REDIRECTS`], and every hop
//!   is checked again exactly like the first URL;
//! - the body is read with a hard cap (the endpoint's upload limit) and one
//!   deadline covers every hop ([`TIMEOUT`]);
//! - the content type is sniffed from the downloaded bytes like an upload's
//!   (`crate::upload::sniff`); the server's declared type is ignored.
//!
//! Every refusal of the destination is the same answer, so the fetcher
//! cannot be used to map a network.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use ocr_core::OcrErrorCode;
use url::Url;
use wf_foundation::url_safety::{Lookup, futures_lookup, resolve_public_hostname};

use crate::error::{ApiCode, OcrApiError};
use crate::upload::clean_name;

pub const MAX_REDIRECTS: usize = 3;
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// How a URL may be fetched.
#[derive(Clone)]
pub struct FetchPolicy {
    /// Plain HTTP is accepted (test mode only).
    pub allow_http: bool,
    /// The body cap: the endpoint's upload limit.
    pub max_bytes: usize,
    pub timeout: Duration,
    pub max_redirects: usize,
    /// The resolver (the system's in production).
    pub lookup: Arc<Lookup>,
    /// Addresses a test treats as public (a local test server). Always
    /// empty outside tests; production never sets it.
    pub test_public: Vec<IpAddr>,
}

impl FetchPolicy {
    /// The policy of a request: HTTPS (HTTP too in test mode), the system
    /// resolver, the endpoint's upload limit.
    pub fn for_request(max_bytes: usize, test_mode: bool) -> Self {
        FetchPolicy {
            allow_http: test_mode,
            max_bytes,
            timeout: TIMEOUT,
            max_redirects: MAX_REDIRECTS,
            lookup: Arc::new(futures_lookup::system),
            test_public: Vec::new(),
        }
    }
}

/// A downloaded document.
#[derive(Clone, Debug)]
pub struct Fetched {
    pub bytes: Bytes,
    /// A safe file name from the final URL's last path segment.
    pub name: String,
    pub redirects: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// Not an allowed URL, or a hop resolves to a non-public address.
    Unsafe,
    /// The body is over the cap.
    TooLarge(usize),
    /// The download failed (status, timeout, too many redirects, network).
    Failed(String),
}

impl FetchError {
    /// The API error, on the `url` parameter.
    pub fn to_api(&self) -> OcrApiError {
        match self {
            FetchError::Unsafe => OcrApiError::invalid(
                "The URL must be public HTTPS and resolve to a public address.",
            )
            .with("param", "url"),
            FetchError::TooLarge(limit) => {
                OcrApiError::new(ApiCode::Engine(OcrErrorCode::FileTooLarge))
                    .message(format!(
                        "The file is larger than {} MB.",
                        limit / (1024 * 1024)
                    ))
                    .with("max_bytes", *limit as u64)
                    .with("param", "url")
            }
            FetchError::Failed(detail) => {
                OcrApiError::invalid("The document could not be downloaded from the URL.")
                    .with("param", "url")
                    .detail(detail.clone())
            }
        }
    }
}

/// The checked host and the addresses to pin the connection to.
async fn check(url: &Url, policy: &FetchPolicy) -> Result<(String, Vec<SocketAddr>), FetchError> {
    let scheme_ok = url.scheme() == "https" || (policy.allow_http && url.scheme() == "http");
    if !scheme_ok || !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::Unsafe);
    }
    let host = url.host_str().ok_or(FetchError::Unsafe)?.to_owned();
    let port = url.port_or_known_default().ok_or(FetchError::Unsafe)?;
    let resolved = resolve_public_hostname(&host, &*policy.lookup).await;
    let addresses: Vec<IpAddr> = resolved
        .addresses
        .iter()
        .filter_map(|entry| {
            entry
                .address
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()
        })
        .collect();
    let allowed = if resolved.ok {
        true
    } else {
        // Tests only: a local server's own address, exactly as listed.
        resolved.reason == Some("private-address")
            && !addresses.is_empty()
            && addresses.iter().all(|ip| policy.test_public.contains(ip))
    };
    if !allowed || addresses.is_empty() {
        return Err(FetchError::Unsafe);
    }
    Ok((
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        addresses
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect(),
    ))
}

fn file_name(url: &Url) -> String {
    let last = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    let decoded = percent_decode(last);
    let name = clean_name(&decoded);
    if name == "upload" {
        "download".to_owned()
    } else {
        name
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Fetches `raw` under `policy` (module docs).
pub async fn fetch(raw: &str, policy: &FetchPolicy) -> Result<Fetched, FetchError> {
    let mut url = Url::parse(raw.trim()).map_err(|_| FetchError::Unsafe)?;
    url.set_fragment(None);
    let deadline = Instant::now() + policy.timeout;
    let remaining = || deadline.saturating_duration_since(Instant::now());
    for hop in 0..=policy.max_redirects {
        let (host, pinned) = check(&url, policy).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(remaining())
            .pool_max_idle_per_host(0)
            .no_proxy()
            .resolve_to_addrs(&host, &pinned)
            .user_agent("Wellfriend-OCR-Fetch/1")
            .build()
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        let mut response = tokio::time::timeout(remaining(), client.get(url.clone()).send())
            .await
            .map_err(|_| FetchError::Failed("timeout".into()))?
            .map_err(|error| {
                FetchError::Failed(if error.is_timeout() {
                    "timeout".into()
                } else {
                    "connect".into()
                })
            })?;
        let status = response.status();
        if status.is_redirection() {
            if hop == policy.max_redirects {
                return Err(FetchError::Failed("too many redirects".into()));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| FetchError::Failed("a redirect without a location".into()))?;
            url = url.join(location).map_err(|_| FetchError::Unsafe)?;
            url.set_fragment(None);
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::Failed(format!("status {}", status.as_u16())));
        }
        if response
            .content_length()
            .is_some_and(|length| length > policy.max_bytes as u64)
        {
            return Err(FetchError::TooLarge(policy.max_bytes));
        }
        let mut body = BytesMut::new();
        loop {
            let chunk = tokio::time::timeout(remaining(), response.chunk())
                .await
                .map_err(|_| FetchError::Failed("timeout".into()))?
                .map_err(|_| FetchError::Failed("the download was cut off".into()))?;
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > policy.max_bytes {
                return Err(FetchError::TooLarge(policy.max_bytes));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Fetched {
            bytes: body.freeze(),
            name: file_name(&url),
            redirects: hop,
        });
    }
    Err(FetchError::Failed("too many redirects".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000000000000000";

    /// A local HTTP server answering each path from a table; it records
    /// every request line, so a test can see what was (never) asked.
    struct Server {
        port: u16,
        seen: Arc<Mutex<Vec<String>>>,
    }

    async fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 8192];
                    let mut read = 0;
                    while !buffer[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buffer[read..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => read += n,
                        }
                    }
                    let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    let line = head.lines().next().unwrap_or("").to_owned();
                    log.lock().unwrap().push(line.clone());
                    let path = line.split(' ').nth(1).unwrap_or("/").to_owned();
                    let reply = routes
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|(_, r)| r.clone())
                        .unwrap_or_else(|| {
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_vec()
                        });
                    let _ = socket.write_all(&reply).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Server { port, seen }
    }

    fn ok(body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn redirect(to: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    /// `docs.test` resolves to the local server, which this policy treats
    /// as public; every other name resolves to `10.0.0.7`.
    fn policy(max_bytes: usize) -> FetchPolicy {
        FetchPolicy {
            allow_http: true,
            max_bytes,
            timeout: Duration::from_secs(5),
            max_redirects: MAX_REDIRECTS,
            lookup: Arc::new(|host: String| {
                Box::pin(async move {
                    Ok(vec![if host == "docs.test" {
                        IpAddr::from([127, 0, 0, 1])
                    } else {
                        IpAddr::from([10, 0, 0, 7])
                    }])
                }) as futures_lookup::LookupFuture
            }),
            test_public: vec![IpAddr::from([127, 0, 0, 1])],
        }
    }

    #[tokio::test]
    async fn a_public_url_downloads_and_its_type_is_sniffed_from_the_bytes() {
        let server = serve(vec![("/scans/Invoice%207.png", ok(PNG))]).await;
        let fetched = fetch(
            &format!(
                "http://docs.test:{}/scans/Invoice%207.png#page=2",
                server.port
            ),
            &policy(1024),
        )
        .await
        .unwrap();
        assert_eq!(&fetched.bytes[..], PNG);
        assert_eq!(fetched.name, "Invoice_7.png");
        assert_eq!(fetched.redirects, 0);
        assert_eq!(
            crate::upload::sniff(&fetched.bytes).unwrap(),
            "image/png",
            "the declared text/plain is ignored"
        );
        // Redirects within the public host are followed (and re-checked).
        let server = serve(vec![
            ("/a", redirect("/b")),
            ("/b", redirect("/c.png")),
            ("/c.png", ok(PNG)),
        ])
        .await;
        let fetched = fetch(
            &format!("http://docs.test:{}/a", server.port),
            &policy(1024),
        )
        .await
        .unwrap();
        assert_eq!((fetched.redirects, fetched.name.as_str()), (2, "c.png"));
    }

    #[tokio::test]
    async fn a_private_address_is_refused_before_any_connection() {
        let server = serve(vec![("/x.png", ok(PNG))]).await;
        let production = FetchPolicy {
            test_public: Vec::new(),
            ..policy(1024)
        };
        for url in [
            format!("http://127.0.0.1:{}/x.png", server.port),
            format!("http://localhost:{}/x.png", server.port),
            format!("http://docs.test:{}/x.png", server.port),
            format!("http://[::1]:{}/x.png", server.port),
            "http://169.254.169.254/latest/meta-data".to_owned(),
            "http://internal.test/x.png".to_owned(),
        ] {
            assert_eq!(
                fetch(&url, &production).await.unwrap_err(),
                FetchError::Unsafe,
                "{url}"
            );
        }
        assert!(server.seen.lock().unwrap().is_empty(), "nothing was asked");
        // Only https outside test mode, and never credentials in the URL.
        let strict = FetchPolicy {
            allow_http: false,
            ..policy(1024)
        };
        for url in [
            format!("http://docs.test:{}/x.png", server.port),
            format!("https://user:pw@docs.test:{}/x.png", server.port),
            "ftp://docs.test/x.png".to_owned(),
            "file:///etc/passwd".to_owned(),
            "not a url".to_owned(),
        ] {
            assert_eq!(
                fetch(&url, &strict).await.unwrap_err(),
                FetchError::Unsafe,
                "{url}"
            );
        }
        assert!(server.seen.lock().unwrap().is_empty());
        let error = FetchError::Unsafe.to_api();
        assert_eq!(error.status().as_u16(), 400);
        assert_eq!(
            error.extra.get("param").and_then(|v| v.as_str()),
            Some("url")
        );
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_address_is_refused_at_that_hop() {
        let server = serve(vec![
            (
                "/to-metadata",
                redirect("http://169.254.169.254/latest/meta-data"),
            ),
            ("/to-internal", redirect("http://internal.test/secret")),
            ("/hop", redirect("/to-loopback")),
            ("/to-loopback", redirect("http://127.0.0.2/secret")),
        ])
        .await;
        for path in ["/to-metadata", "/to-internal", "/hop"] {
            assert_eq!(
                fetch(
                    &format!("http://docs.test:{}{path}", server.port),
                    &policy(1024)
                )
                .await
                .unwrap_err(),
                FetchError::Unsafe,
                "{path}"
            );
        }
        // Too many hops, even public ones.
        let server = serve(vec![
            ("/1", redirect("/2")),
            ("/2", redirect("/3")),
            ("/3", redirect("/4")),
            ("/4", redirect("/5")),
            ("/5", ok(PNG)),
        ])
        .await;
        assert_eq!(
            fetch(
                &format!("http://docs.test:{}/1", server.port),
                &policy(1024)
            )
            .await
            .unwrap_err(),
            FetchError::Failed("too many redirects".into())
        );
        assert_eq!(
            server.seen.lock().unwrap().len(),
            4,
            "three redirects, then stop"
        );
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused_with_or_without_a_length() {
        let big = vec![b'x'; 4096];
        let mut chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..4 {
            chunked.extend_from_slice(b"400\r\n");
            chunked.extend_from_slice(&[b'y'; 1024]);
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let server = serve(vec![("/declared", ok(&big)), ("/chunked", chunked)]).await;
        for path in ["/declared", "/chunked"] {
            assert_eq!(
                fetch(
                    &format!("http://docs.test:{}{path}", server.port),
                    &policy(1000)
                )
                .await
                .unwrap_err(),
                FetchError::TooLarge(1000),
                "{path}"
            );
        }
        let error = FetchError::TooLarge(50 * 1024 * 1024).to_api();
        assert_eq!(error.code.as_str(), "file_too_large");
        // A failing status is a failed download, not a refusal.
        assert_eq!(
            fetch(
                &format!("http://docs.test:{}/missing", server.port),
                &policy(1000)
            )
            .await
            .unwrap_err(),
            FetchError::Failed("status 404".into())
        );
    }

    #[test]
    fn names_come_from_the_last_path_segment() {
        let name = |u: &str| file_name(&Url::parse(u).unwrap());
        assert_eq!(name("https://a.test/x/scan%20one.pdf?x=1"), "scan_one.pdf");
        assert_eq!(name("https://a.test/"), "download");
        assert_eq!(name("https://a.test/..%2F..%2Fetc%2Fpasswd"), "passwd");
    }
}
