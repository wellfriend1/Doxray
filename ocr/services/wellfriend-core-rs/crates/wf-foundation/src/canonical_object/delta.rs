//! Delta versions in the canonical store (QF-2580): the `delta-v1` storage
//! format of `perf/fast-execution` (QF-2497 there), for the core's own
//! writers and readers.
//!
//! A version whose bytes are its parent's followed by a PDF incremental
//! update is stored as a delta: the parent's `StorageObject` (the base) plus a
//! delta object holding only the appended bytes. Its record is
//! `encryptionMode` `delta-v1`, `storageStatus` `delta`; `sizeBytes` and
//! `plaintextSha256` are the logical (stitched) bytes', `ciphertextSha256` is
//! the stored delta object's. `encryptionMetadata` carries
//! `{ chain, base: { storageObjectId, sizeBytes, sha256 }, delta: { objectKey,
//! sizeBytes, sha256, encryptionMode, ... } }`. The record's own
//! `providerKey` names no object (it is where a compacted whole object would
//! go), so a reader that does not stitch finds nothing and fails closed; the
//! delta object lives at `providerKey + ".delta"`.
//!
//! The core's writers mark editor outputs sensitive, so a core delta is
//! envelope-encrypted like a whole object (`delta.encryptionMode`
//! `envelope`, with its own `envelope`, `wrappedKeyBase64`, `keyContext` and
//! `plaintextSha256`); `none` is the branch's plain delta. One
//! `StorageObjectDependency` row per delta names its base: the base foreign
//! key restricts deletion and file retention purges no object a foreign key
//! names, so a base outlives every delta that needs it. Chains are bounded
//! at [`MAX_DELTA_CHAIN`].
//!
//! Reads go through the one stitched reader, `crate::storage::stitched`
//! (QF-2525), which opens envelope deltas like envelope objects (QF-2640),
//! including the chain read of a rebase (`read_appended`). It stitches the
//! root object and every delta oldest first. Each base must
//! carry exactly the digest and size its child recorded, each delta object
//! its own digest and size, and the stitched whole must have the version's
//! logical SHA-256 and size, or the read is refused.

use serde_json::{Value, json};

use super::{
    CIPHERTEXT_CHECKSUM, CanonicalObjectError, CanonicalObjectResult, CanonicalStorageConfig,
    KeyServiceResolver, RECORD_COLUMNS, StorageAction, StorageAuditEvent,
    StorageAuthorizedOperation, StorageObjectRecord, UNAVAILABLE, assert_opaque_object_key,
    assert_storage_policy, create_opaque_object_key, encryption_json,
    find_storage_object_for_tenant, pending_state, record_storage_audit_and_outbox,
};
use crate::canonical_evidence::sha256_hex;
use crate::envelope::{decrypt_object_bytes_json, encrypt_object_bytes_json};
use crate::ids::{public_id, row_id};
use crate::state::AppState;
use crate::storage::PutObject;
use crate::time::now;

/// `StorageObject.encryptionMode` of a delta version.
pub const DELTA_MODE: &str = "delta-v1";
/// `StorageObject.storageStatus` of a delta version until it is compacted.
pub const DELTA_STATUS: &str = "delta";
/// The longest delta-on-delta chain (the migration checks 1-4).
pub const MAX_DELTA_CHAIN: usize = 4;
/// The delta object's key is the version key with this suffix.
pub const DELTA_KEY_SUFFIX: &str = ".delta";

const DELTA_INVALID: &str = "Canonical delta object metadata is invalid.";

/// A delta record's binding to its base and its own stored bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct DeltaBinding {
    pub base_id: String,
    pub base_size: i64,
    pub base_sha: String,
    pub key: String,
    /// The delta's plaintext length (an envelope keeps the length).
    pub size: i64,
    /// The stored delta object's SHA-256.
    pub sha: String,
    /// The delta's plaintext SHA-256 (the stored one for a plain delta).
    pub plaintext_sha: String,
    pub encryption_mode: String,
    pub chain: usize,
    /// `encryptionMetadata.delta` as stored (its envelope fields).
    pub delta: Value,
}

