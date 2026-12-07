//! Port of `src/backend/integrations/storage/bunny-s3.ts`: the Bunny and
//! private S3-compatible (MinIO) adapter over the official `aws-sdk-s3` crate.
//!
//! Like TypeScript it holds two clients: writes (`PutObject`, `DeleteObject`,
//! multipart, presigned PUT) use the write credential and reads (`GetObject`,
//! `HeadObject`, `ListObjectsV2`, presigned GET) the read-only credential.
//!
//! Presigned URLs are produced by [`presign_url`], a direct SigV4 query
//! signer that reproduces `@aws-sdk/s3-request-presigner` byte for byte: it
//! hoists every `x-amz-*` header (`x-amz-checksum-mode`,
//! `x-amz-checksum-sha256`, `x-amz-content-sha256`) into the query, signs only
//! `host`, leaves `content-type` unsigned and sorts the query. The Rust SDK
//! presigner keeps `x-amz-checksum-sha256` as a signed header instead, which
//! would change the URL contract for browser uploads.

use std::fmt;
use std::time::SystemTime;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::NaiveDateTime;
use hmac::{Hmac, Mac};
use md5::Md5;
use sha2::{Digest, Sha256};

use super::config::{ObjectStorageConfig, ObjectStorageConfigError, ObjectStorageProvider};
use super::{
    Inventory, MultipartPart, MultipartUpload, ObjectMetadata, ObjectStorage, Provider, PutObject,
    StorageError, StorageResult, StoredObject, validate_part_number, validate_relative_key,
};

const SHA256_METADATA_KEY: &str = "wellfriend-sha256";

pub(crate) use crate::canonical_evidence::sha256_hex;

fn sha256_base64(body: &[u8]) -> String {
    BASE64.encode(Sha256::digest(body))
}

fn content_md5(body: &[u8]) -> String {
    BASE64.encode(Md5::digest(body))
}

/// `stripEtag`: one leading and one trailing quote removed; empty is `None`.
pub fn strip_etag(etag: Option<&str>) -> Option<String> {
    let etag = etag?;
    let etag = etag.strip_prefix('"').unwrap_or(etag);
    let etag = etag.strip_suffix('"').unwrap_or(etag);
    (!etag.is_empty()).then(|| etag.to_owned())
}

/// `validateSha256Base64`: `^[A-Za-z0-9+/]{43}=$`.
pub fn validate_sha256_base64(value: &str) -> StorageResult<()> {
    let bytes = value.as_bytes();
    let valid = bytes.len() == 44
        && bytes[43] == b'='
        && bytes[..43]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/');
    if valid {
        Ok(())
    } else {
        Err(StorageError::Invalid(
            "Presigned upload requires a base64 SHA-256 checksum.",
        ))
    }
}

fn validate_ttl(value: Option<u32>, fallback: u32) -> StorageResult<u32> {
    let ttl = value.unwrap_or(fallback);
    if (1..=900).contains(&ttl) {
        Ok(ttl)
    } else {
        Err(StorageError::Invalid(
            "Presigned URL TTL must be between 1 and 900 seconds.",
        ))
    }
}

/// `limit ?? 1_000` within 1..=10000.
pub(crate) fn validate_inventory_limit(limit: Option<u32>) -> StorageResult<u32> {
    let limit = limit.unwrap_or(1_000);
    if (1..=10_000).contains(&limit) {
        Ok(limit)
    } else {
        Err(StorageError::Invalid(
            "Object storage inventory limit must be between 1 and 10000.",
        ))
    }
}

