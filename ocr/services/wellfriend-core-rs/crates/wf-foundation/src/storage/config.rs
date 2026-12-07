//! Port of `src/backend/integrations/storage/config.ts` (`readObjectStorageConfig`,
//! `assertVpsLocalStorageRoot`, `objectStorageConfigurationHealth`) and the
//! adapter selection of `src/backend/integrations/storage/object-storage.ts`
//! (`createObjectStorage`).
//!
//! Every validation branch and error message matches the TypeScript source,
//! including the JavaScript string semantics it relies on (`String.trim`,
//! `Number.parseInt`, `new URL`).

use std::fmt;
use std::sync::Arc;

use super::{OBJECT_STORAGE_MAX_PRESIGN_TTL_SECONDS, Provider, SharedStorage};

/// `ObjectStorageProvider`, including the disabled `local` compatibility mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectStorageProvider {
    Local,
    BunnyS3,
    S3Compatible,
    VpsLocal,
}

impl ObjectStorageProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::BunnyS3 => "bunny_s3",
            Self::S3Compatible => "s3_compatible",
            Self::VpsLocal => "vps_local",
        }
    }

    /// The canonical provider, `None` for the disabled `local` mode.
    pub fn canonical(self) -> Option<Provider> {
        match self {
            Self::Local => None,
            Self::BunnyS3 => Some(Provider::BunnyS3),
            Self::S3Compatible => Some(Provider::S3Compatible),
            Self::VpsLocal => Some(Provider::VpsLocal),
        }
    }
}

/// `ObjectStorageConfig`. Secrets are redacted from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ObjectStorageConfig {
    pub provider: ObjectStorageProvider,
    pub required: bool,
    pub local_root: String,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub bucket: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub read_only_access_key_id: Option<String>,
    pub read_only_secret_access_key: Option<String>,
    pub credential_revision: Option<String>,
    pub prefix: String,
    pub presign_ttl_seconds: u32,
}

impl fmt::Debug for ObjectStorageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redact = |value: &Option<String>| value.as_ref().map(|_| "<redacted>");
        f.debug_struct("ObjectStorageConfig")
            .field("provider", &self.provider)
            .field("required", &self.required)
            .field("local_root", &self.local_root)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &redact(&self.secret_access_key))
            .field("read_only_access_key_id", &self.read_only_access_key_id)
            .field(
                "read_only_secret_access_key",
                &redact(&self.read_only_secret_access_key),
            )
            .field("credential_revision", &self.credential_revision)
            .field("prefix", &self.prefix)
            .field("presign_ttl_seconds", &self.presign_ttl_seconds)
            .finish()
    }
}

/// A configuration refusal. The message is the exact TypeScript message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ObjectStorageConfigError(pub String);

impl ObjectStorageConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

type ConfigResult<T> = Result<T, ObjectStorageConfigError>;

/// `isRequiredCanonicalObjectStorage`.
pub fn is_required_canonical_object_storage(config: &ObjectStorageConfig) -> bool {
    config.required && config.provider != ObjectStorageProvider::Local
}

use crate::js::{is_js_whitespace, trim as js_trim};

/// `trimmed`: the trimmed value, or `None` when absent or blank.
fn trimmed(value: Option<&str>) -> Option<String> {
    let result = js_trim(value?);
    (!result.is_empty()).then(|| result.to_owned())
}

fn parse_boolean(value: Option<&str>, fallback: bool) -> ConfigResult<bool> {
    match value {
        None => Ok(fallback),
        Some(value) if js_trim(value).is_empty() => Ok(fallback),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_REQUIRED must be true or false.",
        )),
    }
}

/// `Number.parseInt(value, 10)` restricted to the outcome that matters here:
/// `Some(n)` for a finite integer that fits `i128`, `None` for `NaN` or a
/// value far outside every accepted range.
fn js_parse_int_base10(value: &str) -> Option<i128> {
    let rest = value.trim_start_matches(is_js_whitespace);
    let (negative, digits) = match rest.as_bytes().first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, rest),
    };
    let digits: &str = &digits[..digits
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(digits.len())];
    if digits.is_empty() {
        return None;
    }
    // Anything beyond 30 significant digits is outside every accepted range;
    // clamp instead of overflowing.
    let significant = digits.trim_start_matches('0');
    let magnitude: i128 = if significant.len() > 30 {
        i128::MAX / 2
    } else if significant.is_empty() {
        0
    } else {
        significant.parse().ok()?
    };
    Some(if negative { -magnitude } else { magnitude })
}

