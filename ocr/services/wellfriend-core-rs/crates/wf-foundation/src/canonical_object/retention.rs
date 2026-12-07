//! `purgeObjectForAccountErasure` and the verified purge it shares
//! (`executeVerifiedPurge`) from `src/backend/application/storage/retention-deletion.ts`.
//!
//! The erasure path is the module's only runtime caller
//! (`src/lib/privacy/document-erasure.ts`, Session 1's account erasure). The
//! interactive legal-hold, deletion-request, approval and privileged purge
//! commands of the same file have no runtime caller (only the Phase 1B
//! rehearsal scripts) and stay TypeScript.
//!
//! `extend_customer_retention_tx` is the Customer 360 `extend-retention`
//! writer Session 3's command transaction joins (RC2-23).
//!
//! Like the canonical store, Rust records no storage metrics
//! (`observeStorageOperation`); a failed provider delete is logged as the same
//! `object_storage_operation_failed` event.

use chrono::NaiveDateTime;
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};

use super::{
    CanonicalObjectError, CanonicalObjectResult, CanonicalStorageConfig, RECORD_COLUMNS,
    StorageAuditEvent, StorageObjectRecord, record_storage_audit_and_outbox,
};
use crate::canonical_evidence::sha256_hex;
use crate::storage::ObjectStorage;
use crate::time::{iso, now};

/// `AccountErasurePurgeOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountErasurePurgeOutcome {
    Purged,
    LegalHold,
    RetentionPending,
}

impl AccountErasurePurgeOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Purged => "purged",
            Self::LegalHold => "legal_hold",
            Self::RetentionPending => "retention_pending",
        }
    }
}

/// `purgeObjectForAccountErasure` input.
pub struct AccountErasurePurge<'a> {
    pub storage: &'a dyn ObjectStorage,
    pub config: &'a CanonicalStorageConfig,
    pub storage_object_id: &'a str,
    pub deletion_request_id: &'a str,
    pub now: Option<NaiveDateTime>,
    pub verify_tool_file_absence: bool,
}

/// The record plus the retention columns the purge reads.
struct PurgeRecord {
    record: StorageObjectRecord,
    legal_hold_state: String,
    retain_until: Option<NaiveDateTime>,
    purge_attempts: i32,
    deletion_request_id: Option<String>,
}

async fn load(pool: &PgPool, id: &str) -> Result<Option<PurgeRecord>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS}, "legalHoldState", "retainUntil", "purgeAttempts", "deletionRequestId" FROM "StorageObject" WHERE id = $1"#
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| PurgeRecord {
        record: StorageObjectRecord::from_row(&row),
        legal_hold_state: row.get("legalHoldState"),
        retain_until: row.get("retainUntil"),
        purge_attempts: row.get("purgeAttempts"),
        deletion_request_id: row.get("deletionRequestId"),
    }))
}

/// A value bound after the row id and `updatedAt` (`$3`, `$4`, …).
enum Bind {
    Text(String),
    Time(NaiveDateTime),
    Json(Value),
}

/// `UPDATE … RETURNING` the record columns and `purgeAttempts`; Prisma's
/// `update` also stamps `updatedAt`.
async fn update(
    tx: &mut sqlx::PgConnection,
    id: &str,
    set: &str,
    binds: Vec<Bind>,
) -> Result<(StorageObjectRecord, i32), sqlx::Error> {
    let sql = format!(
        r#"UPDATE "StorageObject" SET {set}, "updatedAt" = $2 WHERE id = $1 RETURNING {RECORD_COLUMNS}, "purgeAttempts""#
    );
    let mut query = sqlx::query(&sql).bind(id).bind(now());
    for value in binds {
        query = match value {
            Bind::Text(value) => query.bind(value),
            Bind::Time(value) => query.bind(value),
            Bind::Json(value) => query.bind(value),
        };
    }
    let row = query.fetch_one(&mut *tx).await?;
    Ok((
        StorageObjectRecord::from_row(&row),
        row.get("purgeAttempts"),
    ))
}

/// The `StorageOperationContext` the erasure path builds.
fn erasure_context(record: &StorageObjectRecord, deletion_request_id: &str) -> Map<String, Value> {
    let Value::Object(context) = json!({
        "requestId": deletion_request_id,
        "traceId": deletion_request_id,
        "spanId": record.public_id,
        "organisationId": record.organisation_id,
        "workspaceId": record.workspace_id,
        "actorType": "system",
        "actorId": "account-erasure",
        "policyDecisionId": null,
    }) else {
        unreachable!("object literal")
    };
    context
}