fn is_sha(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The binding of a `delta-v1` record, or `None` when it is not one or its
/// metadata does not add up (sizes, digests, chain, encryption).
pub fn delta_binding(record: &StorageObjectRecord) -> Option<DeltaBinding> {
    if record.encryption_mode != DELTA_MODE {
        return None;
    }
    let metadata = &record.encryption_metadata;
    let base = metadata.get("base")?;
    let delta = metadata.get("delta")?;
    let text = |value: &Value, name: &str| value.get(name)?.as_str().map(str::to_owned);
    let number = |value: &Value, name: &str| value.get(name)?.as_i64();
    let encryption_mode = text(delta, "encryptionMode")?;
    let sha = text(delta, "sha256")?;
    let plaintext_sha = match encryption_mode.as_str() {
        "none" => sha.clone(),
        "envelope" => text(delta, "plaintextSha256")?,
        _ => return None,
    };
    let chain = match metadata.get("chain") {
        None => 1,
        Some(value) => usize::try_from(value.as_u64()?).ok()?,
    };
    let binding = DeltaBinding {
        base_id: text(base, "storageObjectId")?,
        base_size: number(base, "sizeBytes")?,
        base_sha: text(base, "sha256")?,
        key: text(delta, "objectKey")?,
        size: number(delta, "sizeBytes")?,
        sha,
        plaintext_sha,
        encryption_mode,
        chain,
        delta: delta.clone(),
    };
    let consistent = binding.base_size >= 0
        && binding.size >= 0
        && binding.base_size.checked_add(binding.size) == Some(record.size_bytes)
        && binding.sha.eq_ignore_ascii_case(&record.ciphertext_sha256)
        && is_sha(&binding.sha)
        && is_sha(&binding.plaintext_sha)
        && is_sha(&binding.base_sha)
        && binding.key == format!("{}{DELTA_KEY_SUFFIX}", record.provider_key)
        && binding.base_id != record.id
        && (1..=MAX_DELTA_CHAIN).contains(&binding.chain);
    consistent.then_some(binding)
}

/// A record's place in a delta chain: 0 for a whole object, the recorded
/// chain length for a delta (`None` for a delta whose metadata is invalid).
pub fn delta_chain(record: &StorageObjectRecord) -> Option<usize> {
    if record.encryption_mode != DELTA_MODE {
        return Some(0);
    }
    delta_binding(record).map(|binding| binding.chain)
}

/// The appended bytes of a delta version over its chain's root: every delta's
/// plaintext, oldest first, each verified against its binding, and the root
/// record. The root's own bytes are not read. A whole object has no deltas.
pub async fn read_canonical_delta_chain(
    state: &AppState,
    operation: &StorageAuthorizedOperation<'_>,
    object_id: &str,
    key_service: KeyServiceResolver<'_>,
) -> CanonicalObjectResult<(StorageObjectRecord, Vec<u8>)> {
    let storage = state.storage()?.clone();
    assert_storage_policy(operation, StorageAction::Read)?;
    let record = find_storage_object_for_tenant(
        &state.pool,
        object_id,
        operation.context_str("organisationId"),
        operation.context_str("workspaceId"),
    )
    .await?
    .filter(|r| r.deletion_state != "PURGED" && r.verification_status == "verified")
    .ok_or_else(|| CanonicalObjectError::refused(UNAVAILABLE))?;
    // QF-2640: through the one stitched reader (QF-2525), which binds every
    // base to this tenancy and verifies every part.
    let tenant = (
        record.organisation_id.as_str(),
        record.workspace_id.as_str(),
    );
    let source = super::CanonicalSource {
        storage: &storage,
        context: Value::Object(operation.context.clone()),
        key_service,
    };
    let (root_id, appended) = crate::storage::stitched::read_appended(
        &state.pool,
        &source,
        super::stitched_row(&record),
        tenant,
        u64::MAX,
    )
    .await
    .map_err(|error| match error {
        crate::storage::stitched::StitchError::Database(error) => {
            CanonicalObjectError::Database(error)
        }
        crate::storage::stitched::StitchError::Refused(_) => {
            CanonicalObjectError::refused(DELTA_INVALID)
        }
    })?;
    let root =
        find_storage_object_for_tenant(&state.pool, &root_id, Some(tenant.0), Some(tenant.1))
            .await?
            .filter(|r| r.deletion_state != "PURGED" && r.verification_status == "verified")
            .ok_or_else(|| CanonicalObjectError::refused(UNAVAILABLE))?;
    Ok((root, appended))
}

/// A delta version to write: `delta` is appended to the base object's
/// bytes, and `logical_sha256` is the SHA-256 of base and delta together,
/// which the caller has verified (the readers verify it again on every read).
#[derive(Debug, Clone, Copy)]
pub struct CanonicalDeltaWrite<'a> {
    pub namespace: &'a str,
    pub base_object_id: &'a str,
    pub delta: &'a [u8],
    pub logical_sha256: &'a str,
    pub mime_type: &'a str,
    pub sensitive: bool,
    pub logical_purpose: &'a str,
    pub resource_type: &'a str,
    pub resource_id: &'a str,
    pub retention_profile: &'a str,
}

