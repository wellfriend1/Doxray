//! Envelope encryption of sensitive stored objects. Ports of
//! `src/backend/integrations/storage/envelope-encryption.ts`,
//! `envelope-key-service-config.ts`, `root-controlled-envelope-key-service.ts`
//! and the contract types of `src/backend/contracts/storage-control.ts`.
//!
//! Formats (byte-identical with TypeScript):
//!
//! - object bytes: AES-256-GCM with a fresh random 32-byte data key and a
//!   12-byte IV, no AAD, 16-byte tag stored separately; `storedBytes` is the
//!   bare ciphertext;
//! - [`EnvelopeEncryptionMetadata`] serialises as
//!   `{"algorithm":"AES-256-GCM","version":1,"keyReference":…,"ivBase64":…,
//!   "authTagBase64":…}`;
//! - the root-controlled key service (crate `wf-envelope-key-service`)
//!   wraps a data key into 60 bytes `IV(12) || tag(16) || ciphertext(32)` with
//!   AAD `sha256(canonical(context))` and references it as
//!   `root-controlled:r<revision>:<hex sha256 of the canonical context>`;
//! - the test key service references `test-root-key:r<N>:<iv b64>:<tag b64>`
//!   and stores the bare wrapped ciphertext.
//!
//! The root-controlled protocol is one newline-terminated JSON request per
//! Unix-socket connection (`{"version":1,"id":<uuid>,"operation":…}` followed
//! by the operation payload); the service answers one JSON line and closes.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use zeroize::{Zeroize, Zeroizing};

use crate::js::{is_js_whitespace, trim as js_trim};
use crate::storage::config::is_absolute;

/// An envelope failure. The message is the exact TypeScript message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct EnvelopeError(pub String);

impl EnvelopeError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

pub type EnvelopeResult<T> = Result<T, EnvelopeError>;

const UNAVAILABLE: &str = "Sensitive object encryption key service is unavailable.";

