//! The one reader of a `StorageObject`'s logical bytes (QF-2525).
//!
//! A delta version (QF-2497) is stored as its base object plus a delta
//! object holding only the bytes an incremental update appended. Its
//! `StorageObject` row has `encryptionMode` [`DELTA_MODE`] and
//! `storageStatus` [`DELTA_STORAGE_STATUS`], and its own `providerKey` names
//! no stored object until the idle compactor writes the stitched bytes there.
//! Compaction is an optimisation only: every reader of stored document
//! bytes, in every crate, reads through [`open_stitched`] (or
//! [`read_stitched`] for in-memory readers), so a delta version is readable
//! the moment its job completes and stays readable while it is compacted.
//!
//! The stitching rules live here once:
//!
//! - the chain is walked from the version to its root, at most
//!   [`MAX_DELTA_CHAIN`] deltas, every base bound to the reader's tenancy and
//!   active, verified and readable;
//! - each base must carry exactly the size and SHA-256 its child recorded,
//!   each delta object its own recorded size and SHA-256, and the stitched
//!   stream ends in an error unless the logical size and SHA-256 of the
//!   version match;
//! - every part is opened before the first byte is released, so a compaction
//!   that removes the delta object afterwards cannot break a running read; a
//!   compaction that won the race is detected by re-reading the row, and the
//!   whole object it wrote is read instead.
//!
//! How a whole object is decrypted and verified (envelope or plain, stream
//! or memory) stays with the caller's storage abstraction, through
//! [`StitchSource`].
//!
//! QF-2640: a delta object is plain (the tools worker's outputs) or
//! envelope-encrypted like the document it extends (the editor's saves,
//! QF-2580), with its own envelope, wrapped key, key context and plaintext
//! digest in `encryptionMetadata.delta`. An envelope delta object is opened
//! exactly as a whole envelope object is ([`DeltaBinding::envelope_object`]),
//! so every source that can read an envelope document reads its deltas.

use std::io;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

/// A stream of plaintext pieces.
pub type ByteStream = BoxStream<'static, io::Result<Bytes>>;

/// `StorageObject.encryptionMode` of a delta version (QF-2497).
pub const DELTA_MODE: &str = "delta-v1";
/// `StorageObject.storageStatus` of a delta version until compaction.
pub const DELTA_STORAGE_STATUS: &str = "delta";
/// The longest delta-on-delta chain a writer records (Go `db.MaxDeltaChain`).
pub const MAX_DELTA_CHAIN: usize = 4;
/// The storage statuses whose bytes a reader may serve.
pub const READABLE_STORAGE_STATUSES: &[&str] = &["available", "verified", "dual_written", "delta"];

/// The `StorageObject` columns a stitched read needs, as `so`.
pub const STORED_OBJECT_COLUMNS: &str = r#"so.id AS "objectId",so."providerKey",so."sizeBytes" AS "storedSize",so."ciphertextSha256",so."encryptionMode",so."encryptionMetadata"::jsonb AS "encryptionMetadata",so."plaintextSha256",so."sizeBytes" AS "plaintextSize""#;

/// The filter of an object a stitched read may open, as `so`.
const READABLE_OBJECT_FILTER: &str = r#"so."deletionState"='ACTIVE' AND so."verificationStatus"='verified' AND so."storageStatus" IN ('available','verified','dual_written','delta')"#;

/// One stored object of a version: a whole object (envelope or plain) or a
/// delta of a base object.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredObjectRow {
    pub id: String,
    pub key: String,
    pub stored_size: i64,
    pub ciphertext_sha: String,
    pub mode: String,
    pub metadata: Value,
    pub plaintext_sha: String,
    pub plaintext_size: i64,
}

