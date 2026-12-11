//! The one HTTPS client every adapter uses: an egress host allowlist per
//! adapter instance, HTTPS only (plain HTTP only to loopback when a test
//! asks for it), no redirects, no proxy from the environment, connect and
//! total timeouts, and a response size cap. Request bodies and secret
//! headers are never logged or included in errors.

use std::time::{Duration, Instant, SystemTime};

use reqwest::Url;

use crate::error::{ModelError, ModelErrorKind};
use crate::ratelimit::{self, RateLimitObservation};
use crate::secrets::Secret;

#[derive(Clone, Debug)]
pub struct HttpClientConfig {
    /// Hosts this adapter instance may call (exact match, lowercase).
    pub allowed_hosts: Vec<String>,
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
    pub max_response_bytes: usize,
    /// Permit `http://` to 127.0.0.1 / ::1 / localhost (local model servers
    /// and recorded-fixture tests). Off by default.
    pub allow_loopback_http: bool,
    /// Optional explicitly configured SOCKS5 tunnel on 127.0.0.1, with remote DNS.
    pub loopback_socks_port: Option<u16>,
}

impl HttpClientConfig {
    pub fn new(allowed_hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        HttpClientConfig {
            allowed_hosts: allowed_hosts
                .into_iter()
                .map(|h| h.into().to_ascii_lowercase())
                .collect(),
            connect_timeout: Duration::from_secs(10),
            total_timeout: Duration::from_secs(300),
            max_response_bytes: 8 * 1024 * 1024,
            allow_loopback_http: false,
            loopback_socks_port: None,
        }
    }