/// `StorageObjectNamespace`.
pub const STORAGE_OBJECT_NAMESPACES: [&str; 8] = [
    "source",
    "quarantine",
    "validated",
    "derivative",
    "representation",
    "evidence",
    "temporary",
    "backup-manifest",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorType {
    User,
    Guest,
    ServiceAccount,
    System,
}

/// Distinguishes an absent optional property from an explicit `null`; the
/// key service hashes the context as sent, so the two are not equivalent.
fn present<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// `StorageOperationContext`. `None` optional fields are omitted from the
/// wire, `Some(None)` is sent as `null`. Unknown properties of a stored
/// context are preserved in `extra` so a persisted context round-trips to the
/// same key-service digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageOperationContext {
    pub request_id: String,
    pub trace_id: String,
    pub span_id: String,
    pub organisation_id: String,
    pub workspace_id: String,
    pub actor_type: ActorType,
    pub actor_id: String,
    pub policy_decision_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_job_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub dispatch_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub attempt_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub document_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub version_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub backend_id: Option<Option<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `EnvelopeEncryptionMetadata`, in the TypeScript property order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeEncryptionMetadata {
    pub algorithm: String,
    pub version: u32,
    pub key_reference: String,
    pub iv_base64: String,
    pub auth_tag_base64: String,
}

impl EnvelopeEncryptionMetadata {
    /// A stored `EnvelopeEncryptionMetadata` as TypeScript uses it
    /// (`value ?? null`): `None` for `null`, otherwise the object with missing
    /// string properties read as empty (TypeScript never writes them; decryption
    /// then fails on the empty IV or key reference).
    pub fn from_stored(value: &Value) -> Option<Self> {
        if value.is_null() {
            return None;
        }
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Some(Self {
            algorithm: text("algorithm"),
            version: value
                .get("version")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1),
            key_reference: text("keyReference"),
            iv_base64: text("ivBase64"),
            auth_tag_base64: text("authTagBase64"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptionMode {
    None,
    Envelope,
}

impl EncryptionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Envelope => "envelope",
        }
    }
}

/// `EncryptedObjectBytes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedObjectBytes {
    pub plaintext_sha256: String,
    pub ciphertext_sha256: String,
    pub stored_bytes: Vec<u8>,
    pub encryption_mode: EncryptionMode,
    pub metadata: Option<EnvelopeEncryptionMetadata>,
    pub wrapped_key_base64: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyServiceHealth {
    Healthy,
    Unavailable,
}

impl KeyServiceHealth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedDataKey {
    pub key_reference: String,
    pub wrapped_key: Vec<u8>,
}

/// `EnvelopeKeyService`.
#[async_trait::async_trait]
pub trait EnvelopeKeyService: Send + Sync + fmt::Debug {
    fn provider(&self) -> &str;
    async fn health(&self) -> KeyServiceHealth;
    async fn wrap_data_key(
        &self,
        data_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<WrappedDataKey>;
    async fn unwrap_data_key(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>>;

    /// `wrapDataKey` with the context as the caller holds it. TypeScript
    /// hands the key service whatever object it has (a persisted `keyContext`
    /// included), so a service that forwards the context overrides this to
    /// send it unchanged; the default requires a well-formed context.
    async fn wrap_data_key_json(
        &self,
        data_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<WrappedDataKey> {
        self.wrap_data_key(data_key, &typed_context(context)?).await
    }

    /// `unwrapDataKey` with the context as the caller holds it; see
    /// [`EnvelopeKeyService::wrap_data_key_json`].
    async fn unwrap_data_key_json(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        self.unwrap_data_key(key_reference, wrapped_key, &typed_context(context)?)
            .await
    }
}

fn typed_context(context: &Value) -> EnvelopeResult<StorageOperationContext> {
    serde_json::from_value(context.clone())
        .map_err(|_| EnvelopeError::new("Storage operation context is invalid."))
}

pub type SharedEnvelopeKeyService = Arc<dyn EnvelopeKeyService>;

use crate::canonical_evidence::sha256_hex;

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes
}

/// `Buffer.from(value, "base64")`: Node's lenient decoder. Standard and
/// URL-safe alphabets are accepted, any other character is skipped, decoding
/// stops at the first `=`, and a dangling 6-bit group is dropped.
pub fn node_base64_decode(value: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits = 0u32;
    for byte in value.bytes() {
        let sextet = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    accumulator.zeroize();
    out
}

/// `createCipheriv("aes-256-gcm", key, iv)` + `update` + `final` +
/// `getAuthTag()`, with no AAD.
fn gcm_seal(key: &[u8], iv: &[u8; 12], plaintext: &[u8]) -> EnvelopeResult<(Vec<u8>, [u8; 16])> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::new("Invalid key length"))?;
    let mut buffer = plaintext.to_vec();
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(iv), b"", &mut buffer)
        .map_err(|_| EnvelopeError::new("Unsupported state"))?;
    Ok((buffer, tag.into()))
}

/// Go's `cipher.AEAD.Seal` for AES-256-GCM with associated data: the
/// ciphertext with the 16-byte tag appended. The platform API's secret box
/// (`internal/secretbox`) uses it; every AES-GCM call stays in this module.
pub fn seal_aes_256_gcm(
    key: &[u8],
    nonce: &[u8; 12],
    plaintext: &[u8],
    aad: &[u8],
) -> EnvelopeResult<Vec<u8>> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::new("Invalid key length"))?;
    let mut buffer = plaintext.to_vec();
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, &mut buffer)
        .map_err(|_| EnvelopeError::new("Unsupported state"))?;
    buffer.extend_from_slice(&tag);
    Ok(buffer)
}

/// Go's `cipher.AEAD.Open` for AES-256-GCM with associated data: `sealed` is
/// the ciphertext with its 16-byte tag appended.
pub fn open_aes_256_gcm(
    key: &[u8],
    nonce: &[u8; 12],
    sealed: &[u8],
    aad: &[u8],
) -> EnvelopeResult<Vec<u8>> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::new("Invalid key length"))?;
    if sealed.len() < 16 {
        return Err(EnvelopeError::new("cipher: message authentication failed"));
    }
    let (ciphertext, tag) = sealed.split_at(sealed.len() - 16);
    let mut buffer = ciphertext.to_vec();
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(nonce),
            aad,
            &mut buffer,
            Tag::from_slice(tag),
        )
        .map_err(|_| EnvelopeError::new("cipher: message authentication failed"))?;
    Ok(buffer)
}

/// `createDecipheriv("aes-256-gcm", key, iv)` + `setAuthTag(tag)` + `update`
/// + `final`, with no AAD and Node's error messages.
fn gcm_open(key: &[u8], iv: &[u8], tag: &[u8], ciphertext: &[u8]) -> EnvelopeResult<Vec<u8>> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::new("Invalid key length"))?;
    if iv.is_empty() {
        return Err(EnvelopeError::new("Invalid initialization vector"));
    }
    if iv.len() != 12 {
        // Node derives J0 through GHASH for other IV lengths; TypeScript never
        // writes one, and this port does not accept them.
        return Err(EnvelopeError::new(
            "Envelope initialization vector length is unsupported.",
        ));
    }
    if !matches!(tag.len(), 4 | 8 | 12..=16) {
        return Err(EnvelopeError(format!(
            "Invalid authentication tag length: {}",
            tag.len()
        )));
    }
    if tag.len() != 16 {
        return Err(EnvelopeError::new(
            "Envelope authentication tag length is unsupported.",
        ));
    }
    let mut buffer = ciphertext.to_vec();
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(iv),
            b"",
            &mut buffer,
            Tag::from_slice(tag),
        )
        .map_err(|_| EnvelopeError::new("Unsupported state or unable to authenticate data"))?;
    Ok(buffer)
}