fn parse_ttl(value: Option<&str>) -> ConfigResult<u32> {
    let source = match value {
        Some(value) if !value.is_empty() => value,
        _ => "900",
    };
    match js_parse_int_base10(source) {
        Some(parsed)
            if (1..=i128::from(OBJECT_STORAGE_MAX_PRESIGN_TTL_SECONDS)).contains(&parsed) =>
        {
            Ok(parsed as u32)
        }
        _ => Err(ObjectStorageConfigError(format!(
            "WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS must be between 1 and {OBJECT_STORAGE_MAX_PRESIGN_TTL_SECONDS}."
        ))),
    }
}

fn normalize_prefix(value: Option<&str>) -> ConfigResult<String> {
    let source = match value {
        Some(value) if !value.is_empty() => value,
        _ => "wellfriend",
    };
    let prefix = js_trim(source)
        .trim_start_matches('/')
        .trim_end_matches('/');
    if prefix.is_empty() || prefix.contains('\\') || prefix.split('/').any(|part| part == "..") {
        return Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_PREFIX must be a safe relative key prefix.",
        ));
    }
    Ok(prefix.to_owned())
}

/// `new URL(endpoint)`; a parse failure is the WHATWG `TypeError: Invalid URL`.
fn parse_url(endpoint: &str) -> ConfigResult<url::Url> {
    url::Url::parse(endpoint).map_err(|_| ObjectStorageConfigError::new("Invalid URL"))
}

fn endpoint_is_safe(endpoint: &str) -> ConfigResult<bool> {
    let url = parse_url(endpoint)?;
    if url.scheme() == "https" {
        return Ok(true);
    }
    let hostname = url.host_str().unwrap_or("");
    Ok(url.scheme() == "http" && ["127.0.0.1", "localhost", "::1", "[::1]"].contains(&hostname))
}

/// POSIX `path.isAbsolute`.
pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// POSIX `path.normalize` of an absolute path without the trailing separator,
/// i.e. `path.resolve(absolute, ...segments)`.
pub(crate) fn resolve_absolute(base: &str, segments: &[&str]) -> String {
    fn push<'a>(component: &'a str, parts: &mut Vec<&'a str>) {
        for part in component.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
    }
    let mut parts: Vec<&str> = Vec::new();
    // `path.resolve` restarts at the right-most absolute segment.
    match segments.iter().rposition(|segment| is_absolute(segment)) {
        Some(index) => {
            for segment in &segments[index..] {
                push(segment, &mut parts);
            }
        }
        None => {
            push(base, &mut parts);
            for segment in segments {
                push(segment, &mut parts);
            }
        }
    }
    format!("/{}", parts.join("/"))
}

/// `assertVpsLocalStorageRoot`: the resolved root of an existing, real,
/// private (`mode & 0o077 == 0`) directory.
pub fn assert_vps_local_storage_root(root: &str) -> ConfigResult<String> {
    use std::os::unix::fs::PermissionsExt;

    if !is_absolute(root) {
        return Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be an absolute path for vps_local storage.",
        ));
    }
    let resolved = resolve_absolute(root, &[]);
    let Ok(stat) = std::fs::symlink_metadata(&resolved) else {
        return Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be an existing private directory for vps_local storage.",
        ));
    };
    if !stat.is_dir() || stat.file_type().is_symlink() {
        return Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be a real directory for vps_local storage.",
        ));
    }
    if stat.permissions().mode() & 0o077 != 0 {
        return Err(ObjectStorageConfigError::new(
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must not grant group or world access.",
        ));
    }
    Ok(resolved)
}

/// Reads one variable the way Node populates `process.env` (lossy UTF-8).
fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

impl ObjectStorageConfig {
    /// `readObjectStorageConfig(process.env)`.
    pub fn from_env() -> ConfigResult<Self> {
        Self::from_environment(process_env)
    }

    /// `readObjectStorageConfig(env)` over any variable lookup.
    pub fn from_environment<F>(env: F) -> ConfigResult<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| env(name);
        let provider_value = trimmed(get("WELLFRIEND_OBJECT_STORAGE_PROVIDER").as_deref())
            .unwrap_or_else(|| "local".to_owned());
        let provider = match provider_value.as_str() {
            "local" => ObjectStorageProvider::Local,
            "bunny_s3" => ObjectStorageProvider::BunnyS3,
            "s3_compatible" => ObjectStorageProvider::S3Compatible,
            "vps_local" => ObjectStorageProvider::VpsLocal,
            _ => {
                return Err(ObjectStorageConfigError::new(
                    "WELLFRIEND_OBJECT_STORAGE_PROVIDER must be local, bunny_s3, s3_compatible, or vps_local.",
                ));
            }
        };