impl StoredObjectRow {
    /// Reads [`STORED_OBJECT_COLUMNS`] from a row.
    pub fn from_row(row: &PgRow) -> Result<StoredObjectRow, sqlx::Error> {
        Ok(StoredObjectRow {
            id: row.try_get("objectId")?,
            key: row.try_get("providerKey")?,
            stored_size: row.try_get("storedSize")?,
            ciphertext_sha: row.try_get("ciphertextSha256")?,
            mode: row.try_get("encryptionMode")?,
            metadata: row.try_get("encryptionMetadata")?,
            plaintext_sha: row.try_get("plaintextSha256")?,
            plaintext_size: row.try_get("plaintextSize")?,
        })
    }

    /// Whether this row is a delta version.
    pub fn is_delta(&self) -> bool {
        self.mode == DELTA_MODE
    }

    /// The key of the delta object, for a delta version.
    pub fn delta_key(&self) -> Option<&str> {
        self.metadata.get("delta")?.get("objectKey")?.as_str()
    }
}

/// Why a stitched read failed.
#[derive(Debug, thiserror::Error)]
pub enum StitchError {
    /// An object is missing, unreadable or does not verify.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl StitchError {
    fn refused(message: &str) -> StitchError {
        StitchError::Refused(message.to_owned())
    }
}

/// What a storage abstraction contributes to a stitched read.
#[async_trait::async_trait]
pub trait StitchSource: Send + Sync {
    /// The verified plaintext of a whole stored object (never a delta),
    /// decrypted the way this source decrypts it.
    async fn whole(
        &self,
        object: &StoredObjectRow,
        tenant: (&str, &str),
    ) -> Result<ByteStream, StitchError>;
    /// The first `size` bytes stored under `key` (a plain delta object),
    /// opened before this returns.
    async fn plain(&self, key: &str, size: u64) -> Result<ByteStream, StitchError>;
}

/// A delta object's recorded binding to its base and its appended bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct DeltaBinding {
    pub base_id: String,
    pub base_size: i64,
    pub base_sha: String,
    pub key: String,
    /// The appended bytes' length (an envelope keeps the length).
    pub size: i64,
    /// The stored delta object's SHA-256.
    pub sha: String,
    /// `none` or `envelope` (QF-2640).
    pub mode: String,
    /// The appended plaintext's SHA-256 (the stored one for a plain delta).
    pub plaintext_sha: String,
    /// `encryptionMetadata.delta` as stored: an envelope delta's
    /// `envelope`, `wrappedKeyBase64` and `keyContext`.
    pub encryption: Value,
}

impl DeltaBinding {
    /// An envelope delta object as the whole envelope object it is stored
    /// as, for [`StitchSource::whole`]; `None` for a plain delta.
    pub fn envelope_object(&self, version: &StoredObjectRow) -> Option<StoredObjectRow> {
        (self.mode == "envelope").then(|| StoredObjectRow {
            id: format!("{}#delta", version.id),
            key: self.key.clone(),
            stored_size: self.size,
            ciphertext_sha: self.sha.clone(),
            mode: "envelope".into(),
            metadata: self.encryption.clone(),
            plaintext_sha: self.plaintext_sha.clone(),
            plaintext_size: self.size,
        })
    }
}