/// `UnavailableEnvelopeKeyService` (provider `unconfigured`).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableEnvelopeKeyService;

#[async_trait::async_trait]
impl EnvelopeKeyService for UnavailableEnvelopeKeyService {
    fn provider(&self) -> &str {
        "unconfigured"
    }

    async fn health(&self) -> KeyServiceHealth {
        KeyServiceHealth::Unavailable
    }

    async fn wrap_data_key(
        &self,
        _data_key: &[u8],
        _context: &StorageOperationContext,
    ) -> EnvelopeResult<WrappedDataKey> {
        Err(EnvelopeError::new(UNAVAILABLE))
    }

    async fn unwrap_data_key(
        &self,
        _key_reference: &str,
        _wrapped_key: &[u8],
        _context: &StorageOperationContext,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        Err(EnvelopeError::new(UNAVAILABLE))
    }

    async fn wrap_data_key_json(
        &self,
        _data_key: &[u8],
        _context: &Value,
    ) -> EnvelopeResult<WrappedDataKey> {
        Err(EnvelopeError::new(UNAVAILABLE))
    }

    async fn unwrap_data_key_json(
        &self,
        _key_reference: &str,
        _wrapped_key: &[u8],
        _context: &Value,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        Err(EnvelopeError::new(UNAVAILABLE))
    }
}

struct TestRootKeys {
    revision: u64,
    keys: HashMap<u64, Zeroizing<Vec<u8>>>,
}

/// `TestEnvelopeKeyService` (provider `test-root-key`). Refused when
/// `NODE_ENV=production`, exactly like TypeScript.
pub struct TestEnvelopeKeyService {
    state: Mutex<TestRootKeys>,
}

impl fmt::Debug for TestEnvelopeKeyService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestEnvelopeKeyService")
            .finish_non_exhaustive()
    }
}

impl TestEnvelopeKeyService {
    pub fn new(root_key: &[u8], allow_unsafe_test_fixture: bool) -> EnvelopeResult<Self> {
        let production = std::env::var_os("NODE_ENV").is_some_and(|value| value == "production");
        Self::with_environment(root_key, allow_unsafe_test_fixture, production)
    }

    /// [`TestEnvelopeKeyService::new`] with an explicit production flag.
    pub fn with_environment(
        root_key: &[u8],
        allow_unsafe_test_fixture: bool,
        production: bool,
    ) -> EnvelopeResult<Self> {
        if !allow_unsafe_test_fixture || production {
            return Err(EnvelopeError::new(
                "The test envelope key service cannot run in production.",
            ));
        }
        if root_key.len() != 32 {
            return Err(EnvelopeError::new(
                "The test envelope root key must be exactly 32 bytes.",
            ));
        }
        let mut keys = HashMap::new();
        keys.insert(1, Zeroizing::new(root_key.to_vec()));
        Ok(Self {
            state: Mutex::new(TestRootKeys { revision: 1, keys }),
        })
    }

    /// `rotateRootKeyForFixture`.
    pub fn rotate_root_key_for_fixture(&self, root_key: &[u8]) -> EnvelopeResult<()> {
        if root_key.len() != 32 {
            return Err(EnvelopeError::new("Root key must be 32 bytes."));
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.revision += 1;
        let revision = state.revision;
        state
            .keys
            .insert(revision, Zeroizing::new(root_key.to_vec()));
        Ok(())
    }

    fn root_key(&self, revision: Option<u64>) -> EnvelopeResult<(u64, Zeroizing<Vec<u8>>)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let revision = revision.unwrap_or(state.revision);
        state
            .keys
            .get(&revision)
            .map(|key| (revision, key.clone()))
            .ok_or_else(|| EnvelopeError::new("Envelope root-key revision is unavailable."))
    }
}

/// `^test-root-key:r(\d+):([^:]+):([^:]+)$`.
fn parse_test_reference(reference: &str) -> Option<(&str, &str, &str)> {
    let rest = reference.strip_prefix("test-root-key:r")?;
    let mut parts = rest.split(':');
    let (revision, iv, tag) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || revision.is_empty()
        || !revision.bytes().all(|b| b.is_ascii_digit())
        || iv.is_empty()
        || tag.is_empty()
    {
        return None;
    }
    Some((revision, iv, tag))
}

#[async_trait::async_trait]
impl EnvelopeKeyService for TestEnvelopeKeyService {
    fn provider(&self) -> &str {
        "test-root-key"
    }