/// `purgeObjectForAccountErasure(input)`: legal holds and unexpired retention
/// are reported, never overridden; anything else is approved under the
/// deletion request and purged with the verified purge.
pub async fn purge_object_for_account_erasure(
    pool: &PgPool,
    input: AccountErasurePurge<'_>,
) -> CanonicalObjectResult<AccountErasurePurgeOutcome> {
    let at = input.now.unwrap_or_else(now);
    let Some(current) = load(pool, input.storage_object_id).await? else {
        return Err(CanonicalObjectError::refused(
            "Canonical storage object was not found.",
        ));
    };
    if current.record.deletion_state == "PURGED" {
        return Ok(AccountErasurePurgeOutcome::Purged);
    }
    if current.legal_hold_state == "held" {
        return Ok(AccountErasurePurgeOutcome::LegalHold);
    }
    if current.retain_until.is_some_and(|until| until > at) {
        return Ok(AccountErasurePurgeOutcome::RetentionPending);
    }
    let record = &current.record;
    if input.verify_tool_file_absence {
        // Go writes this compatibility identity for a ToolFile on the tools
        // store. It omits the physical bucket and region. Only verify absence
        // on the explicitly configured tools backend; never delete via alias.
        let has_authority = record.resource_type == "ToolFile"
            && record.bucket == "tool-file-authority"
            && record.region_profile == "local"
            && record.provider == input.config.provider
            && record.encryption_mode == "none"
            && record.encryption_metadata["authority"] == "ToolFile"
            && record.encryption_metadata["storagePathReference"] == record.resource_id
            && !record.object_namespace.is_empty()
            && record.provider_key.starts_with(&format!("{}/", record.object_namespace))
            && current.deletion_request_id.as_deref() == Some(input.deletion_request_id);
        if !has_authority || sqlx::query_scalar::<_, bool>(
            r#"SELECT EXISTS (SELECT 1 FROM "ToolFile" WHERE id = $1)"#,
        ).bind(&record.resource_id).fetch_one(pool).await? {
            return Err(CanonicalObjectError::refused("Tool-file authority is not eligible for absence verification."));
        }
        if input.storage.head_object(&record.provider_key).await?.is_some() {
            return Err(CanonicalObjectError::refused("Tool-file bytes remain on the configured tools backend."));
        }
    } else if !input.config.matches_identity(&record.provider, &record.bucket, &record.region_profile) {
        return Err(CanonicalObjectError::refused(
            "Canonical object provider identity does not match the configured storage.",
        ));
    }
    let context = erasure_context(&current.record, input.deletion_request_id);
    let approved = if current.record.deletion_state == "PURGE_FAILED" {
        (current.record, current.purge_attempts)
    } else {
        let mut tx = pool.begin().await?;
        let (updated, attempts) = update(
            &mut tx,
            &current.record.id,
            r#""deletionState" = 'DELETION_APPROVED', "deletionRequestId" = $3, "deletionApprovalId" = $3"#,
            vec![Bind::Text(input.deletion_request_id.to_owned())],
        )
        .await?;
        record_storage_audit_and_outbox(
            &mut tx,
            &updated,
            &context,
            StorageAuditEvent {
                event_type: "storage.deletion.approved",
                previous_state: json!({ "deletionState": current.record.deletion_state }),
                current_state: json!({ "deletionState": updated.deletion_state }),
                reason_reference: Some("account_erasure"),
                outbox_payload: None,
                idempotency_key: format!(
                    "storage:{}:account-erasure:{}",
                    updated.public_id, input.deletion_request_id
                ),
            },
        )
        .await?;
        tx.commit().await?;
        (updated, attempts)
    };
    execute_verified_purge(pool, &approved.0, input.storage, input.config, &context, at, input.verify_tool_file_absence).await?;
    Ok(AccountErasurePurgeOutcome::Purged)
}

