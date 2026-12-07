//! Request processing: health, wrap and unwrap.

use std::path::{Path, PathBuf};

use aes_gcm::aead::AeadInPlace;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::{Aes256Gcm, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::custody::{self, CustodyError};
use crate::json::{self, Value};

/// Largest request frame, newline included.
pub const MAX_REQUEST_BYTES: usize = 32 * 1024;
/// `Number.MAX_SAFE_INTEGER`: the largest revision a reference may name.
const MAX_REVISION: u64 = 9_007_199_254_740_991;
pub const PROVIDER: &str = "root-controlled-unix-v1";
const REFERENCE_PREFIX: &str = "root-controlled:r";
/// Every failure carries this message: never a path, key material or a
/// cryptographic library diagnostic.
pub const FAILURE_MESSAGE: &str = "Envelope key-service operation could not be completed.";

/// Fills the buffer with random bytes; `false` when the source failed.
pub type Random = fn(&mut [u8]) -> bool;

fn os_random(buffer: &mut [u8]) -> bool {
    getrandom::getrandom(buffer).is_ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError {
    pub code: &'static str,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code)
    }
}

impl std::error::Error for ServiceError {}

pub fn failure(code: &'static str) -> ServiceError {
    ServiceError { code }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub key_directory: PathBuf,
    pub unsafe_test_mode: bool,
    /// `WF_KEY_SERVICE_ENV`; unsafe test mode requires `test`.
    pub environment: String,
}

pub struct Service {
    options: Options,
    random: Random,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorBody {
    pub code: &'static str,
}

/// One protocol response. `result` is a list of string or integer fields in
/// the order the Node service wrote them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub id: Option<Vec<u16>>,
    pub result: Option<Vec<(&'static str, ResultValue)>>,
    pub error: Option<ErrorBody>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultValue {
    Text(String),
    Integer(u64),
}

impl Drop for ResultValue {
    fn drop(&mut self) {
        // A result may carry an unwrapped data key.
        if let ResultValue::Text(text) = self {
            text.zeroize();
        }
    }
}

impl Response {
    fn failed(id: Option<Vec<u16>>, code: &'static str) -> Self {
        Response {
            id,
            result: None,
            error: Some(ErrorBody { code }),
        }
    }

    pub fn ok(&self) -> bool {
        self.result.is_some()
    }

    pub fn code(&self) -> Option<&'static str> {
        self.error.as_ref().map(|error| error.code)
    }

    pub fn text(&self, field: &str) -> Option<&str> {
        self.result
            .as_ref()?
            .iter()
            .find_map(|(name, value)| match value {
                ResultValue::Text(text) if *name == field => Some(text.as_str()),
                _ => None,
            })
    }

    pub fn integer(&self, field: &str) -> Option<u64> {
        self.result
            .as_ref()?
            .iter()
            .find_map(|(name, value)| match value {
                ResultValue::Integer(number) if *name == field => Some(*number),
                _ => None,
            })
    }

    /// The JSON line written to the client, without the newline.
    pub fn to_json(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(160));
        out.extend_from_slice(b"{\"version\":1,\"id\":");
        match &self.id {
            Some(id) => json::write_string(&mut out, id),
            None => out.extend_from_slice(b"null"),
        }
        if let Some(result) = &self.result {
            out.extend_from_slice(b",\"ok\":true,\"result\":{");
            for (position, (name, value)) in result.iter().enumerate() {
                if position > 0 {
                    out.push(b',');
                }
                let name: Vec<u16> = name.encode_utf16().collect();
                json::write_string(&mut out, &name);
                out.push(b':');
                match value {
                    ResultValue::Text(text) => {
                        let units: Zeroizing<Vec<u16>> =
                            Zeroizing::new(text.encode_utf16().collect());
                        json::write_string(&mut out, &units);
                    }
                    ResultValue::Integer(number) => {
                        out.extend_from_slice(number.to_string().as_bytes())
                    }
                }
            }
            out.extend_from_slice(b"}}");
        } else {
            let code = self.code().unwrap_or("KEY_SERVICE_ERROR");
            out.extend_from_slice(b",\"ok\":false,\"error\":{\"code\":");
            let code: Vec<u16> = code.encode_utf16().collect();
            json::write_string(&mut out, &code);
            out.extend_from_slice(b",\"message\":");
            let message: Vec<u16> = FAILURE_MESSAGE.encode_utf16().collect();
            json::write_string(&mut out, &message);
            out.extend_from_slice(b"}}");
        }
        out
    }
}

/// A frame that could not be read completely gets this response.
pub fn invalid_request() -> Response {
    Response::failed(None, "REQUEST_INVALID")
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
    out
}

/// Strict base64 of exactly `size` bytes: canonical padding and the
/// decode-then-re-encode check of the Node service.
fn parse_base64(
    value: Option<&Value>,
    size: usize,
    code: &'static str,
) -> Result<Zeroizing<Vec<u8>>, ServiceError> {
    let text = value
        .and_then(Value::as_text)
        .map(Zeroizing::new)
        .ok_or(failure(code))?;
    if text.len() > 128 {
        return Err(failure(code));
    }
    let decoded = Zeroizing::new(BASE64.decode(text.as_bytes()).map_err(|_| failure(code))?);
    if decoded.len() != size || *Zeroizing::new(BASE64.encode(&*decoded)) != *text {
        return Err(failure(code));
    }
    Ok(decoded)
}

/// Canonical decimal: digits only, no leading zero, 1..=MAX_SAFE_INTEGER.
fn parse_revision(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) || text.starts_with('0') {
        return None;
    }
    let value: u64 = text.parse().ok()?;
    (1..=MAX_REVISION).contains(&value).then_some(value)
}