    async fn health(&self) -> KeyServiceHealth {
        KeyServiceHealth::Healthy
    }

    async fn wrap_data_key(
        &self,
        data_key: &[u8],
        _context: &StorageOperationContext,
    ) -> EnvelopeResult<WrappedDataKey> {
        let (revision, root_key) = self.root_key(None)?;
        let iv = random_bytes::<12>();
        let (wrapped_key, tag) = gcm_seal(&root_key, &iv, data_key)?;
        Ok(WrappedDataKey {
            key_reference: format!(
                "test-root-key:r{revision}:{}:{}",
                BASE64.encode(iv),
                BASE64.encode(tag)
            ),
            wrapped_key,
        })
    }

    async fn unwrap_data_key(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        _context: &StorageOperationContext,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        let (revision, iv, tag) = parse_test_reference(key_reference)
            .ok_or_else(|| EnvelopeError::new("Envelope key reference is invalid."))?;
        // `Number("0007")` is 7; a revision beyond u64 is never registered.
        let revision = revision.parse::<u64>().ok();
        let (_, root_key) = match revision {
            Some(revision) => self.root_key(Some(revision))?,
            None => {
                return Err(EnvelopeError::new(
                    "Envelope root-key revision is unavailable.",
                ));
            }
        };
        gcm_open(
            &root_key,
            &node_base64_decode(iv),
            &node_base64_decode(tag),
            wrapped_key,
        )
        .map(Zeroizing::new)
    }
}

const PROTOCOL_VERSION: u64 = 1;
const MAX_RESPONSE_BYTES: usize = 32 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 2_000;
const ROOT_CONTROLLED_PROVIDER: &str = "root-controlled-unix-v1";

/// `RootControlledEnvelopeKeyServiceOptions`.
#[derive(Debug, Clone, Default)]
pub struct RootControlledEnvelopeKeyServiceOptions {
    pub socket_path: String,
    pub timeout_ms: Option<u64>,
    /// Only meaningful for Windows named pipes in TypeScript; Unix sockets
    /// ignore it.
    pub allow_unsafe_test_pipe: bool,
}

/// `RootControlledEnvelopeKeyService` (provider `root-controlled-unix-v1`).
#[derive(Debug, Clone)]
pub struct RootControlledEnvelopeKeyService {
    socket_path: String,
    timeout: Duration,
}

/// JavaScript truthiness of a parsed JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `${value}` for a parsed JSON value.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => match value.as_f64() {
            Some(n) if n.fract() == 0.0 && n.abs() < 1e21 => format!("{n:.0}"),
            _ => value.to_string(),
        },
        Value::String(value) => value.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// `Number.isSafeInteger`.
fn is_safe_integer(value: Option<&Value>) -> Option<f64> {
    let n = value?.as_f64()?;
    (n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n)
}

/// Strict base64 of a fixed length, i.e. the decode-then-re-encode check.
fn canonical_base64(value: &str, size: usize) -> Option<Zeroizing<Vec<u8>>> {
    let decoded = Zeroizing::new(node_base64_decode(value));
    (decoded.len() == size && *Zeroizing::new(BASE64.encode(&*decoded)) == value).then_some(decoded)
}

impl RootControlledEnvelopeKeyService {
    pub fn new(options: RootControlledEnvelopeKeyServiceOptions) -> EnvelopeResult<Self> {
        if options.socket_path.is_empty() {
            return Err(EnvelopeError::new(
                "Envelope key-service socket path is required.",
            ));
        }
        if !cfg!(unix) {
            return Err(EnvelopeError::new(
                "The production envelope key service requires a Unix socket.",
            ));
        }
        if !is_absolute(&options.socket_path) {
            return Err(EnvelopeError::new(
                "Envelope key-service socket path must be absolute.",
            ));
        }
        let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(100..=10_000).contains(&timeout_ms) {
            return Err(EnvelopeError::new(
                "Envelope key-service timeout must be between 100 and 10000 milliseconds.",
            ));
        }
        Ok(Self {
            socket_path: options.socket_path,
            timeout: Duration::from_millis(timeout_ms),
        })
    }