/// `executeVerifiedPurge`: verify the exact approved bytes, delete, prove the
/// object is gone, then tombstone. A failure leaves `PURGE_FAILED` for a
/// retry and returns the failure.
async fn execute_verified_purge(
    pool: &PgPool,
    current: &StorageObjectRecord,
    storage: &dyn ObjectStorage,
    config: &CanonicalStorageConfig,
    context: &Map<String, Value>,
    at: NaiveDateTime,
    verify_absence_only: bool,
) -> CanonicalObjectResult<StorageObjectRecord> {
    let mut tx = pool.begin().await?;
    let (purging, attempts) = update(
        &mut tx,
        &current.id,
        r#""deletionState" = 'PURGING', "purgeAttempts" = "purgeAttempts" + 1, "lastPurgeErrorCode" = NULL"#,
        Vec::new(),
    )
    .await?;
    record_storage_audit_and_outbox(
        &mut tx,
        &purging,
        context,
        StorageAuditEvent {
            event_type: "storage.purge.started",
            previous_state: json!({ "deletionState": current.deletion_state }),
            current_state: json!({ "deletionState": purging.deletion_state }),
            reason_reference: None,
            outbox_payload: None,
            idempotency_key: format!("storage:{}:purge:{attempts}:started", purging.public_id),
        },
    )
    .await?;
    tx.commit().await?;

    match provider_purge(&purging, storage, config, context, verify_absence_only).await {
        Ok(()) => {
            let mut tx = pool.begin().await?;
            let tombstone = json!({
                "storageObjectId": purging.public_id,
                "provider": purging.provider,
                "plaintextSha256": purging.plaintext_sha256,
                "purgedAt": iso(at),
            });
            let (updated, _) = update(
                &mut tx,
                &purging.id,
                r#""deletionState" = 'PURGED', "storageStatus" = 'purged', "purgedAt" = $3, "lastPurgeErrorCode" = NULL, tombstone = $4"#,
                vec![Bind::Time(at), Bind::Json(tombstone)],
            )
            .await?;
            sqlx::query(crate::storage::stitched::RELEASE_DEPENDENCY_SQL)
                .bind(&purging.id)
                .execute(&mut *tx)
                .await?;
            record_storage_audit_and_outbox(
                &mut tx,
                &updated,
                context,
                StorageAuditEvent {
                    event_type: "storage.purge.completed",
                    previous_state: json!({ "deletionState": "PURGING" }),
                    current_state: json!({ "deletionState": "PURGED", "purgedAt": iso(at) }),
                    reason_reference: None,
                    outbox_payload: None,
                    idempotency_key: format!("storage:{}:purge:completed", updated.public_id),
                },
            )
            .await?;
            tx.commit().await?;
            Ok(updated)
        }
        Err(error) => {
            let mut tx = pool.begin().await?;
            let (updated, attempts) = update(
                &mut tx,
                &purging.id,
                r#""deletionState" = 'PURGE_FAILED', "lastPurgeErrorCode" = 'STORAGE_PROVIDER_DELETE_FAILED'"#,
                Vec::new(),
            )
            .await?;
            record_storage_audit_and_outbox(
                &mut tx,
                &updated,
                context,
                StorageAuditEvent {
                    event_type: "storage.purge.failed",
                    previous_state: json!({ "deletionState": "PURGING" }),
                    current_state: json!({ "deletionState": "PURGE_FAILED" }),
                    reason_reference: None,
                    outbox_payload: None,
                    idempotency_key: format!(
                        "storage:{}:purge:{attempts}:failed",
                        updated.public_id
                    ),
                },
            )
            .await?;
            tx.commit().await?;
            Err(error)
        }
    }
}

/// The provider half of `executeVerifiedPurge`'s `try` block.
async fn provider_purge(
    purging: &StorageObjectRecord,
    storage: &dyn ObjectStorage,
    config: &CanonicalStorageConfig,
    context: &Map<String, Value>,
    verify_absence_only: bool,
) -> CanonicalObjectResult<()> {
    if let Some(head) = storage.head_object(&purging.provider_key).await? {
        if verify_absence_only {
            return Err(CanonicalObjectError::refused("Tool-file bytes remain on the configured tools backend."));
        }
        if i128::from(head.size) != i128::from(purging.size_bytes) {
            return Err(CanonicalObjectError::refused(
                "Provider object size does not match approved deletion metadata.",
            ));
        }
        let provider_sha = match head.sha256 {
            Some(sha) => sha,
            None => sha256_hex(&storage.get_object(&purging.provider_key).await?.body),
        };
        if provider_sha != purging.ciphertext_sha256 {
            return Err(CanonicalObjectError::refused(
                "Provider object checksum does not match approved deletion metadata.",
            ));
        }
        if let Err(error) = storage.delete_object(&purging.provider_key).await {
            let field = |key: &str| context.get(key).cloned().unwrap_or(Value::Null);
            tracing::error!(
                event = "object_storage_operation_failed",
                operation = "delete",
                request_id = %field("requestId"),
                trace_id = %field("traceId"),
                span_id = %field("spanId"),
                organisation_id = %purging.organisation_id,
                workspace_id = %purging.workspace_id,
                storage_object_id = %purging.public_id,
                provider = %config.provider,
                region_profile = config.region.as_deref().unwrap_or("local"),
                error = %error,
            );
            return Err(error.into());
        }
    }
    if storage.head_object(&purging.provider_key).await?.is_some() {
        return Err(CanonicalObjectError::refused(
            "Provider object remained visible after deletion.",
        ));
    }
    // QF-2525: a delta version's appended bytes live in its delta object.
    if let Some((key, size)) = crate::storage::stitched::delta_object(
        &purging.encryption_mode,
        &purging.encryption_metadata,
    ) {
        if let Some(head) = storage.head_object(&key).await? {
            if i128::from(head.size) != i128::from(size) {
                return Err(CanonicalObjectError::refused(
                    "Delta object size does not match approved deletion metadata.",
                ));
            }
            storage.delete_object(&key).await?;
        }
        if storage.head_object(&key).await?.is_some() {
            return Err(CanonicalObjectError::refused(
                "Delta object remained visible after deletion.",
            ));
        }
    }
    Ok(())
}