/// The completion part rules shared by both adapters: at least one part,
/// valid part numbers, no duplicates.
pub(crate) fn validate_completion_parts(parts: &[MultipartPart]) -> StorageResult<()> {
    if parts.is_empty() {
        return Err(StorageError::Invalid(
            "Multipart completion requires at least one part.",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for part in parts {
        validate_part_number(part.part_number)?;
        if !seen.insert(part.part_number) {
            return Err(StorageError::Invalid(
                "Multipart completion contains a duplicate part number.",
            ));
        }
    }
    Ok(())
}

pub(crate) fn to_naive(value: Option<&DateTime>) -> Option<NaiveDateTime> {
    // A JavaScript `Date` carries millisecond precision.
    let millis = value?.to_millis().ok()?;
    chrono::DateTime::from_timestamp_millis(millis).map(|value| value.naive_utc())
}

fn unavailable<E, R>(error: SdkError<E, R>) -> StorageError
where
    E: std::error::Error + 'static,
    R: fmt::Debug,
{
    StorageError::Unavailable(DisplayErrorContext(&error).to_string())
}

/// `isMissingObject`.
fn is_missing_object<E>(error: &SdkError<E, HttpResponse>) -> bool
where
    E: ProvideErrorMetadata,
{
    matches!(error.code(), Some("NotFound" | "NoSuchKey"))
        || error
            .raw_response()
            .map(|response| response.status().as_u16())
            == Some(404)
}

#[derive(Clone)]
struct SigningCredential {
    access_key_id: String,
    secret_access_key: String,
}

/// The values a presigned URL depends on, separated from the SDK clients so
/// the signer is a pure function.
#[derive(Clone)]
pub struct PresignTarget {
    /// `scheme://host[:port]` of the configured endpoint.
    origin: String,
    host: String,
    /// The endpoint path without its trailing slash.
    base_path: String,
    region: String,
    bucket: String,
}

impl PresignTarget {
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
    ) -> Result<Self, ObjectStorageConfigError> {
        let url = url::Url::parse(endpoint)
            .map_err(|_| ObjectStorageConfigError("Invalid URL".to_owned()))?;
        let hostname = url.host_str().unwrap_or_default().to_owned();
        let host = match url.port() {
            Some(port) => format!("{hostname}:{port}"),
            None => hostname,
        };
        Ok(Self {
            origin: format!("{}://{host}", url.scheme()),
            host,
            base_path: url.path().trim_end_matches('/').to_owned(),
            region: region.to_owned(),
            bucket: bucket.to_owned(),
        })
    }
}

/// `@smithy/util-uri-escape` `escapeUri`: everything but RFC 3986 unreserved
/// characters is percent-encoded (upper-case hex).
pub fn escape_uri(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The presigned operation, with its operation-specific hoisted headers.
pub enum PresignOperation<'a> {
    GetObject,
    PutObject { sha256_base64: &'a str },
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn format_amz_date(time: SystemTime) -> (String, String) {
    let at: chrono::DateTime<chrono::Utc> = time.into();
    (
        at.format("%Y%m%dT%H%M%SZ").to_string(),
        at.format("%Y%m%d").to_string(),
    )
}

/// SigV4 query presigning identical to `getSignedUrl(client, command, {
/// expiresIn })` for a path-style, custom-endpoint S3 client.
pub fn presign_url(
    target: &PresignTarget,
    access_key_id: &str,
    secret_access_key: &str,
    provider_key: &str,
    operation: PresignOperation<'_>,
    expires_in: u32,
    now: SystemTime,
) -> String {
    let (amz_date, date) = format_amz_date(now);
    let scope = format!("{date}/{}/s3/aws4_request", target.region);
    let key_path = provider_key
        .split('/')
        .map(escape_uri)
        .collect::<Vec<_>>()
        .join("/");
    let path = format!(
        "{}/{}/{key_path}",
        target.base_path,
        escape_uri(&target.bucket)
    );
    let (method, mut query): (&str, Vec<(String, String)>) = match operation {
        PresignOperation::GetObject => (
            "GET",
            vec![
                ("x-amz-checksum-mode".into(), "ENABLED".into()),
                ("x-id".into(), "GetObject".into()),
            ],
        ),
        PresignOperation::PutObject { sha256_base64 } => (
            "PUT",
            vec![
                ("x-amz-checksum-sha256".into(), sha256_base64.to_owned()),
                ("x-id".into(), "PutObject".into()),
            ],
        ),
    };
    query.extend([
        ("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("X-Amz-Content-Sha256".into(), "UNSIGNED-PAYLOAD".into()),
        (
            "X-Amz-Credential".into(),
            format!("{access_key_id}/{scope}"),
        ),
        ("X-Amz-Date".into(), amz_date.clone()),
        ("X-Amz-Expires".into(), expires_in.to_string()),
        ("X-Amz-SignedHeaders".into(), "host".into()),
    ]);
    query.sort_by(|left, right| left.0.cmp(&right.0));
    let canonical_query = query
        .iter()
        .map(|(key, value)| format!("{}={}", escape_uri(key), escape_uri(value)))
        .collect::<Vec<_>>()
        .join("&");
    let canonical_request = format!(
        "{method}\n{path}\n{canonical_query}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
        target.host
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut signing_key = hmac(
        format!("AWS4{secret_access_key}").as_bytes(),
        date.as_bytes(),
    );
    for part in [target.region.as_str(), "s3", "aws4_request"] {
        signing_key = hmac(&signing_key, part.as_bytes());
    }
    let signature = hex::encode(hmac(&signing_key, string_to_sign.as_bytes()));
    query.push(("X-Amz-Signature".into(), signature));
    query.sort_by(|left, right| left.0.cmp(&right.0));
    let query = query
        .iter()
        .map(|(key, value)| format!("{}={}", escape_uri(key), escape_uri(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}{path}?{query}", target.origin)
}

fn client(endpoint: &str, region: &str, credential: &SigningCredential) -> Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .force_path_style(true)
        .credentials_provider(Credentials::new(
            credential.access_key_id.clone(),
            credential.secret_access_key.clone(),
            None,
            None,
            "wellfriend-object-storage",
        ))
        .build();
    Client::from_conf(config)
}

/// `S3ObjectStorage` (`BunnyS3ObjectStorage` / `S3CompatibleObjectStorage`).
pub struct S3ObjectStorage {
    provider: Provider,
    write_client: Client,
    read_client: Client,
    write_credential: SigningCredential,
    read_credential: SigningCredential,
    target: PresignTarget,
    bucket: String,
    prefix: String,
    presign_ttl_seconds: u32,
}

impl fmt::Debug for S3ObjectStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3ObjectStorage")
            .field("provider", &self.provider)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("presign_ttl_seconds", &self.presign_ttl_seconds)
            .finish_non_exhaustive()
    }
}

impl S3ObjectStorage {
    /// The adapter for `config.provider` (`bunny_s3` or `s3_compatible`).
    pub fn new(config: &ObjectStorageConfig) -> Result<Self, ObjectStorageConfigError> {
        let provider = match config.provider {
            ObjectStorageProvider::S3Compatible => Provider::S3Compatible,
            _ => Provider::BunnyS3,
        };
        Self::with_provider(config, provider)
    }

    /// `new BunnyS3ObjectStorage(config)`.
    pub fn bunny(config: &ObjectStorageConfig) -> Result<Self, ObjectStorageConfigError> {
        Self::with_provider(config, Provider::BunnyS3)
    }

    /// `new S3CompatibleObjectStorage(config)`.
    pub fn s3_compatible(config: &ObjectStorageConfig) -> Result<Self, ObjectStorageConfigError> {
        Self::with_provider(config, Provider::S3Compatible)
    }

    fn with_provider(
        config: &ObjectStorageConfig,
        provider: Provider,
    ) -> Result<Self, ObjectStorageConfigError> {
        let (Some(bucket), Some(secret_access_key)) =
            (config.bucket.as_ref(), config.secret_access_key.as_ref())
        else {
            return Err(Self::incomplete(provider));
        };
        if config.provider.canonical() != Some(provider) {
            return Err(Self::incomplete(provider));
        }
        let endpoint = config.endpoint.clone().unwrap_or_default();
        let region = config.region.clone().unwrap_or_default();
        let access_key_id = config.access_key_id.clone().unwrap_or_default();
        let write_credential = SigningCredential {
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
        };
        let read_credential = SigningCredential {
            access_key_id: config
                .read_only_access_key_id
                .clone()
                .unwrap_or(access_key_id),
            secret_access_key: config
                .read_only_secret_access_key
                .clone()
                .unwrap_or_else(|| secret_access_key.clone()),
        };
        Ok(Self {
            provider,
            write_client: client(&endpoint, &region, &write_credential),
            read_client: client(&endpoint, &region, &read_credential),
            target: PresignTarget::new(&endpoint, &region, bucket)?,
            write_credential,
            read_credential,
            bucket: bucket.clone(),
            prefix: config.prefix.clone(),
            presign_ttl_seconds: config.presign_ttl_seconds,
        })
    }

    fn incomplete(provider: Provider) -> ObjectStorageConfigError {
        ObjectStorageConfigError(format!(
            "{} object storage requires a complete S3-compatible configuration.",
            provider.as_str()
        ))
    }

    fn provider_key(&self, key: &str) -> StorageResult<String> {
        Ok(format!("{}/{}", self.prefix, validate_relative_key(key)?))
    }

    async fn head(&self, key: String) -> StorageResult<Option<ObjectMetadata>> {
        let result = self
            .read_client
            .head_object()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .send()
            .await;
        match result {
            Ok(head) => Ok(Some(ObjectMetadata {
                key,
                size: head.content_length().unwrap_or(0).max(0) as u64,
                content_type: head
                    .content_type()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned),
                etag: strip_etag(head.e_tag()),
                sha256: head
                    .metadata()
                    .and_then(|m| m.get(SHA256_METADATA_KEY))
                    .filter(|v| !v.is_empty())
                    .cloned(),
                last_modified: to_naive(head.last_modified()),
            })),
            Err(error) if is_missing_object(&error) => Ok(None),
            Err(error) => Err(unavailable(error)),
        }
    }

    /// `GetObject`; with `missing_is_none`, a missing object (`NoSuchKey`,
    /// 404) is `None`, otherwise it is the error it always was.
    async fn get(&self, key: &str, missing_is_none: bool) -> StorageResult<Option<StoredObject>> {
        let key = validate_relative_key(key)?;
        let result = match self
            .read_client
            .get_object()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .send()
            .await
        {
            Ok(result) => result,
            Err(error) if missing_is_none && is_missing_object(&error) => return Ok(None),
            Err(error) => return Err(unavailable(error)),
        };
        let size = result.content_length().unwrap_or(0).max(0) as u64;
        let content_type = result
            .content_type()
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let etag = strip_etag(result.e_tag());
        let recorded = result
            .metadata()
            .and_then(|m| m.get(SHA256_METADATA_KEY))
            .filter(|v| !v.is_empty())
            .cloned();
        let last_modified = to_naive(result.last_modified());
        let body = result
            .body
            .collect()
            .await
            .map_err(|error| StorageError::Unavailable(error.to_string()))?
            .into_bytes();
        let calculated = sha256_hex(&body);
        if recorded
            .as_ref()
            .is_some_and(|recorded| *recorded != calculated)
        {
            return Err(StorageError::Checksum);
        }
        Ok(Some(StoredObject {
            metadata: ObjectMetadata {
                key,
                size,
                content_type,
                etag,
                sha256: Some(recorded.unwrap_or(calculated)),
                last_modified,
            },
            body,
        }))
    }

    /// `length` bytes of one object from `start` (an HTTP range GET), for
    /// readers that stream an object too large to hold whole (QF-2461).
    pub async fn get_object_range(
        &self,
        key: &str,
        start: u64,
        length: u64,
    ) -> StorageResult<bytes::Bytes> {
        if length == 0 {
            return Ok(bytes::Bytes::new());
        }
        let key = validate_relative_key(key)?;
        let result = self
            .read_client
            .get_object()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .range(format!("bytes={start}-{}", start + length - 1))
            .send()
            .await
            .map_err(unavailable)?;
        let body = result
            .body
            .collect()
            .await
            .map_err(|error| StorageError::Unavailable(error.to_string()))?
            .into_bytes();
        if body.len() as u64 != length {
            return Err(StorageError::Unavailable(
                "object range read returned a different length".into(),
            ));
        }
        Ok(body)
    }

    async fn put(&self, input: PutObject) -> StorageResult<ObjectMetadata> {
        let key = validate_relative_key(&input.key)?;
        let sha256 = sha256_hex(&input.body);
        self.write_client
            .put_object()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .content_type(input.content_type)
            .set_cache_control(input.cache_control)
            .checksum_sha256(sha256_base64(&input.body))
            .metadata(SHA256_METADATA_KEY, &sha256)
            .body(ByteStream::from(input.body))
            .send()
            .await
            .map_err(unavailable)?;
        let Some(stored) = self.head(key).await? else {
            return Err(StorageError::Invalid(
                "Object storage write was not visible after upload.",
            ));
        };
        Ok(ObjectMetadata {
            sha256: Some(sha256),
            ..stored
        })
    }
}

#[async_trait::async_trait]
impl ObjectStorage for S3ObjectStorage {
    fn provider(&self) -> Provider {
        self.provider
    }

    fn presigned_urls(&self) -> bool {
        true
    }

    async fn put_object(&self, input: PutObject) -> StorageResult<ObjectMetadata> {
        self.put(input).await
    }

    async fn get_object(&self, key: &str) -> StorageResult<StoredObject> {
        // Unreachable: a missing object is the request's own error here.
        self.get(key, false)
            .await?
            .ok_or_else(|| StorageError::Unavailable("Object storage read found no object.".into()))
    }

    async fn get_object_optional(&self, key: &str) -> StorageResult<Option<StoredObject>> {
        self.get(key, true).await
    }

    async fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>> {
        self.head(validate_relative_key(key)?).await
    }

    async fn delete_object(&self, key: &str) -> StorageResult<()> {
        let key = validate_relative_key(key)?;
        self.write_client
            .delete_object()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .send()
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn copy_object(&self, source: &str, destination: &str) -> StorageResult<ObjectMetadata> {
        // Bunny COPY does not preserve Content-Type. A verified read/write keeps
        // the product metadata and checksum contract consistent across providers.
        let source = self.get_object(source).await?;
        self.put(PutObject {
            key: destination.to_owned(),
            body: source.body,
            content_type: source
                .metadata
                .content_type
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
            cache_control: None,
        })
        .await
    }

    async fn list_objects(
        &self,
        prefix: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        self.list_objects_after(prefix, None, limit).await
    }

    /// QF-4893 (WF-159): S3 lists in key byte order and starts after any key.
    async fn list_objects_after(
        &self,
        prefix: Option<&str>,
        start_after: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        let start_after = match start_after.filter(|key| !key.is_empty()) {
            Some(key) => Some(format!("{}/{}", self.prefix, validate_relative_key(key)?)),
            None => None,
        };
        let relative_prefix = match prefix.filter(|p| !p.is_empty()) {
            Some(prefix) => {
                let prefix = validate_relative_key(prefix)?;
                format!("{}/", prefix.strip_suffix('/').unwrap_or(&prefix))
            }
            None => String::new(),
        };
        let limit = validate_inventory_limit(limit)? as usize;
        let own_prefix = format!("{}/", self.prefix);
        let mut objects: Vec<ObjectMetadata> = Vec::new();
        let mut continuation_token: Option<String> = None;
        let mut truncated;
        loop {
            let result = self
                .read_client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(format!("{own_prefix}{relative_prefix}"))
                .set_continuation_token(continuation_token.take())
                .set_start_after(start_after.clone())
                .max_keys(1_000.min(limit - objects.len()) as i32)
                .send()
                .await
                .map_err(unavailable)?;
            for item in result.contents() {
                let Some(item_key) = item.key().filter(|k| k.starts_with(&own_prefix)) else {
                    continue;
                };
                objects.push(ObjectMetadata {
                    key: item_key[own_prefix.len()..].to_owned(),
                    size: item.size().unwrap_or(0).max(0) as u64,
                    content_type: None,
                    etag: strip_etag(item.e_tag()),
                    sha256: None,
                    last_modified: to_naive(item.last_modified()),
                });
                if objects.len() >= limit {
                    break;
                }
            }
            continuation_token = result.next_continuation_token().map(str::to_owned);
            truncated = result.is_truncated().unwrap_or(false) || continuation_token.is_some();
            if continuation_token.is_none() || objects.len() >= limit {
                break;
            }
        }
        let truncated = truncated || objects.len() >= limit;
        Ok(Inventory { objects, truncated })
    }

    async fn create_multipart_upload(
        &self,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StorageResult<MultipartUpload> {
        let key = validate_relative_key(key)?;
        let result = self
            .write_client
            .create_multipart_upload()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .content_type(content_type)
            .set_cache_control(cache_control.map(str::to_owned))
            .send()
            .await
            .map_err(unavailable)?;
        let Some(upload_id) = result.upload_id().filter(|id| !id.is_empty()) else {
            return Err(StorageError::Invalid(
                "Object storage did not return a multipart upload ID.",
            ));
        };
        Ok(MultipartUpload {
            key,
            upload_id: upload_id.to_owned(),
        })
    }

    async fn upload_part(
        &self,
        upload: &MultipartUpload,
        part_number: u32,
        body: bytes::Bytes,
    ) -> StorageResult<MultipartPart> {
        let key = validate_relative_key(&upload.key)?;
        validate_part_number(part_number)?;
        let result = self
            .write_client
            .upload_part()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .upload_id(&upload.upload_id)
            .part_number(part_number as i32)
            .content_md5(content_md5(&body))
            .body(ByteStream::from(body))
            .send()
            .await
            .map_err(unavailable)?;
        let Some(etag) = result.e_tag().filter(|etag| !etag.is_empty()) else {
            return Err(StorageError::Invalid(
                "Object storage did not return a multipart ETag.",
            ));
        };
        Ok(MultipartPart {
            part_number,
            etag: etag.to_owned(),
        })
    }

    async fn complete_multipart_upload(
        &self,
        upload: &MultipartUpload,
        parts: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata> {
        let key = validate_relative_key(&upload.key)?;
        validate_completion_parts(parts)?;
        let mut sorted = parts.to_vec();
        sorted.sort_by_key(|part| part.part_number);
        let completed = CompletedMultipartUpload::builder()
            .set_parts(Some(
                sorted
                    .into_iter()
                    .map(|part| {
                        CompletedPart::builder()
                            .e_tag(part.etag)
                            .part_number(part.part_number as i32)
                            .build()
                    })
                    .collect(),
            ))
            .build();
        self.write_client
            .complete_multipart_upload()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .upload_id(&upload.upload_id)
            .multipart_upload(completed)
            .send()
            .await
            .map_err(unavailable)?;
        self.head(key).await?.ok_or(StorageError::Invalid(
            "Completed multipart object is not available.",
        ))
    }

    async fn abort_multipart_upload(&self, upload: &MultipartUpload) -> StorageResult<()> {
        let key = validate_relative_key(&upload.key)?;
        self.write_client
            .abort_multipart_upload()
            .bucket(&self.bucket)
            .key(self.provider_key(&key)?)
            .upload_id(&upload.upload_id)
            .send()
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn presigned_download_url(
        &self,
        key: &str,
        ttl_seconds: Option<u32>,
    ) -> StorageResult<String> {
        let provider_key = self.provider_key(key)?;
        let ttl = validate_ttl(ttl_seconds, self.presign_ttl_seconds)?;
        Ok(presign_url(
            &self.target,
            &self.read_credential.access_key_id,
            &self.read_credential.secret_access_key,
            &provider_key,
            PresignOperation::GetObject,
            ttl,
            SystemTime::now(),
        ))
    }

    async fn presigned_upload_url(
        &self,
        key: &str,
        _content_type: &str,
        sha256_base64: &str,
        ttl_seconds: Option<u32>,
    ) -> StorageResult<String> {
        // `content-type` is an unsignable header for the presigner, so it never
        // reaches the URL; the uploader sends it as a header.
        let provider_key = self.provider_key(key)?;
        validate_sha256_base64(sha256_base64)?;
        let ttl = validate_ttl(ttl_seconds, self.presign_ttl_seconds)?;
        Ok(presign_url(
            &self.target,
            &self.write_credential.access_key_id,
            &self.write_credential.secret_access_key,
            &provider_key,
            PresignOperation::PutObject { sha256_base64 },
            ttl,
            SystemTime::now(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags_lose_one_pair_of_quotes() {
        assert_eq!(strip_etag(Some("\"abc\"")).as_deref(), Some("abc"));
        assert_eq!(strip_etag(Some("abc")).as_deref(), Some("abc"));
        assert_eq!(strip_etag(Some("\"\"")), None);
        assert_eq!(strip_etag(Some("")), None);
        assert_eq!(strip_etag(None), None);
        assert_eq!(strip_etag(Some("\"\"a\"\"")).as_deref(), Some("\"a\""));
    }

    #[test]
    fn sha256_base64_shape_is_enforced() {
        validate_sha256_base64("47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=").unwrap();
        for bad in [
            "",
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU",
            "47DEQpj8HBSa-_TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU==",
        ] {
            assert!(validate_sha256_base64(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ttl_and_limit_ranges() {
        assert_eq!(validate_ttl(None, 900).unwrap(), 900);
        assert_eq!(validate_ttl(Some(1), 900).unwrap(), 1);
        assert!(validate_ttl(Some(0), 900).is_err());
        assert!(validate_ttl(Some(901), 900).is_err());
        assert_eq!(validate_inventory_limit(None).unwrap(), 1_000);
        assert!(validate_inventory_limit(Some(0)).is_err());
        assert!(validate_inventory_limit(Some(10_001)).is_err());
        assert_eq!(validate_inventory_limit(Some(10_000)).unwrap(), 10_000);
    }

    #[test]
    fn completion_parts_rules() {
        let part = |n| MultipartPart {
            part_number: n,
            etag: "e".into(),
        };
        assert!(validate_completion_parts(&[]).is_err());
        assert!(validate_completion_parts(&[part(1), part(1)]).is_err());
        assert!(validate_completion_parts(&[part(0)]).is_err());
        validate_completion_parts(&[part(2), part(1)]).unwrap();
    }

    #[test]
    fn escaping_matches_smithy() {
        assert_eq!(
            escape_uri("a b+c/!'()*~._-"),
            "a%20b%2Bc%2F%21%27%28%29%2A~._-"
        );
        assert_eq!(escape_uri("ü"), "%C3%BC");
    }

    #[test]
    fn content_md5_is_base64() {
        assert_eq!(content_md5(b""), "1B2M2Y8AsgTpgAmY7PhCfg==");
        assert_eq!(
            sha256_base64(b""),
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
        );
    }
}