    async fn exchange(&self, request: &[u8]) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut socket = tokio::net::UnixStream::connect(&self.socket_path)
            .await
            .map_err(|error| EnvelopeError(error.to_string()))?;
        socket
            .write_all(request)
            .await
            .map_err(|error| EnvelopeError(error.to_string()))?;
        let mut response = Zeroizing::new(Vec::new());
        let mut chunk = Zeroizing::new(vec![0u8; 8 * 1024]);
        loop {
            let read = socket
                .read(&mut chunk)
                .await
                .map_err(|error| EnvelopeError(error.to_string()))?;
            if read == 0 {
                return Ok(response);
            }
            if response.len() + read > MAX_RESPONSE_BYTES {
                return Err(EnvelopeError::new(
                    "Envelope key-service response exceeded its limit.",
                ));
            }
            response.extend_from_slice(&chunk[..read]);
        }
    }

    /// `serviceRequest`.
    async fn request(&self, operation: &str, payload: Map<String, Value>) -> EnvelopeResult<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut body = Map::new();
        body.insert("version".into(), Value::from(PROTOCOL_VERSION));
        body.insert("id".into(), Value::from(id.clone()));
        body.insert("operation".into(), Value::from(operation));
        body.extend(payload);
        let mut line = Zeroizing::new(
            serde_json::to_vec(&Value::Object(body))
                .map_err(|_| EnvelopeError::new("Envelope key-service request is invalid."))?,
        );
        line.push(b'\n');
        let raw = tokio::time::timeout(self.timeout, self.exchange(&line))
            .await
            .map_err(|_| EnvelopeError::new("Envelope key service timed out."))??;
        let text = Zeroizing::new(String::from_utf8_lossy(&raw).into_owned());
        let invalid = || EnvelopeError::new("Envelope key-service response is invalid.");
        let response: Value = serde_json::from_str(js_trim(&text)).map_err(|_| invalid())?;
        if response.is_null() {
            // `null.version` throws inside the TypeScript `try`.
            return Err(invalid());
        }
        let version_ok = response.get("version").and_then(Value::as_f64) == Some(1.0);
        let id_ok = response.get("id").and_then(Value::as_str) == Some(id.as_str());
        if !version_ok || !id_ok {
            return Err(EnvelopeError::new(
                "Envelope key-service response identity is invalid.",
            ));
        }
        if !truthy(response.get("ok")) {
            let error = response.get("error").filter(|error| error.is_object());
            let code = error
                .and_then(|error| error.get("code"))
                .filter(|code| truthy(Some(code)))
                .map(js_string)
                .unwrap_or_else(|| "KEY_SERVICE_ERROR".to_owned());
            let message = error
                .and_then(|error| error.get("message"))
                .filter(|message| truthy(Some(message)))
                .map(js_string)
                .unwrap_or_else(|| "Envelope key-service operation failed.".to_owned());
            return Err(EnvelopeError(format!("{code}: {message}")));
        }
        match response {
            Value::Object(mut map) => match map.remove("result") {
                Some(result @ (Value::Object(_) | Value::Array(_))) => Ok(result),
                _ => Err(EnvelopeError::new(
                    "Envelope key-service result is invalid.",
                )),
            },
            _ => Err(EnvelopeError::new(
                "Envelope key-service result is invalid.",
            )),
        }
    }
}

fn context_value(context: &StorageOperationContext) -> EnvelopeResult<Value> {
    serde_json::to_value(context)
        .map_err(|_| EnvelopeError::new("Envelope key-service request is invalid."))
}

#[async_trait::async_trait]
impl EnvelopeKeyService for RootControlledEnvelopeKeyService {
    fn provider(&self) -> &str {
        ROOT_CONTROLLED_PROVIDER
    }

    async fn health(&self) -> KeyServiceHealth {
        match self.request("health", Map::new()).await {
            Ok(result)
                if result.get("provider").and_then(Value::as_str)
                    == Some(ROOT_CONTROLLED_PROVIDER)
                    && is_safe_integer(result.get("activeRevision")).is_some_and(|n| n >= 1.0) =>
            {
                KeyServiceHealth::Healthy
            }
            _ => KeyServiceHealth::Unavailable,
        }
    }