/// The Customer 360 `extend-retention` action (`resource-commands.ts`),
/// inside the caller's command transaction: an `ACTIVE` storage object the
/// customer owns (`ownerPrincipalType = USER` and their id, or their personal
/// organisation's) retained until the command's `now` plus `days` days. The
/// update is guarded by the read retention, legal hold and deletion state;
/// then `recordStorageAuditAndOutbox` (`customer360.retention.extended`,
/// idempotency key `customer360-storage:<requestId>`). Returns the audit
/// `previous` (the read row) and `resulting`
/// (`{ id, retainUntil, legalHoldState }`).
///
/// Refusals (`Customer360CommandError`, 409): `Active customer storage
/// object not found.`, `Retention cannot be shortened.`, `Retention changed
/// during confirmation.`.
#[allow(clippy::too_many_arguments)]
pub async fn extend_customer_retention_tx(
    conn: &mut sqlx::PgConnection,
    customer_user_id: &str,
    storage_object_id: &str,
    days: i64,
    actor_id: &str,
    request_id: &str,
    reason: &str,
    now: NaiveDateTime,
) -> crate::admin_tx::AdminTxResult<crate::admin_tx::ResourceChange> {
    use crate::admin_tx::{AdminTxError, ResourceChange};
    if !(1..=3650).contains(&days) {
        return Err(AdminTxError::Validation);
    }
    let row = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS}, "retainUntil", "legalHoldState" FROM "StorageObject" s
           WHERE s.id = $1 AND (("ownerPrincipalType" = 'USER' AND "ownerPrincipalId" = $2)
             OR EXISTS (SELECT 1 FROM "Organisation" o WHERE o.id = s."organisationId" AND o."personalOwnerUserId" = $2))
           LIMIT 1"#
    ))
    .bind(storage_object_id)
    .bind(customer_user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row.filter(|row| row.get::<String, _>("deletionState") == "ACTIVE") else {
        return Err(AdminTxError::customer360(
            "Active customer storage object not found.",
        ));
    };
    let record = StorageObjectRecord::from_row(&row);
    let retain_until: Option<NaiveDateTime> = row.get("retainUntil");
    let legal_hold: String = row.get("legalHoldState");
    let until = now + chrono::Duration::days(days);
    if retain_until.is_some_and(|current| until < current) {
        return Err(AdminTxError::customer360("Retention cannot be shortened."));
    }
    let changed =
        super::platform_tx::write_retain_until(conn, &record.id, retain_until, &legal_hold, until)
            .await?;
    if changed != 1 {
        return Err(AdminTxError::customer360(
            "Retention changed during confirmation.",
        ));
    }
    let Value::Object(context) = json!({
        "organisationId": record.organisation_id,
        "workspaceId": record.workspace_id,
        "actorType": "user",
        "actorId": actor_id,
        "policyDecisionId": null,
        "requestId": request_id,
        "traceId": request_id,
        "spanId": request_id,
    }) else {
        unreachable!("an object literal")
    };
    record_storage_audit_and_outbox(
        conn,
        &record,
        &context,
        StorageAuditEvent {
            event_type: "customer360.retention.extended",
            previous_state: json!({ "retainUntil": retain_until.map(iso), "legalHoldState": legal_hold }),
            current_state: json!({ "retainUntil": iso(until), "legalHoldState": legal_hold }),
            reason_reference: Some(reason),
            outbox_payload: None,
            idempotency_key: format!("customer360-storage:{request_id}"),
        },
    )
    .await?;
    Ok(ResourceChange {
        previous: json!({
            "id": record.id, "publicId": record.public_id, "organisationId": record.organisation_id,
            "workspaceId": record.workspace_id, "retainUntil": retain_until.map(iso),
            "legalHoldState": legal_hold, "deletionState": "ACTIVE",
        }),
        resulting: json!({ "id": record.id, "retainUntil": iso(until), "legalHoldState": legal_hold }),
    })
}
