//! Canonical object storage: the `ObjectStorage` contract from
//! `src/backend/contracts/object-storage.ts` and the adapter selection of
//! `src/backend/integrations/storage/object-storage.ts`.
//!
//! Keys are relative to the configured prefix and must be traversal safe.
//! Every read verifies the stored SHA-256 when one is recorded.

use std::sync::Arc;

use chrono::NaiveDateTime;

pub mod config;
pub mod s3;
pub mod stitched;
pub mod vps_local;

pub const OBJECT_STORAGE_MAX_PRESIGN_TTL_SECONDS: u32 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    BunnyS3,
    S3Compatible,
    VpsLocal,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BunnyS3 => "bunny_s3",
            Self::S3Compatible => "s3_compatible",
            Self::VpsLocal => "vps_local",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub key: String,
    pub size: u64,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub sha256: Option<String>,
    pub last_modified: Option<NaiveDateTime>,
}

#[derive(Debug, Clone)]
pub struct StoredObject {
    pub metadata: ObjectMetadata,
    pub body: bytes::Bytes,
}

#[derive(Debug, Clone)]
pub struct PutObject {
    pub key: String,
    pub body: bytes::Bytes,
    pub content_type: String,
    pub cache_control: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartUpload {
    pub key: String,
    pub upload_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartPart {
    pub part_number: u32,
    pub etag: String,
}

#[derive(Debug, Clone, Default)]
pub struct Inventory {
    pub objects: Vec<ObjectMetadata>,
    pub truncated: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("Object storage key must be a traversal-safe relative path.")]
    InvalidKey,
    #[error("Object storage checksum verification failed.")]
    Checksum,
    #[error(
        "The canonical object-storage adapter is not enabled; legacy local storage remains active."
    )]
    NotEnabled,
    #[error("invalid object storage request: {0}")]
    Invalid(&'static str),
    #[error("object storage is unavailable: {0}")]
    Unavailable(String),
}

pub type StorageResult<T> = Result<T, StorageError>;

/// The object store. Implementations: `s3::S3ObjectStorage` (Bunny and
/// S3-compatible) and `vps_local::VpsLocalObjectStorage`.
#[async_trait::async_trait]
pub trait ObjectStorage: Send + Sync + std::fmt::Debug {
    fn provider(&self) -> Provider;
    fn presigned_urls(&self) -> bool;
    async fn put_object(&self, input: PutObject) -> StorageResult<ObjectMetadata>;
    async fn get_object(&self, key: &str) -> StorageResult<StoredObject>;
    /// [`ObjectStorage::get_object`], with `None` when nothing is stored
    /// under `key` instead of an error. Both backends answer it with one
    /// request (a missing object is the GET's own 404), so a reader that may
    /// miss needs no `head_object` first. Other failures (checksum,
    /// unavailable) stay errors. The default is that HEAD-then-GET pair.
    async fn get_object_optional(&self, key: &str) -> StorageResult<Option<StoredObject>> {
        if self.head_object(key).await?.is_none() {
            return Ok(None);
        }
        self.get_object(key).await.map(Some)
    }
    async fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>>;
    async fn delete_object(&self, key: &str) -> StorageResult<()>;
    async fn copy_object(&self, source: &str, destination: &str) -> StorageResult<ObjectMetadata>;
    async fn list_objects(
        &self,
        prefix: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory>;
    /// QF-4893 (security assessment 2026-11-10 WF-159): the inventory of the
    /// keys after `start_after` (exclusive), in byte order of the key, so a
    /// caller can continue a listing past its first page on a later run.
    /// The default lists one bounded page and filters it (test stores); both
    /// real backends continue the listing itself.
    async fn list_objects_after(
        &self,
        prefix: Option<&str>,
        start_after: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        let Some(after) = start_after else {
            return self.list_objects(prefix, limit).await;
        };
        let limit = limit.unwrap_or(1_000) as usize;
        let all = self.list_objects(prefix, Some(10_000)).await?;
        let mut objects: Vec<ObjectMetadata> = all
            .objects
            .into_iter()
            .filter(|object| object.key.as_str() > after)
            .collect();
        objects.sort_by(|left, right| left.key.as_bytes().cmp(right.key.as_bytes()));
        let truncated = all.truncated || objects.len() > limit;
        objects.truncate(limit);
        Ok(Inventory { objects, truncated })
    }
    async fn create_multipart_upload(
        &self,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StorageResult<MultipartUpload>;
    async fn upload_part(
        &self,
        upload: &MultipartUpload,
        part_number: u32,
        body: bytes::Bytes,
    ) -> StorageResult<MultipartPart>;
    async fn complete_multipart_upload(
        &self,
        upload: &MultipartUpload,
        parts: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata>;
    async fn abort_multipart_upload(&self, upload: &MultipartUpload) -> StorageResult<()>;
    async fn presigned_download_url(
        &self,
        key: &str,
        ttl_seconds: Option<u32>,
    ) -> StorageResult<String>;
    async fn presigned_upload_url(
        &self,
        key: &str,
        content_type: &str,
        sha256_base64: &str,
        ttl_seconds: Option<u32>,
    ) -> StorageResult<String>;
}

pub type SharedStorage = Arc<dyn ObjectStorage>;

/// `validateRelativeKey`.
pub fn validate_relative_key(key: &str) -> StorageResult<String> {
    let normalized = crate::js::trim(key);
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains('\\')
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(StorageError::InvalidKey);
    }
    Ok(normalized.to_owned())
}

pub fn validate_part_number(part_number: u32) -> StorageResult<()> {
    if (1..=10_000).contains(&part_number) {
        Ok(())
    } else {
        Err(StorageError::Invalid(
            "Multipart part number must be between 1 and 10000.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::validate_relative_key;

    #[test]
    fn keys_are_traversal_safe() {
        assert_eq!(validate_relative_key(" a/b.pdf ").unwrap(), "a/b.pdf");
        for bad in ["", "/a", "a//b", "a/../b", "a/./b", "a\\b", "a/"] {
            assert!(validate_relative_key(bad).is_err(), "{bad}");
        }
    }
}