/// Writes a delta version: registers the record and its dependency after
/// re-binding the base under a share lock (same tenancy, active, verified,
/// chain below the bound), stores and verifies the delta object (stored size,
/// type and checksum, read-back checksum, decryption and plaintext parity),
/// then marks the record `delta`/`verified`. A failure after registration
/// marks the record `degraded`/`failed` and drops its dependency. A
/// verified, unpurged registration of the same resource and purpose is
/// returned as it is.
pub async fn write_canonical_delta_object(
    state: &AppState,
    operation: &StorageAuthorizedOperation<'_>,
    config: &CanonicalStorageConfig,
    key_service: KeyServiceResolver<'_>,
    input: CanonicalDeltaWrite<'_>,
) -> CanonicalObjectResult<StorageObjectRecord> {
    let storage = state.storage()?.clone();
    assert_storage_policy(operation, StorageAction::Write)?;
    let Some((bucket, region)) = config.target() else {
        return Err(CanonicalObjectError::refused(
            "Canonical object storage is not configured.",
        ));
    };
    if !is_sha(input.logical_sha256) {
        return Err(CanonicalObjectError::refused(DELTA_INVALID));
    }
    let context = operation.context;
    let organisation_id = operation.context_str("organisationId");
    let workspace_id = operation.context_str("workspaceId");
    let existing = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS} FROM "StorageObject"
           WHERE "organisationId" = $1 AND "workspaceId" = $2 AND "resourceType" = $3 AND "resourceId" = $4 AND "logicalPurpose" = $5"#
    ))
    .bind(organisation_id)
    .bind(workspace_id)
    .bind(input.resource_type)
    .bind(input.resource_id)
    .bind(input.logical_purpose)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(existing) = existing.as_ref().map(StorageObjectRecord::from_row) {
        if existing.verification_status == "verified" && existing.deletion_state != "PURGED" {
            return Ok(existing);
        }
        return Err(CanonicalObjectError::refused(
            "Canonical storage registration exists but is not verified; reconcile it before retrying.",
        ));
    }
    let service = if input.sensitive {
        Some(key_service().map_err(CanonicalObjectError::Refused)?)
    } else {
        None
    };
    let context_value = Value::Object(context.clone());
    let encrypted = encrypt_object_bytes_json(
        input.delta,
        input.sensitive,
        &context_value,
        service.as_deref(),
    )
    .await
    .map_err(|error| CanonicalObjectError::Refused(error.0))?;
    if encrypted.stored_bytes.len() != input.delta.len() {
        return Err(CanonicalObjectError::refused(DELTA_INVALID));
    }
    let provider_key =
        assert_opaque_object_key(create_opaque_object_key(input.namespace)?, input.namespace)?;
    let delta_key = format!("{provider_key}{DELTA_KEY_SUFFIX}");

    let mut tx = state.pool.begin().await?;
    // The base, re-bound under a share lock: it cannot be purged or
    // retired while this registration commits.
    let base = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS} FROM "StorageObject"
           WHERE id = $1 AND "organisationId" = $2 AND "workspaceId" = $3 AND "deletionState" = 'ACTIVE'
             AND "verificationStatus" = 'verified'
           FOR SHARE"#
    ))
    .bind(input.base_object_id)
    .bind(organisation_id)
    .bind(workspace_id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|row| StorageObjectRecord::from_row(&row))
    .ok_or_else(|| CanonicalObjectError::refused(UNAVAILABLE))?;
    let chain = delta_chain(&base).ok_or_else(|| CanonicalObjectError::refused(DELTA_INVALID))? + 1;
    if chain > MAX_DELTA_CHAIN {
        return Err(CanonicalObjectError::refused(
            "Canonical delta chain is at its bound.",
        ));
    }
    let logical_size = base
        .size_bytes
        .checked_add(input.delta.len() as i64)
        .ok_or_else(|| CanonicalObjectError::refused(DELTA_INVALID))?;
    let mut delta = json!({
        "objectKey": delta_key,
        "sizeBytes": input.delta.len(),
        "sha256": encrypted.ciphertext_sha256,
        "encryptionMode": encrypted.encryption_mode.as_str(),
    });
    if let (Value::Object(delta), Value::Object(envelope)) =
        (&mut delta, encryption_json(&encrypted, context))
    {
        delta.extend(envelope);
        if encrypted.metadata.is_some() {
            delta.insert("plaintextSha256".into(), json!(encrypted.plaintext_sha256));
        }
    }
    let metadata = json!({
        "chain": chain,
        "base": {
            "storageObjectId": base.id,
            "sizeBytes": base.size_bytes,
            "sha256": base.plaintext_sha256,
        },
        "delta": delta,
    });
    let at = now();
    let created = sqlx::query(&format!(
        r#"INSERT INTO "StorageObject" (id, "publicId", "organisationId", "workspaceId", "ownerPrincipalType", "ownerPrincipalId",
             "logicalPurpose", "resourceType", "resourceId", provider, bucket, "providerKey", "regionProfile", "objectNamespace",
             "mimeType", "sizeBytes", "plaintextSha256", "ciphertextSha256", "encryptionMode", "encryptionAlgorithm",
             "encryptionVersion", "encryptionKeyReference", "encryptionMetadata", "retentionProfile", "createdBy",
             "requestId", "traceId", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, 1, $21, $22,
                   $23, $24, $25, $26, $27, $27)
           RETURNING {RECORD_COLUMNS}"#
    ))
    .bind(row_id())
    .bind(public_id("obj"))
    .bind(organisation_id)
    .bind(workspace_id)
    .bind(operation.context_str("actorType"))
    .bind(operation.context_str("actorId"))
    .bind(input.logical_purpose)
    .bind(input.resource_type)
    .bind(input.resource_id)
    .bind(&config.provider)
    .bind(bucket)
    .bind(&provider_key)
    .bind(region)
    .bind(input.namespace)
    .bind(input.mime_type)
    .bind(logical_size)
    .bind(input.logical_sha256)
    .bind(&encrypted.ciphertext_sha256)
    .bind(DELTA_MODE)
    .bind(encrypted.metadata.as_ref().map(|m| m.algorithm.as_str()))
    .bind(encrypted.metadata.as_ref().map(|m| m.key_reference.as_str()))
    .bind(sqlx::types::Json(&metadata))
    .bind(input.retention_profile)
    .bind(operation.context_str("actorId"))
    .bind(operation.context_str("requestId"))
    .bind(operation.context_str("traceId"))
    .bind(at)
    .fetch_one(&mut *tx)
    .await?;
    let created = StorageObjectRecord::from_row(&created);
    if delta_binding(&created).is_none() {
        return Err(CanonicalObjectError::refused(DELTA_INVALID));
    }
    sqlx::query(
        r#"INSERT INTO "StorageObjectDependency" (id, "dependentObjectId", "baseObjectId", "chainLength", "createdAt")
           VALUES ($1, $2, $3, $4, $5)"#,
    )
    .bind(row_id())
    .bind(&created.id)
    .bind(&base.id)
    .bind(chain as i32)
    .bind(at)
    .execute(&mut *tx)
    .await?;
    record_storage_audit_and_outbox(
        &mut tx,
        &created,
        context,
        StorageAuditEvent {
            event_type: "storage.object.registered",
            previous_state: json!({}),
            current_state: pending_state(),
            reason_reference: None,
            outbox_payload: None,
            idempotency_key: format!("storage:{}:registered", created.public_id),
        },
    )
    .await?;
    tx.commit().await?;

    let verified: CanonicalObjectResult<StorageObjectRecord> = async {
        let stored = storage
            .put_object(PutObject {
                key: delta_key.clone(),
                body: bytes::Bytes::from(encrypted.stored_bytes.clone()),
                content_type: "application/octet-stream".to_owned(),
                cache_control: Some("private, no-store".to_owned()),
            })
            .await?;
        if stored.size != encrypted.stored_bytes.len() as u64
            || stored.sha256.as_deref() != Some(encrypted.ciphertext_sha256.as_str())
        {
            return Err(CanonicalObjectError::refused(
                "Canonical object write parity verification failed.",
            ));
        }
        let remote = storage.get_object(&delta_key).await?;
        if sha256_hex(&remote.body) != encrypted.ciphertext_sha256 {
            return Err(CanonicalObjectError::refused(CIPHERTEXT_CHECKSUM));
        }
        let plaintext = decrypt_object_bytes_json(
            &remote.body,
            &encrypted.plaintext_sha256,
            encrypted.metadata.as_ref(),
            encrypted.wrapped_key_base64.as_deref(),
            &context_value,
            service.as_deref(),
        )
        .await
        .map_err(|error| CanonicalObjectError::Refused(error.0))?;
        if plaintext != input.delta {
            return Err(CanonicalObjectError::refused(
                "Canonical object plaintext parity verification failed.",
            ));
        }
        let mut tx = state.pool.begin().await?;
        let updated = sqlx::query(&format!(
            r#"UPDATE "StorageObject" SET "providerEtag" = $2, "storageStatus" = '{DELTA_STATUS}', "verificationStatus" = 'verified',
                 "lastPurgeErrorCode" = NULL, "updatedAt" = $3 WHERE id = $1 RETURNING {RECORD_COLUMNS}"#
        ))
        .bind(&created.id)
        .bind(stored.etag.as_deref())
        .bind(now())
        .fetch_one(&mut *tx)
        .await?;
        let updated = StorageObjectRecord::from_row(&updated);
        record_storage_audit_and_outbox(
            &mut tx,
            &updated,
            context,
            StorageAuditEvent {
                event_type: "storage.object.verified",
                previous_state: pending_state(),
                current_state: json!({
                    "storageStatus": updated.storage_status,
                    "verificationStatus": updated.verification_status,
                    "plaintextSha256": updated.plaintext_sha256,
                    "deltaOf": base.public_id,
                }),
                reason_reference: None,
                outbox_payload: None,
                idempotency_key: format!("storage:{}:verified", updated.public_id),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(updated)
    }
    .await;

    match verified {
        Ok(updated) => Ok(updated),
        Err(error) => {
            let mut tx = state.pool.begin().await?;
            let failed = sqlx::query(&format!(
                r#"UPDATE "StorageObject" SET "storageStatus" = 'degraded', "verificationStatus" = 'failed', "updatedAt" = $2
                   WHERE id = $1 RETURNING {RECORD_COLUMNS}"#
            ))
            .bind(&created.id)
            .bind(now())
            .fetch_one(&mut *tx)
            .await?;
            let failed = StorageObjectRecord::from_row(&failed);
            // A failed delta needs no base.
            sqlx::query(r#"DELETE FROM "StorageObjectDependency" WHERE "dependentObjectId" = $1"#)
                .bind(&created.id)
                .execute(&mut *tx)
                .await?;
            record_storage_audit_and_outbox(
                &mut tx,
                &failed,
                context,
                StorageAuditEvent {
                    event_type: "storage.object.write_failed",
                    previous_state: pending_state(),
                    current_state: json!({ "storageStatus": "degraded", "verificationStatus": "failed" }),
                    reason_reference: None,
                    outbox_payload: None,
                    idempotency_key: format!("storage:{}:write_failed", failed.public_id),
                },
            )
            .await?;
            tx.commit().await?;
            let _ = storage.delete_object(&delta_key).await;
            Err(error)
        }
    }
}