fn is_sha(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The binding of a delta version, when its metadata is consistent with the
/// row: base plus delta is the logical size, the delta digest is the row's
/// ciphertext digest and the delta object is plain, or an envelope that
/// names its plaintext digest (QF-2640).
pub fn delta_binding(object: &StoredObjectRow) -> Option<DeltaBinding> {
    let base = object.metadata.get("base")?;
    let delta = object.metadata.get("delta")?;
    let text = |value: &Value, name: &str| value.get(name)?.as_str().map(str::to_owned);
    let number = |value: &Value, name: &str| value.get(name)?.as_i64();
    let mode = text(delta, "encryptionMode")?;
    let sha = text(delta, "sha256")?;
    let plaintext_sha = match mode.as_str() {
        "none" => sha.clone(),
        "envelope" => text(delta, "plaintextSha256").filter(|digest| is_sha(digest))?,
        _ => return None,
    };
    let binding = DeltaBinding {
        base_id: text(base, "storageObjectId")?,
        base_size: number(base, "sizeBytes")?,
        base_sha: text(base, "sha256")?,
        key: text(delta, "objectKey")?,
        size: number(delta, "sizeBytes")?,
        sha,
        mode,
        plaintext_sha,
        encryption: delta.clone(),
    };
    let consistent = binding.base_size >= 0
        && binding.size >= 0
        && binding.base_id != object.id
        && binding.base_size.checked_add(binding.size) == Some(object.plaintext_size)
        && binding.sha.eq_ignore_ascii_case(&object.ciphertext_sha);
    consistent.then_some(binding)
}

/// Passes `body` through and ends it in an error unless exactly `size` bytes
/// whose SHA-256 is `sha` went through.
pub fn verified_stream(body: ByteStream, size: u64, sha: String) -> ByteStream {
    let failed = || io::Error::other("stored document verification failed");
    futures_util::stream::try_unfold(
        (body, Some(Sha256::new()), 0u64),
        move |(mut body, digest, seen)| {
            let sha = sha.clone();
            async move {
                let Some(mut digest) = digest else {
                    return Ok(None);
                };
                match body.next().await {
                    Some(Ok(piece)) => {
                        let seen = seen + piece.len() as u64;
                        if seen > size {
                            return Err(failed());
                        }
                        digest.update(&piece);
                        Ok(Some((piece, (body, Some(digest), seen))))
                    }
                    Some(Err(error)) => Err(error),
                    None if seen == size
                        && hex::encode(digest.finalize()).eq_ignore_ascii_case(&sha) =>
                    {
                        Ok(None)
                    }
                    None => Err(failed()),
                }
            }
        },
    )
    .boxed()
}

/// The readable object `id` of `tenant`.
pub async fn load_object(
    pool: &PgPool,
    id: &str,
    tenant: (&str, &str),
) -> Result<Option<StoredObjectRow>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT {STORED_OBJECT_COLUMNS} FROM "StorageObject" so WHERE so.id=$1 AND so."organisationId"=$2 AND so."workspaceId"=$3 AND {READABLE_OBJECT_FILTER}"#
    ))
    .bind(id)
    .bind(tenant.0)
    .bind(tenant.1)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(StoredObjectRow::from_row).transpose()
}

/// The readable delta version stored under `provider`/`key`, with its
/// tenancy (`organisationId`, `workspaceId`): how a reader that only holds a
/// `ToolFile` object key finds out that the key is a delta version.
pub async fn load_delta_by_key(
    pool: &PgPool,
    provider: &str,
    key: &str,
) -> Result<Option<(StoredObjectRow, String, String)>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT {STORED_OBJECT_COLUMNS},so."organisationId",so."workspaceId" FROM "StorageObject" so WHERE so.provider=$1 AND so."providerKey"=$2 AND so."encryptionMode"='delta-v1' AND {READABLE_OBJECT_FILTER} LIMIT 1"#
    ))
    .bind(provider)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some((
        StoredObjectRow::from_row(&row)?,
        row.try_get("organisationId")?,
        row.try_get("workspaceId")?,
    )))
}

/// The logical plaintext of `object` for `tenant`: a whole object as
/// `source` reads it, or a delta version stitched from its root object and
/// every delta of its chain, oldest first, verified part by part and as a
/// whole.
pub async fn open_stitched<S: StitchSource + ?Sized>(
    pool: &PgPool,
    source: &S,
    object: StoredObjectRow,
    tenant: (&str, &str),
) -> Result<ByteStream, StitchError> {
    if !object.is_delta() {
        return source.whole(&object, tenant).await;
    }
    match stitch(pool, source, &object, tenant).await {
        Ok(body) => Ok(body),
        Err(first) => {
            // The compactor may have turned the version into one whole
            // object (and removed its delta object) after the row was read.
            match load_object(pool, &object.id, tenant).await? {
                Some(current)
                    if !current.is_delta()
                        && current.plaintext_size == object.plaintext_size
                        && current
                            .plaintext_sha
                            .eq_ignore_ascii_case(&object.plaintext_sha) =>
                {
                    source.whole(&current, tenant).await
                }
                _ => Err(first),
            }
        }
    }
}