        // Field initialisers run in the TypeScript object-literal order, so the
        // first failing validation is the same one.
        let required = parse_boolean(get("WELLFRIEND_OBJECT_STORAGE_REQUIRED").as_deref(), false)?;
        let local_root = trimmed(get("WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT").as_deref())
            .unwrap_or_else(|| "./var/object-storage".to_owned());
        let endpoint = trimmed(get("WELLFRIEND_OBJECT_STORAGE_ENDPOINT").as_deref());
        let region = trimmed(get("WELLFRIEND_OBJECT_STORAGE_REGION").as_deref());
        let bucket = trimmed(get("WELLFRIEND_OBJECT_STORAGE_BUCKET").as_deref());
        let access_key_id = trimmed(get("WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID").as_deref());
        let secret_access_key =
            trimmed(get("WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY").as_deref());
        // Bunny uses a single storage-zone access key for both credentials. A
        // private S3-compatible service such as MinIO needs a separate identity
        // for the read-only policy, so only that provider requires this variable.
        let read_only_access_key_id =
            trimmed(get("WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID").as_deref());
        let read_only_secret_access_key =
            trimmed(get("WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY").as_deref());
        let credential_revision =
            trimmed(get("WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION").as_deref());
        let prefix = normalize_prefix(get("WELLFRIEND_OBJECT_STORAGE_PREFIX").as_deref())?;
        let presign_ttl_seconds =
            parse_ttl(get("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS").as_deref())?;

        let mut config = Self {
            provider,
            required,
            local_root,
            endpoint,
            region,
            bucket,
            access_key_id,
            secret_access_key,
            read_only_access_key_id,
            read_only_secret_access_key,
            credential_revision,
            prefix,
            presign_ttl_seconds,
        };

        match config.provider {
            ObjectStorageProvider::BunnyS3 | ObjectStorageProvider::S3Compatible => {
                config.validate_s3()?
            }
            ObjectStorageProvider::VpsLocal => {
                if !config.required {
                    return Err(ObjectStorageConfigError::new(
                        "vps_local canonical storage requires WELLFRIEND_OBJECT_STORAGE_REQUIRED=true.",
                    ));
                }
                config.local_root = assert_vps_local_storage_root(&config.local_root)?;
                config.bucket = Some("vps-local".to_owned());
                config.region = Some("vps-local".to_owned());
            }
            ObjectStorageProvider::Local => {
                if config.required {
                    return Err(ObjectStorageConfigError::new(
                        "WELLFRIEND_OBJECT_STORAGE_REQUIRED=true requires provider bunny_s3, s3_compatible, or vps_local.",
                    ));
                }
            }
        }
        Ok(config)
    }

    fn validate_s3(&self) -> ConfigResult<()> {
        let bunny = self.provider == ObjectStorageProvider::BunnyS3;
        let missing: Vec<&str> = [
            ("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", &self.endpoint),
            ("WELLFRIEND_OBJECT_STORAGE_REGION", &self.region),
            ("WELLFRIEND_OBJECT_STORAGE_BUCKET", &self.bucket),
            (
                "WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID",
                &self.access_key_id,
            ),
            (
                "WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY",
                &self.secret_access_key,
            ),
            (
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY",
                &self.read_only_secret_access_key,
            ),
            (
                "WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION",
                &self.credential_revision,
            ),
        ]
        .into_iter()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name)
        .collect();
        if !missing.is_empty() {
            return Err(ObjectStorageConfigError(format!(
                "{} object storage is missing: {}.",
                if bunny { "Bunny" } else { "S3-compatible" },
                missing.join(", ")
            )));
        }
        let endpoint = self.endpoint.as_deref().unwrap_or_default();
        if !endpoint_is_safe(endpoint)? {
            // The trailing space is part of the TypeScript message.
            return Err(ObjectStorageConfigError::new(
                "Object storage endpoint must use HTTPS (except loopback tests). ",
            ));
        }
        if bunny {
            let url = parse_url(endpoint)?;
            if url.scheme() == "https"
                && (url.host_str() != Some("de-s3.storage.bunnycdn.com")
                    || self.region.as_deref() != Some("de"))
            {
                return Err(ObjectStorageConfigError::new(
                    "Bunny object storage must use the approved Frankfurt endpoint and de region.",
                ));
            }
            if self.bucket != self.access_key_id {
                return Err(ObjectStorageConfigError::new(
                    "Bunny S3 access key ID must equal the storage-zone/bucket name.",
                ));
            }
        }
        if self.secret_access_key == self.read_only_secret_access_key {
            return Err(ObjectStorageConfigError::new(
                "Bunny write and read-only credentials must be distinct.",
            ));
        }
        if self.provider == ObjectStorageProvider::S3Compatible {
            if self.read_only_access_key_id.is_none() {
                return Err(ObjectStorageConfigError::new(
                    "S3-compatible object storage is missing: WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID.",
                ));
            }
            if self.access_key_id == self.read_only_access_key_id {
                return Err(ObjectStorageConfigError::new(
                    "S3-compatible write and read-only access key IDs must be distinct.",
                ));
            }
        }
        Ok(())
    }
}

