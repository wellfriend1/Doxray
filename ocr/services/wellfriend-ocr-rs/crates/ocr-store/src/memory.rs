//! An object store in memory (`wf_foundation::storage::ObjectStorage`), so
//! worker tests can inspect exactly what was written and deleted, and how
//! many requests of each kind a real store would have served.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;
use wf_foundation::storage::{
    Inventory, MultipartPart, MultipartUpload, ObjectMetadata, ObjectStorage, Provider, PutObject,
    StorageError, StorageResult, StoredObject,
};

#[derive(Debug, Default)]
pub struct MemoryObjectStorage {
    objects: Mutex<BTreeMap<String, (Bytes, String)>>,
    requests: Mutex<BTreeMap<&'static str, usize>>,
}

impl MemoryObjectStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    pub fn put(&self, key: &str, body: &[u8], content_type: &str) {
        self.objects.lock().unwrap().insert(
            key.to_owned(),
            (Bytes::copy_from_slice(body), content_type.to_owned()),
        );
    }

    /// Requests served so far by kind (`get`, `head`, `put`, `delete`,
    /// `copy`, `list`); a `get_object_optional` is one `get`, as on S3.
    pub fn requests(&self) -> BTreeMap<&'static str, usize> {
        self.requests.lock().unwrap().clone()
    }

    fn request(&self, kind: &'static str) {
        *self.requests.lock().unwrap().entry(kind).or_default() += 1;
    }

    pub fn bytes(&self, key: &str) -> Option<Bytes> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .map(|(body, _)| body.clone())
    }
}

fn metadata(key: &str, body: &Bytes, content_type: &str) -> ObjectMetadata {
    ObjectMetadata {
        key: key.to_owned(),
        size: body.len() as u64,
        content_type: Some(content_type.to_owned()),
        etag: None,
        sha256: None,
        last_modified: None,
    }
}

#[async_trait]
impl ObjectStorage for MemoryObjectStorage {
    fn provider(&self) -> Provider {
        Provider::VpsLocal
    }
    fn presigned_urls(&self) -> bool {
        false
    }
    async fn put_object(&self, input: PutObject) -> StorageResult<ObjectMetadata> {
        self.request("put");
        let meta = metadata(&input.key, &input.body, &input.content_type);
        self.objects
            .lock()
            .unwrap()
            .insert(input.key, (input.body, input.content_type));
        Ok(meta)
    }
    async fn get_object(&self, key: &str) -> StorageResult<StoredObject> {
        self.get_object_optional(key)
            .await?
            .ok_or_else(|| StorageError::Unavailable("missing object".into()))
    }
    async fn get_object_optional(&self, key: &str) -> StorageResult<Option<StoredObject>> {
        self.request("get");
        Ok(self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .map(|(body, content_type)| StoredObject {
                metadata: metadata(key, body, content_type),
                body: body.clone(),
            }))
    }
    async fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>> {
        self.request("head");
        Ok(self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .map(|(body, content_type)| metadata(key, body, content_type)))
    }
    async fn delete_object(&self, key: &str) -> StorageResult<()> {
        self.request("delete");
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }
    async fn copy_object(&self, source: &str, destination: &str) -> StorageResult<ObjectMetadata> {
        self.request("copy");
        let mut objects = self.objects.lock().unwrap();
        let (body, content_type) = objects
            .get(source)
            .cloned()
            .ok_or(StorageError::Unavailable("missing object".into()))?;
        let meta = metadata(destination, &body, &content_type);
        objects.insert(destination.to_owned(), (body, content_type));
        Ok(meta)
    }
    async fn list_objects(
        &self,
        prefix: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        self.request("list");
        let objects = self.objects.lock().unwrap();
        let matching: Vec<ObjectMetadata> = objects
            .iter()
            .filter(|(key, _)| prefix.is_none_or(|p| key.starts_with(p)))
            .map(|(key, (body, content_type))| metadata(key, body, content_type))
            .collect();
        let limit = limit.unwrap_or(1000) as usize;
        Ok(Inventory {
            truncated: matching.len() > limit,
            objects: matching.into_iter().take(limit).collect(),
        })
    }
    async fn create_multipart_upload(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> StorageResult<MultipartUpload> {
        Err(StorageError::Invalid(
            "multipart is not supported in memory",
        ))
    }
    async fn upload_part(
        &self,
        _: &MultipartUpload,
        _: u32,
        _: Bytes,
    ) -> StorageResult<MultipartPart> {
        Err(StorageError::Invalid(
            "multipart is not supported in memory",
        ))
    }
    async fn complete_multipart_upload(
        &self,
        _: &MultipartUpload,
        _: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata> {
        Err(StorageError::Invalid(
            "multipart is not supported in memory",
        ))
    }
    async fn abort_multipart_upload(&self, _: &MultipartUpload) -> StorageResult<()> {
        Ok(())
    }
    async fn presigned_download_url(&self, _: &str, _: Option<u32>) -> StorageResult<String> {
        Err(StorageError::Invalid("no presigning in memory"))
    }
    async fn presigned_upload_url(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<u32>,
    ) -> StorageResult<String> {
        Err(StorageError::Invalid("no presigning in memory"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_optional_read_is_one_get_and_a_miss_is_none() {
        let store = MemoryObjectStorage::new();
        store.put("ocr/u/j/stages/1/intake-ab", b"unit", "application/json");
        assert!(
            store
                .get_object_optional("ocr/u/j/stages/1/missing")
                .await
                .unwrap()
                .is_none()
        );
        let found = store
            .get_object_optional("ocr/u/j/stages/1/intake-ab")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&found.body[..], b"unit");
        assert_eq!(
            store.requests(),
            BTreeMap::from([("get", 2)]),
            "no HEAD before either read"
        );
        assert!(store.get_object("ocr/u/j/stages/1/missing").await.is_err());
    }
}