/// The chain of a delta version, root last: its root object and every delta
/// part, oldest first, opened (and each verified against its binding) before
/// this returns.
async fn chain_parts<S: StitchSource + ?Sized>(
    pool: &PgPool,
    source: &S,
    object: &StoredObjectRow,
    tenant: (&str, &str),
) -> Result<(StoredObjectRow, Vec<ByteStream>), StitchError> {
    let mut deltas = Vec::new();
    let mut current = object.clone();
    while current.is_delta() {
        if deltas.len() == MAX_DELTA_CHAIN {
            return Err(StitchError::refused("delta chain is longer than its bound"));
        }
        let binding = delta_binding(&current)
            .ok_or_else(|| StitchError::refused("delta object metadata is invalid"))?;
        let base = load_object(pool, &binding.base_id, tenant)
            .await?
            .ok_or_else(|| StitchError::refused("delta base object is unavailable"))?;
        if base.plaintext_size != binding.base_size
            || !base.plaintext_sha.eq_ignore_ascii_case(&binding.base_sha)
        {
            return Err(StitchError::refused(
                "delta base does not match its binding",
            ));
        }
        deltas.push(binding);
        current = base;
    }
    // Every part is opened before any byte is released.
    let mut parts = Vec::with_capacity(deltas.len());
    for binding in deltas.iter().rev() {
        let size = u64::try_from(binding.size).unwrap_or(0);
        let part = match binding.envelope_object(object) {
            // QF-2640: decrypted and verified like a whole envelope object.
            Some(envelope) => source.whole(&envelope, tenant).await?,
            None => source.plain(&binding.key, size).await?,
        };
        parts.push(verified_stream(part, size, binding.plaintext_sha.clone()));
    }
    Ok((current, parts))
}

async fn stitch<S: StitchSource + ?Sized>(
    pool: &PgPool,
    source: &S,
    object: &StoredObjectRow,
    tenant: (&str, &str),
) -> Result<ByteStream, StitchError> {
    let logical_size = u64::try_from(object.plaintext_size)
        .map_err(|_| StitchError::refused("stored object size is invalid"))?;
    let (root, parts) = chain_parts(pool, source, object, tenant).await?;
    let mut body = source.whole(&root, tenant).await?;
    for part in parts {
        body = body.chain(part).boxed();
    }
    Ok(verified_stream(
        body,
        logical_size,
        object.plaintext_sha.clone(),
    ))
}

/// The bytes a delta version appends to its chain's root (every delta part,
/// oldest first, each verified), with the root object's id; the root's own
/// bytes are not read (the editor's chain rebase, QF-2582). A whole object
/// appends nothing to itself. More than `limit` appended bytes are refused.
pub async fn read_appended<S: StitchSource + ?Sized>(
    pool: &PgPool,
    source: &S,
    object: StoredObjectRow,
    tenant: (&str, &str),
    limit: u64,
) -> Result<(String, Vec<u8>), StitchError> {
    if !object.is_delta() {
        return Ok((object.id, Vec::new()));
    }
    let (root, parts) = chain_parts(pool, source, &object, tenant).await?;
    let mut out = Vec::new();
    for mut part in parts {
        while let Some(piece) = part.next().await {
            let piece = piece.map_err(|error| StitchError::Refused(error.to_string()))?;
            if out.len() as u64 + piece.len() as u64 > limit {
                return Err(StitchError::refused(
                    "delta chain is larger than this reader allows",
                ));
            }
            out.extend_from_slice(&piece);
        }
    }
    if root.plaintext_size.checked_add(out.len() as i64) != Some(object.plaintext_size) {
        return Err(StitchError::refused(
            "delta chain does not add up to its version",
        ));
    }
    Ok((root.id, out))
}