/// `objectStorageConfigurationHealth().state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigurationState {
    Disabled,
    Misconfigured,
    Configured,
}

impl ConfigurationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Misconfigured => "misconfigured",
            Self::Configured => "configured",
        }
    }
}

/// `objectStorageConfigurationHealth(env)`.
pub fn object_storage_configuration_health<F>(env: F) -> (ConfigurationState, String)
where
    F: Fn(&str) -> Option<String>,
{
    match ObjectStorageConfig::from_environment(env) {
        Ok(config) if config.provider == ObjectStorageProvider::Local => (
            ConfigurationState::Disabled,
            "Canonical object storage is disabled; compatibility stores remain authoritative."
                .to_owned(),
        ),
        Ok(_) => (
            ConfigurationState::Configured,
            "Canonical object storage configuration is complete.".to_owned(),
        ),
        Err(error) => (ConfigurationState::Misconfigured, error.0),
    }
}

/// `createObjectStorage(config)`. The `local` provider is refused with the
/// TypeScript message; use [`storage_from_env`] for the `Option` form.
pub fn create_object_storage(config: &ObjectStorageConfig) -> ConfigResult<SharedStorage> {
    match config.provider {
        ObjectStorageProvider::BunnyS3 | ObjectStorageProvider::S3Compatible => {
            Ok(Arc::new(super::s3::S3ObjectStorage::new(config)?))
        }
        ObjectStorageProvider::VpsLocal => Ok(Arc::new(
            super::vps_local::VpsLocalObjectStorage::new(config)?,
        )),
        ObjectStorageProvider::Local => Err(ObjectStorageConfigError::new(
            "The canonical object-storage adapter is not enabled; legacy local storage remains active.",
        )),
    }
}

/// The configured canonical store from the process environment: `None` when
/// the provider is `local` (canonical storage disabled), an error on any
/// misconfiguration, exactly where TypeScript throws.
pub async fn storage_from_env() -> ConfigResult<Option<SharedStorage>> {
    storage_from_config(&ObjectStorageConfig::from_env()?)
}

/// [`storage_from_env`] for an already-read configuration.
pub fn storage_from_config(config: &ObjectStorageConfig) -> ConfigResult<Option<SharedStorage>> {
    if config.provider == ObjectStorageProvider::Local {
        return Ok(None);
    }
    create_object_storage(config).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_trim_matches_ecmascript() {
        assert_eq!(js_trim("\u{FEFF} a \u{3000}"), "a");
        assert_eq!(js_trim("\u{0085}a"), "\u{0085}a");
    }

    #[test]
    fn parse_int_matches_number_parse_int() {
        assert_eq!(js_parse_int_base10(" 15"), Some(15));
        assert_eq!(js_parse_int_base10("12abc"), Some(12));
        assert_eq!(js_parse_int_base10("1e3"), Some(1));
        assert_eq!(js_parse_int_base10("0x10"), Some(0));
        assert_eq!(js_parse_int_base10("-5"), Some(-5));
        assert_eq!(js_parse_int_base10("+7"), Some(7));
        assert_eq!(js_parse_int_base10("abc"), None);
        assert_eq!(js_parse_int_base10(""), None);
        assert_eq!(js_parse_int_base10("-"), None);
        assert!(js_parse_int_base10(&"9".repeat(60)).unwrap() > 900);
    }

    #[test]
    fn resolve_matches_node_path_resolve() {
        assert_eq!(resolve_absolute("/a//b/./c/", &[]), "/a/b/c");
        assert_eq!(resolve_absolute("/a/b/../c", &[]), "/a/c");
        assert_eq!(resolve_absolute("/", &[]), "/");
        assert_eq!(resolve_absolute("/../..", &[]), "/");
        assert_eq!(resolve_absolute("/r", &["x", "y"]), "/r/x/y");
        assert_eq!(resolve_absolute("/r", &["/abs", "y"]), "/abs/y");
    }
}