    /// Adds the host of `base_url` to the allowlist, and allows plain HTTP
    /// when it is a loopback URL.
    pub fn allow_base_url(mut self, base_url: &str) -> Result<Self, ModelError> {
        let url = Url::parse(base_url)
            .map_err(|_| ModelError::config("The model base URL is invalid."))?;
        let host = url
            .host_str()
            .ok_or_else(|| ModelError::config("The model base URL has no host."))?;
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if url.scheme() == "http" && is_loopback(&host) {
            self.allow_loopback_http = true;
        }
        if !self.allowed_hosts.contains(&host) {
            self.allowed_hosts.push(host);
        }
        Ok(self)
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

#[derive(Clone, Debug)]
pub enum HeaderValue {
    Plain(String),
    Secret(Secret),
}

#[derive(Clone)]
pub struct HttpRequest {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, HeaderValue)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    /// Overrides the client's response size cap (batch result files).
    pub max_response_bytes: Option<usize>,
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("body_bytes", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

impl HttpRequest {
    pub fn post_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        HttpRequest {
            method: reqwest::Method::POST,
            url: url.into(),
            headers: vec![(
                "content-type".into(),
                HeaderValue::Plain("application/json".into()),
            )],
            body: Some(serde_json::to_vec(body).unwrap_or_default()),
            timeout: None,
            max_response_bytes: None,
        }
    }

    pub fn get(url: impl Into<String>) -> Self {
        HttpRequest {
            method: reqwest::Method::GET,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout: None,
            max_response_bytes: None,
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers
            .push((name.to_owned(), HeaderValue::Plain(value.into())));
        self
    }

    pub fn secret_header(mut self, name: &str, value: Secret) -> Self {
        self.headers
            .push((name.to_owned(), HeaderValue::Secret(value)));
        self
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub elapsed: Duration,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Result<serde_json::Value, ModelError> {
        serde_json::from_slice(&self.body).map_err(|_| {
            ModelError::invalid_output("The provider returned a body that is not JSON.")
        })
    }

    pub fn rate_limit(&self) -> Option<RateLimitObservation> {
        ratelimit::parse_headers(&self.headers, SystemTime::now())
    }

    /// Maps a non-2xx response to a typed error (shared by every adapter).
    pub fn error(&self, provider: &str) -> ModelError {
        let body: serde_json::Value = serde_json::from_slice(&self.body).unwrap_or_default();
        // Anthropic: {"type":"error","error":{"type":"overloaded_error","message":...}}
        // OpenAI: {"error":{"type":..,"message":..}}; Gemini: {"error":{"status":..,"message":..}}
        let err = body.get("error");
        let err_type = err
            .and_then(|e| {
                e.get("type")
                    .or_else(|| e.get("status"))
                    .or_else(|| e.get("code"))
            })
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let message: String = err
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
            .or_else(|| body.get("message").and_then(|v| v.as_str()))
            .unwrap_or("")
            .chars()
            .take(300)
            .collect();
        let kind = match self.status {
            429 => ModelErrorKind::RateLimited,
            529 | 503 => ModelErrorKind::Overloaded,
            _ if err_type == "overloaded_error" => ModelErrorKind::Overloaded,
            408 | 504 => ModelErrorKind::Timeout,
            401 | 403 => ModelErrorKind::Auth,
            404 => ModelErrorKind::NotFound,
            413 => ModelErrorKind::TooLarge,
            s if s >= 500 => ModelErrorKind::Server,
            _ => ModelErrorKind::BadRequest,
        };
        let mut error = ModelError::new(
            kind,
            format!("{provider}: HTTP {} {err_type} {message}", self.status),
        )
        .with_status(self.status);
        error.retry_after = ratelimit::retry_after(&self.headers);
        error.rate_limit = self.rate_limit().map(Box::new);
        error
    }
}

#[derive(Clone, Debug)]
pub struct HttpClient {
    inner: reqwest::Client,
    config: HttpClientConfig,
}

impl HttpClient {
    pub fn new(config: HttpClientConfig) -> Result<Self, ModelError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(config.connect_timeout)
            .timeout(config.total_timeout)
            .https_only(!config.allow_loopback_http)
            .no_proxy();
        if let Some(port) = config.loopback_socks_port {
            if port == 0 || config.allow_loopback_http {
                return Err(ModelError::config("A SOCKS tunnel requires a nonzero port and HTTPS."));
            }
            let proxy = reqwest::Proxy::https(format!("socks5h://127.0.0.1:{port}"))
                .map_err(|_| ModelError::config("The explicit SOCKS tunnel is invalid."))?;
            builder = builder.proxy(proxy);
        }
        let inner = builder
            .build()
            .map_err(|_| ModelError::config("The HTTPS client could not be built."))?;
        Ok(HttpClient { inner, config })
    }

    pub fn config(&self) -> &HttpClientConfig {
        &self.config
    }

    /// Whether `url` may be called: an allowed host, HTTPS on the default
    /// port (or loopback HTTP when enabled), and no credentials in the URL.
    pub fn approved(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if !self.config.allowed_hosts.contains(&host)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return false;
        }
        match parsed.scheme() {
            "https" => parsed.port().is_none_or(|p| p == 443) || is_loopback(&host),
            "http" => self.config.allow_loopback_http && is_loopback(&host),
            _ => false,
        }
    }

    /// Sends one request (no retries; the engine owns retry policy).
    pub async fn send(&self, request: HttpRequest) -> Result<HttpResponse, ModelError> {
        if !self.approved(&request.url) {
            return Err(ModelError::config(
                "The model endpoint is not on this adapter's egress allowlist.",
            ));
        }
        let mut builder = self.inner.request(request.method.clone(), &request.url);
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout.min(self.config.total_timeout));
        }
        for (name, value) in &request.headers {
            builder = match value {
                HeaderValue::Plain(v) => builder.header(name.as_str(), v.as_str()),
                HeaderValue::Secret(s) => {
                    let mut hv =
                        reqwest::header::HeaderValue::from_str(s.expose()).map_err(|_| {
                            ModelError::new(
                                ModelErrorKind::Auth,
                                "The provider credential is not a valid header.",
                            )
                        })?;
                    hv.set_sensitive(true);
                    builder.header(name.as_str(), hv)
                }
            };
        }
        if let Some(body) = request.body.clone() {
            builder = builder.body(body);
        }
        let started = Instant::now();
        let mut response = builder.send().await.map_err(transport_error)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|v| (k.as_str().to_owned(), v.to_owned()))
            })
            .collect();
        let cap = request
            .max_response_bytes
            .unwrap_or(self.config.max_response_bytes);
        if response
            .content_length()
            .is_some_and(|len| len > cap as u64)
        {
            return Err(ModelError::new(
                ModelErrorKind::TooLarge,
                "The provider response exceeded its size limit.",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if body.len() + chunk.len() > cap {
                return Err(ModelError::new(
                    ModelErrorKind::TooLarge,
                    "The provider response exceeded its size limit.",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            headers,
            body,
            elapsed: started.elapsed(),
        })
    }
}

fn transport_error(error: reqwest::Error) -> ModelError {
    if error.is_timeout() {
        ModelError::new(
            ModelErrorKind::Timeout,
            "The provider did not respond in time.",
        )
    } else {
        ModelError::new(
            ModelErrorKind::Network,
            "The provider could not be reached.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_rejects_other_hosts_ports_schemes_and_userinfo() {
        let client = HttpClient::new(HttpClientConfig::new(["api.anthropic.com"])).unwrap();
        assert!(client.approved("https://api.anthropic.com/v1/messages"));
        assert!(client.approved("https://API.anthropic.com:443/v1/messages"));
        assert!(!client.approved("http://api.anthropic.com/v1/messages"));
        assert!(!client.approved("https://api.anthropic.com:8443/v1/messages"));
        assert!(!client.approved("https://evil.example/v1/messages"));
        assert!(!client.approved("https://user:pw@api.anthropic.com/v1/messages"));
        assert!(!client.approved("https://api.anthropic.com.evil.example/"));
        assert!(!client.approved("http://127.0.0.1:9/"));
    }

    #[test]
    fn loopback_http_only_when_enabled() {
        let cfg = HttpClientConfig::new(Vec::<String>::new())
            .allow_base_url("http://127.0.0.1:4100")
            .unwrap();
        let client = HttpClient::new(cfg).unwrap();
        assert!(client.approved("http://127.0.0.1:4100/v1/messages"));
        assert!(!client.approved("http://10.0.0.1:4100/v1/messages"));
    }

    #[test]
    fn status_mapping() {
        let resp = |status: u16, body: &str| HttpResponse {
            status,
            headers: vec![("retry-after".into(), "3".into())],
            body: body.as_bytes().to_vec(),
            elapsed: Duration::ZERO,
        };
        assert_eq!(resp(429, "{}").error("p").kind, ModelErrorKind::RateLimited);
        assert_eq!(
            resp(429, "{}").error("p").retry_after,
            Some(Duration::from_secs(3))
        );
        assert_eq!(resp(529, "{}").error("p").kind, ModelErrorKind::Overloaded);
        assert_eq!(
            resp(
                500,
                r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#
            )
            .error("p")
            .kind,
            ModelErrorKind::Overloaded
        );
        assert_eq!(resp(502, "").error("p").kind, ModelErrorKind::Server);
        assert_eq!(resp(400, "").error("p").kind, ModelErrorKind::BadRequest);
        assert_eq!(resp(401, "").error("p").kind, ModelErrorKind::Auth);
    }
}