/// [`open_stitched`] read into memory, refusing more than `limit` bytes.
pub async fn read_stitched<S: StitchSource + ?Sized>(
    pool: &PgPool,
    source: &S,
    object: StoredObjectRow,
    tenant: (&str, &str),
    limit: u64,
) -> Result<Vec<u8>, StitchError> {
    if u64::try_from(object.plaintext_size).map_or(true, |size| size > limit) {
        return Err(StitchError::refused(
            "stored object is larger than this reader allows",
        ));
    }
    let mut body = open_stitched(pool, source, object, tenant).await?;
    let mut out = Vec::new();
    while let Some(piece) = body.next().await {
        let piece = piece.map_err(|error| StitchError::Refused(error.to_string()))?;
        out.extend_from_slice(&piece);
    }
    Ok(out)
}

/// The delta object of a delta version's row and its recorded size. A purge
/// or erasure of the version deletes it with the version's own key
/// (QF-2525); nothing else names it.
pub fn delta_object(mode: &str, metadata: &Value) -> Option<(String, i64)> {
    if mode != DELTA_MODE {
        return None;
    }
    let delta = metadata.get("delta")?;
    Some((
        delta.get("objectKey")?.as_str()?.to_owned(),
        delta.get("sizeBytes")?.as_i64()?,
    ))
}

/// Releases a purged delta version's hold on its base (`$1` is the purged
/// row's id), in the transaction that marks it purged: the dependency row is
/// what keeps the base from retention, and a purged version needs no base.
pub const RELEASE_DEPENDENCY_SQL: &str =
    r#"DELETE FROM "StorageObjectDependency" WHERE "dependentObjectId"=$1"#;