    async fn wrap_data_key(
        &self,
        data_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<WrappedDataKey> {
        self.wrap_data_key_json(data_key, &context_value(context)?)
            .await
    }

    async fn unwrap_data_key(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        self.unwrap_data_key_json(key_reference, wrapped_key, &context_value(context)?)
            .await
    }

    async fn wrap_data_key_json(
        &self,
        data_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<WrappedDataKey> {
        if data_key.len() != 32 {
            return Err(EnvelopeError::new(
                "Envelope data key must be exactly 32 bytes.",
            ));
        }
        let mut payload = Map::new();
        payload.insert("dataKeyBase64".into(), Value::from(BASE64.encode(data_key)));
        payload.insert("context".into(), context.clone());
        let result = self.request("wrap", payload).await?;
        let (Some(key_reference), Some(wrapped_key_base64)) = (
            result.get("keyReference").and_then(Value::as_str),
            result.get("wrappedKeyBase64").and_then(Value::as_str),
        ) else {
            return Err(EnvelopeError::new(
                "Envelope key-service wrap result is invalid.",
            ));
        };
        let wrapped_key = canonical_base64(wrapped_key_base64, 60)
            .ok_or_else(|| EnvelopeError::new("Envelope key-service wrapped key is invalid."))?;
        Ok(WrappedDataKey {
            key_reference: key_reference.to_owned(),
            wrapped_key: wrapped_key.to_vec(),
        })
    }

    async fn unwrap_data_key_json(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        let mut payload = Map::new();
        payload.insert("keyReference".into(), Value::from(key_reference));
        payload.insert(
            "wrappedKeyBase64".into(),
            Value::from(BASE64.encode(wrapped_key)),
        );
        payload.insert("context".into(), context.clone());
        let mut result = self.request("unwrap", payload).await?;
        let data_key = match result.get_mut("dataKeyBase64") {
            Some(Value::String(encoded)) => {
                let encoded = Zeroizing::new(std::mem::take(encoded));
                canonical_base64(&encoded, 32).ok_or_else(|| {
                    EnvelopeError::new("Envelope key-service data key is invalid.")
                })?
            }
            _ => {
                return Err(EnvelopeError::new(
                    "Envelope key-service unwrap result is invalid.",
                ));
            }
        };
        Ok(data_key)
    }
}

/// The context handed to the key service: a typed `StorageOperationContext`
/// or the JSON object exactly as the caller holds it (a persisted
/// `keyContext` included).
#[derive(Clone, Copy)]
enum KeyContext<'a> {
    Typed(&'a StorageOperationContext),
    Json(&'a Value),
}

impl KeyContext<'_> {
    async fn wrap(
        self,
        service: &dyn EnvelopeKeyService,
        data_key: &[u8],
    ) -> EnvelopeResult<WrappedDataKey> {
        match self {
            Self::Typed(context) => service.wrap_data_key(data_key, context).await,
            Self::Json(context) => service.wrap_data_key_json(data_key, context).await,
        }
    }

    async fn unwrap(
        self,
        service: &dyn EnvelopeKeyService,
        key_reference: &str,
        wrapped_key: &[u8],
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        match self {
            Self::Typed(context) => {
                service
                    .unwrap_data_key(key_reference, wrapped_key, context)
                    .await
            }
            Self::Json(context) => {
                service
                    .unwrap_data_key_json(key_reference, wrapped_key, context)
                    .await
            }
        }
    }
}

/// `encryptObjectBytes`. Without a key service the `unconfigured` provider is
/// used, so sensitive bytes are refused.
pub async fn encrypt_object_bytes(
    bytes: &[u8],
    sensitive: bool,
    context: &StorageOperationContext,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<EncryptedObjectBytes> {
    encrypt(bytes, sensitive, KeyContext::Typed(context), key_service).await
}

/// [`encrypt_object_bytes`] with the context forwarded to the key service
/// unchanged ([`EnvelopeKeyService::wrap_data_key_json`]).
pub async fn encrypt_object_bytes_json(
    bytes: &[u8],
    sensitive: bool,
    context: &Value,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<EncryptedObjectBytes> {
    encrypt(bytes, sensitive, KeyContext::Json(context), key_service).await
}

async fn encrypt(
    bytes: &[u8],
    sensitive: bool,
    context: KeyContext<'_>,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<EncryptedObjectBytes> {
    let plaintext_sha256 = sha256_hex(bytes);
    if !sensitive {
        return Ok(EncryptedObjectBytes {
            ciphertext_sha256: plaintext_sha256.clone(),
            plaintext_sha256,
            stored_bytes: bytes.to_vec(),
            encryption_mode: EncryptionMode::None,
            metadata: None,
            wrapped_key_base64: None,
        });
    }
    let key_service = key_service.unwrap_or(&UnavailableEnvelopeKeyService);
    if key_service.health().await != KeyServiceHealth::Healthy {
        return Err(EnvelopeError::new(UNAVAILABLE));
    }
    let data_key = Zeroizing::new(random_bytes::<32>());
    let iv = random_bytes::<12>();
    let (stored_bytes, tag) = gcm_seal(&*data_key, &iv, bytes)?;
    let wrapped = context.wrap(key_service, &*data_key).await?;
    let metadata = EnvelopeEncryptionMetadata {
        algorithm: "AES-256-GCM".to_owned(),
        version: 1,
        key_reference: wrapped.key_reference,
        iv_base64: BASE64.encode(iv),
        auth_tag_base64: BASE64.encode(tag),
    };
    Ok(EncryptedObjectBytes {
        plaintext_sha256,
        ciphertext_sha256: sha256_hex(&stored_bytes),
        stored_bytes,
        encryption_mode: EncryptionMode::Envelope,
        metadata: Some(metadata),
        wrapped_key_base64: Some(BASE64.encode(&wrapped.wrapped_key)),
    })
}

/// `decryptObjectBytes`.
pub async fn decrypt_object_bytes(
    stored_bytes: &[u8],
    expected_plaintext_sha256: &str,
    metadata: Option<&EnvelopeEncryptionMetadata>,
    wrapped_key_base64: Option<&str>,
    context: &StorageOperationContext,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<Vec<u8>> {
    decrypt(
        stored_bytes,
        expected_plaintext_sha256,
        metadata,
        wrapped_key_base64,
        KeyContext::Typed(context),
        key_service,
    )
    .await
}

/// [`decrypt_object_bytes`] with the context forwarded to the key service
/// unchanged ([`EnvelopeKeyService::unwrap_data_key_json`]).
pub async fn decrypt_object_bytes_json(
    stored_bytes: &[u8],
    expected_plaintext_sha256: &str,
    metadata: Option<&EnvelopeEncryptionMetadata>,
    wrapped_key_base64: Option<&str>,
    context: &Value,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<Vec<u8>> {
    decrypt(
        stored_bytes,
        expected_plaintext_sha256,
        metadata,
        wrapped_key_base64,
        KeyContext::Json(context),
        key_service,
    )
    .await
}

async fn decrypt(
    stored_bytes: &[u8],
    expected_plaintext_sha256: &str,
    metadata: Option<&EnvelopeEncryptionMetadata>,
    wrapped_key_base64: Option<&str>,
    context: KeyContext<'_>,
    key_service: Option<&dyn EnvelopeKeyService>,
) -> EnvelopeResult<Vec<u8>> {
    let Some(metadata) = metadata else {
        if sha256_hex(stored_bytes) != expected_plaintext_sha256 {
            return Err(EnvelopeError::new(
                "Stored plaintext checksum verification failed.",
            ));
        }
        return Ok(stored_bytes.to_vec());
    };
    let key_service = key_service.unwrap_or(&UnavailableEnvelopeKeyService);
    let wrapped_key_base64 = wrapped_key_base64.filter(|value| !value.is_empty());
    let Some(wrapped_key_base64) = wrapped_key_base64 else {
        return Err(EnvelopeError::new(UNAVAILABLE));
    };
    if key_service.health().await != KeyServiceHealth::Healthy {
        return Err(EnvelopeError::new(UNAVAILABLE));
    }
    let wrapped_key = Zeroizing::new(node_base64_decode(wrapped_key_base64));
    let data_key = context
        .unwrap(key_service, &metadata.key_reference, &wrapped_key)
        .await?;
    let plaintext = gcm_open(
        &data_key,
        &node_base64_decode(&metadata.iv_base64),
        &node_base64_decode(&metadata.auth_tag_base64),
        stored_bytes,
    )?;
    if sha256_hex(&plaintext) != expected_plaintext_sha256 {
        return Err(EnvelopeError::new(
            "Decrypted object checksum verification failed.",
        ));
    }
    Ok(plaintext)
}

/// `Number(value)` for a decimal, hexadecimal, octal or binary string literal.
fn js_number(value: &str) -> Option<f64> {
    let text = value.trim_matches(is_js_whitespace);
    if text.is_empty() {
        return Some(0.0);
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            return Some(digits.chars().fold(0f64, |acc, c| {
                acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
            }));
        }
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return Some(if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    // StrUnsignedDecimalLiteral: digits [. digits] [e[+-]digits] | . digits [...]
    let bytes = unsigned.as_bytes();
    let mut index = 0;
    let integer_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let mut has_digits = index > integer_start;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let fraction_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        has_digits |= index > fraction_start;
    }
    if !has_digits {
        return None;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let exponent_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == exponent_start {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    text.parse::<f64>().ok()
}

/// `parseTimeout` of `envelope-key-service-config.ts`.
fn parse_config_timeout(value: Option<&str>) -> EnvelopeResult<u64> {
    let Some(value) = value.filter(|value| !js_trim(value).is_empty()) else {
        return Ok(DEFAULT_TIMEOUT_MS);
    };
    match js_number(value) {
        Some(n)
            if n.is_finite()
                && n.fract() == 0.0
                && n.abs() <= 9_007_199_254_740_991.0
                && (100.0..=10_000.0).contains(&n) =>
        {
            Ok(n as u64)
        }
        _ => Err(EnvelopeError::new(
            "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS must be between 100 and 10000.",
        )),
    }
}

/// `createEnvelopeKeyService(environment)` over any variable lookup.
pub fn envelope_from_environment<F>(env: F) -> EnvelopeResult<SharedEnvelopeKeyService>
where
    F: Fn(&str) -> Option<String>,
{
    let provider = env("WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unconfigured".to_owned());
    let provider = js_trim(&provider);
    if provider == "unconfigured" {
        return Ok(Arc::new(UnavailableEnvelopeKeyService));
    }
    if provider != "root_controlled" {
        return Err(EnvelopeError::new(
            "WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER must be unconfigured or root_controlled.",
        ));
    }
    let socket_path = env("WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET").unwrap_or_default();
    let socket_path = js_trim(&socket_path);
    if socket_path.is_empty() {
        return Err(EnvelopeError::new(
            "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET is required.",
        ));
    }
    let allow_unsafe_test_pipe =
        env("WELLFRIEND_ENVELOPE_KEY_SERVICE_ALLOW_UNSAFE_TEST_PIPE").as_deref() == Some("true");
    let timeout_ms =
        parse_config_timeout(env("WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS").as_deref())?;
    Ok(Arc::new(RootControlledEnvelopeKeyService::new(
        RootControlledEnvelopeKeyServiceOptions {
            socket_path: socket_path.to_owned(),
            timeout_ms: Some(timeout_ms),
            allow_unsafe_test_pipe,
        },
    )?))
}

/// `createEnvelopeKeyService(process.env)`.
pub fn envelope_from_env() -> EnvelopeResult<SharedEnvelopeKeyService> {
    envelope_from_environment(|name| {
        std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_base64_is_lenient_like_buffer_from() {
        // Expected values from Node 22 `Buffer.from(value, "base64")`.
        let cases = [
            ("QQ==", "41"),
            ("QQ", "41"),
            ("QUJ", "4142"),
            ("Q", ""),
            ("QQ==QQ==", "41"),
            ("QUJD QUJD", "414243414243"),
            ("Q!U@J#D", "414243"),
            ("-_-_", "fbffbf"),
            ("QU=JD", "41"),
            ("=QUJD", ""),
            ("QUI=QQ", "4142"),
            ("\u{e9}QUJD", "414243"),
        ];
        for (input, expected) in cases {
            assert_eq!(hex::encode(node_base64_decode(input)), expected, "{input}");
        }
    }

    #[test]
    fn js_number_parses_like_number() {
        assert_eq!(js_number(" 1000 "), Some(1000.0));
        assert_eq!(js_number("1e3"), Some(1000.0));
        assert_eq!(js_number("0x3E8"), Some(1000.0));
        assert_eq!(js_number("1000.0"), Some(1000.0));
        assert_eq!(js_number("+1000"), Some(1000.0));
        assert_eq!(js_number(".5"), Some(0.5));
        assert_eq!(js_number("5."), Some(5.0));
        assert_eq!(js_number("-0x10"), None);
        assert_eq!(js_number("1000ms"), None);
        assert_eq!(js_number("inf"), None);
        assert_eq!(js_number("NaN"), None);
        assert_eq!(js_number("Infinity"), Some(f64::INFINITY));
    }

    #[test]
    fn config_timeout_rules() {
        assert_eq!(parse_config_timeout(None).unwrap(), 2_000);
        assert_eq!(parse_config_timeout(Some("  ")).unwrap(), 2_000);
        assert_eq!(parse_config_timeout(Some("1e3")).unwrap(), 1_000);
        for bad in ["99", "10001", "150.5", "abc", "Infinity"] {
            assert_eq!(
                parse_config_timeout(Some(bad)).unwrap_err().0,
                "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS must be between 100 and 10000."
            );
        }
    }

    #[test]
    fn test_references_follow_the_typescript_pattern() {
        assert_eq!(
            parse_test_reference("test-root-key:r12:aXY=:dGFn"),
            Some(("12", "aXY=", "dGFn"))
        );
        for bad in [
            "test-root-key:r:a:b",
            "test-root-key:rx:a:b",
            "test-root-key:r1:a",
            "test-root-key:r1:a:b:c",
            "test-root-key:r1::b",
            "root-controlled:r1:ab",
        ] {
            assert_eq!(parse_test_reference(bad), None, "{bad}");
        }
    }

    #[test]
    fn js_values_stringify_like_template_literals() {
        assert_eq!(js_string(&serde_json::json!("X")), "X");
        assert_eq!(js_string(&serde_json::json!(5)), "5");
        assert_eq!(js_string(&serde_json::json!(1.5)), "1.5");
        assert_eq!(js_string(&serde_json::json!(true)), "true");
        assert_eq!(js_string(&serde_json::json!([1, null, "a"])), "1,,a");
        assert_eq!(js_string(&serde_json::json!({"a": 1})), "[object Object]");
        assert!(truthy(Some(&serde_json::json!(1))));
        assert!(!truthy(Some(&serde_json::json!(0))));
        assert!(!truthy(Some(&serde_json::json!(""))));
        assert!(truthy(Some(&serde_json::json!([]))));
    }
}