impl Service {
    /// Validates the options and reads the active revision once.
    pub fn new(options: Options) -> Result<Self, ServiceError> {
        Self::with_random(options, os_random)
    }

    /// As [`Service::new`] with an explicit random source (known-answer tests).
    pub fn with_random(options: Options, random: Random) -> Result<Self, ServiceError> {
        if !options.key_directory.is_absolute() {
            return Err(failure("KEY_DIRECTORY_INVALID"));
        }
        if options.unsafe_test_mode && options.environment != "test" {
            return Err(failure("TEST_MODE_PROHIBITED"));
        }
        let service = Service { options, random };
        service.revision()?;
        Ok(service)
    }

    pub fn key_directory(&self) -> &Path {
        &self.options.key_directory
    }

    fn read_custody_file(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, ServiceError> {
        custody::read_file(
            &self.options.key_directory,
            name,
            self.options.unsafe_test_mode,
        )
        .map_err(|error| match error {
            CustodyError::Invalid => failure("KEY_CUSTODY_INVALID"),
            CustodyError::Unreadable => failure("KEY_SERVICE_ERROR"),
        })
    }

    /// The active revision, read again on every request (rotation).
    pub fn revision(&self) -> Result<u64, ServiceError> {
        let raw = self.read_custody_file("current")?;
        std::str::from_utf8(&raw)
            .ok()
            .and_then(|text| parse_revision(text.trim()))
            .ok_or(failure("KEY_REVISION_INVALID"))
    }

    fn root_key(&self, revision: u64) -> Result<Zeroizing<Vec<u8>>, ServiceError> {
        if !(1..=MAX_REVISION).contains(&revision) {
            return Err(failure("KEY_REVISION_INVALID"));
        }
        let raw = self.read_custody_file(&format!("r{revision}.key"))?;
        let text = std::str::from_utf8(&raw).map_err(|_| failure("KEY_SERVICE_ERROR"))?;
        let value = Value::String(text.trim().encode_utf16().collect());
        let key = parse_base64(Some(&value), 32, "KEY_SERVICE_ERROR");
        if let Value::String(mut units) = value {
            units.zeroize();
        }
        key
    }

    /// Processes one request frame (the newline may still be attached).
    pub fn process(&self, raw: &[u8]) -> Response {
        if raw.len() > MAX_REQUEST_BYTES {
            return invalid_request();
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            return invalid_request();
        };
        let Ok(request) = json::parse(text) else {
            return invalid_request();
        };
        if !matches!(request, Value::Object(_)) {
            return invalid_request();
        }
        let id = request
            .get("id")
            .and_then(Value::as_units)
            .map(<[u16]>::to_vec);
        let id_valid = id.as_ref().is_some_and(|id| id.len() <= 128);
        let version_valid = matches!(
            request.get("version"),
            Some(Value::Number(literal)) if json::number_value(literal) == Some(1.0)
        );
        if !id_valid || !version_valid {
            return Response::failed(id, "REQUEST_INVALID");
        }
        let operation = request.get("operation").and_then(Value::as_text);
        let result = match operation.as_deref() {
            Some("health") => self.revision().map(|revision| {
                vec![
                    ("provider", ResultValue::Text(PROVIDER.to_owned())),
                    ("activeRevision", ResultValue::Integer(revision)),
                ]
            }),
            Some("wrap") => self.wrap(&request),
            Some("unwrap") => self.unwrap(&request),
            _ => Err(failure("OPERATION_UNSUPPORTED")),
        };
        match result {
            Ok(result) => Response {
                id,
                result: Some(result),
                error: None,
            },
            Err(error) => Response::failed(id, error.code),
        }
    }

    fn wrap(&self, request: &Value) -> Result<Vec<(&'static str, ResultValue)>, ServiceError> {
        let revision = self.revision()?;
        let root = self.root_key(revision)?;
        let data_key = parse_base64(request.get("dataKeyBase64"), 32, "DATA_KEY_INVALID")?;
        let context = request
            .get("context")
            .ok_or(json::Invalid)
            .and_then(json::canonical_context)
            .map(Zeroizing::new)
            .map_err(|_| failure("KEY_CONTEXT_INVALID"))?;
        let digest = Zeroizing::new(Sha256::digest(&*context).to_vec());
        let cipher = Aes256Gcm::new_from_slice(&root).map_err(|_| failure("KEY_SERVICE_ERROR"))?;
        let mut iv = Zeroizing::new([0u8; 12]);
        if !(self.random)(&mut *iv) {
            return Err(failure("KEY_SERVICE_ERROR"));
        }
        let mut ciphertext = Zeroizing::new(data_key.to_vec());
        let tag = cipher
            .encrypt_in_place_detached(GenericArray::from_slice(&*iv), &digest, &mut ciphertext)
            .map_err(|_| failure("KEY_SERVICE_ERROR"))?;
        // Persisted layout: IV || tag || ciphertext.
        let mut wrapped = Zeroizing::new(Vec::with_capacity(60));
        wrapped.extend_from_slice(&*iv);
        wrapped.extend_from_slice(&tag);
        wrapped.extend_from_slice(&ciphertext);
        Ok(vec![
            (
                "keyReference",
                ResultValue::Text(format!("{REFERENCE_PREFIX}{revision}:{}", hex(&digest))),
            ),
            (
                "wrappedKeyBase64",
                ResultValue::Text(BASE64.encode(&*wrapped)),
            ),
        ])
    }

    fn unwrap(&self, request: &Value) -> Result<Vec<(&'static str, ResultValue)>, ServiceError> {
        let reference = request
            .get("keyReference")
            .and_then(Value::as_text)
            .filter(|reference| reference.len() <= 128)
            .ok_or(failure("KEY_REFERENCE_INVALID"))?;
        // ^root-controlled:r([1-9][0-9]*):([a-f0-9]{64})$
        let (revision_text, expected_hex) = reference
            .strip_prefix(REFERENCE_PREFIX)
            .and_then(|rest| rest.split_once(':'))
            .filter(|(revision, digest)| {
                !revision.is_empty()
                    && revision.bytes().all(|b| b.is_ascii_digit())
                    && !revision.starts_with('0')
                    && digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .ok_or(failure("KEY_REFERENCE_INVALID"))?;
        let revision = revision_text
            .parse::<u64>()
            .ok()
            .filter(|revision| *revision <= MAX_REVISION)
            .ok_or(failure("KEY_REVISION_INVALID"))?;
        let context = request
            .get("context")
            .ok_or(json::Invalid)
            .and_then(json::canonical_context)
            .map(Zeroizing::new)
            .map_err(|_| failure("KEY_CONTEXT_INVALID"))?;
        let digest = Zeroizing::new(Sha256::digest(&*context).to_vec());
        let actual_hex = Zeroizing::new(hex(&digest));
        if !constant_time_equal(actual_hex.as_bytes(), expected_hex.as_bytes()) {
            return Err(failure("KEY_CONTEXT_MISMATCH"));
        }
        let root = self.root_key(revision)?;
        let wrapped = parse_base64(request.get("wrappedKeyBase64"), 60, "WRAPPED_KEY_INVALID")?;
        let cipher = Aes256Gcm::new_from_slice(&root).map_err(|_| failure("KEY_SERVICE_ERROR"))?;
        let mut key = Zeroizing::new(wrapped[28..].to_vec());
        cipher
            .decrypt_in_place_detached(
                GenericArray::from_slice(&wrapped[..12]),
                &digest,
                &mut key,
                GenericArray::from_slice(&wrapped[12..28]),
            )
            .map_err(|_| failure("UNWRAP_FAILED"))?;
        if key.len() != 32 {
            return Err(failure("UNWRAP_FAILED"));
        }
        Ok(vec![(
            "dataKeyBase64",
            ResultValue::Text(BASE64.encode(&*key)),
        )])
    }
}

fn constant_time_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