/// A whole byte buffer as a stream.
pub fn once(bytes: impl Into<Bytes>) -> ByteStream {
    let bytes = bytes.into();
    futures_util::stream::once(async move { Ok(bytes) }).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    fn whole(id: &str, bytes: &[u8]) -> StoredObjectRow {
        StoredObjectRow {
            id: id.into(),
            key: format!("k/{id}"),
            stored_size: bytes.len() as i64,
            ciphertext_sha: sha(bytes),
            mode: "none".into(),
            metadata: json!({}),
            plaintext_sha: sha(bytes),
            plaintext_size: bytes.len() as i64,
        }
    }

    fn delta(id: &str, base: &StoredObjectRow, appended: &[u8], logical: &[u8]) -> StoredObjectRow {
        StoredObjectRow {
            id: id.into(),
            key: format!("k/{id}"),
            stored_size: logical.len() as i64,
            ciphertext_sha: sha(appended),
            mode: DELTA_MODE.into(),
            metadata: json!({
                "chain": 1,
                "base": {"storageObjectId": base.id, "sizeBytes": base.plaintext_size, "sha256": base.plaintext_sha},
                "delta": {"objectKey": format!("k/{id}.delta"), "sizeBytes": appended.len(), "sha256": sha(appended), "encryptionMode": "none"},
            }),
            plaintext_sha: sha(logical),
            plaintext_size: logical.len() as i64,
        }
    }

    struct Memory(HashMap<String, Vec<u8>>);

    #[async_trait::async_trait]
    impl StitchSource for Memory {
        async fn whole(
            &self,
            object: &StoredObjectRow,
            _: (&str, &str),
        ) -> Result<ByteStream, StitchError> {
            let bytes = self
                .0
                .get(&object.key)
                .cloned()
                .ok_or_else(|| StitchError::refused("missing"))?;
            Ok(verified_stream(
                once(bytes),
                object.plaintext_size as u64,
                object.plaintext_sha.clone(),
            ))
        }
        async fn plain(&self, key: &str, _: u64) -> Result<ByteStream, StitchError> {
            let bytes = self
                .0
                .get(key)
                .cloned()
                .ok_or_else(|| StitchError::refused("missing"))?;
            Ok(once(bytes))
        }
    }

    async fn drain(stream: ByteStream) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut stream = stream;
        while let Some(piece) = stream.next().await {
            out.extend_from_slice(&piece?);
        }
        Ok(out)
    }

    fn pieces(parts: &[&'static [u8]]) -> ByteStream {
        futures_util::stream::iter(
            parts
                .iter()
                .map(|part| Ok(Bytes::from_static(part)))
                .collect::<Vec<_>>(),
        )
        .boxed()
    }

    #[tokio::test]
    async fn a_stitched_stream_is_released_only_with_its_logical_digest_and_size() {
        let sha = sha(b"base+delta");
        assert_eq!(
            drain(verified_stream(
                pieces(&[b"base", b"+delta"]),
                10,
                sha.clone()
            ))
            .await
            .unwrap(),
            b"base+delta"
        );
        assert!(
            drain(verified_stream(
                pieces(&[b"base", b"+delt"]),
                10,
                sha.clone()
            ))
            .await
            .is_err(),
            "short"
        );
        assert!(
            drain(verified_stream(
                pieces(&[b"base", b"+deltaX"]),
                10,
                sha.clone()
            ))
            .await
            .is_err(),
            "long"
        );
        assert!(
            drain(verified_stream(pieces(&[b"base", b"-delta"]), 10, sha))
                .await
                .is_err(),
            "changed"
        );
    }

    #[test]
    fn only_a_delta_version_has_a_delta_object_to_purge() {
        let base = whole("objrow_base", b"base");
        let version = delta("objrow_v", &base, b"+delta", b"base+delta");
        assert_eq!(
            delta_object(&version.mode, &version.metadata),
            Some(("k/objrow_v.delta".to_owned(), 6))
        );
        assert_eq!(delta_object(&base.mode, &base.metadata), None);
    }

    #[test]
    fn a_delta_binding_must_agree_with_its_row() {
        let base = whole("objrow_base", b"base");
        let version = delta("objrow_v", &base, b"+delta", b"base+delta");
        let binding = delta_binding(&version).expect("consistent");
        assert_eq!(binding.base_id, "objrow_base");
        assert_eq!(binding.key, "k/objrow_v.delta");
        let mut wrong_size = version.clone();
        wrong_size.plaintext_size += 1;
        assert!(
            delta_binding(&wrong_size).is_none(),
            "base + delta is the logical size"
        );
        let mut wrong_digest = version.clone();
        wrong_digest.ciphertext_sha = sha(b"other");
        assert!(
            delta_binding(&wrong_digest).is_none(),
            "the delta digest is the row's"
        );
        let mut encrypted = version.clone();
        encrypted.metadata["delta"]["encryptionMode"] = json!("envelope");
        assert!(
            delta_binding(&encrypted).is_none(),
            "an envelope delta names its plaintext digest"
        );
        encrypted.metadata["delta"]["plaintextSha256"] = json!(sha(b"+delta"));
        let envelope = delta_binding(&encrypted).expect("an envelope delta binds");
        assert_eq!(envelope.mode, "envelope");
        assert_eq!(envelope.plaintext_sha, sha(b"+delta"));
        let opened = envelope
            .envelope_object(&encrypted)
            .expect("opened as an envelope object");
        assert_eq!(
            (opened.key.as_str(), opened.mode.as_str()),
            ("k/objrow_v.delta", "envelope")
        );
        assert!(
            binding.envelope_object(&version).is_none(),
            "a plain delta is read plain"
        );
        let mut unknown = version.clone();
        unknown.metadata["delta"]["encryptionMode"] = json!("rot13");
        assert!(delta_binding(&unknown).is_none(), "an unknown encryption");
        let mut own_base = version;
        own_base.metadata["base"]["storageObjectId"] = json!("objrow_v");
        assert!(
            delta_binding(&own_base).is_none(),
            "a version is not its own base"
        );
    }

    #[tokio::test]
    async fn a_whole_object_is_read_by_its_source() {
        let base = whole("objrow_base", b"base");
        let source = Memory(HashMap::from([(base.key.clone(), b"base".to_vec())]));
        // No database is touched for a whole object.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        let body = open_stitched(&pool, &source, base, ("org", "ws"))
            .await
            .unwrap();
        assert_eq!(drain(body).await.unwrap(), b"base");
    }
}
