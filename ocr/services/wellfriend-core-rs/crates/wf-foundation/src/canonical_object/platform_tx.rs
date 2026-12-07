//! The `StorageObject` retention write of the private Admin platform
//! commands, on the caller's transaction (RC3-20, QF-2086):
//! `document-resource` on `storage` (`runPlatformDocumentOperation` in
//! `src/backend/application/platform-workspaces/document-resources.ts`).
//! `wf_foundation::canonical_object` is the Rust writer of `StorageObject`;
//! the write is the one guarded retention update ([`write_retain_until`])
//! the Customer 360 `extend-retention` action uses too, followed by
//! `recordStorageAuditAndOutbox` ([`super::record_storage_audit_and_outbox`]).

use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use super::{
    RECORD_COLUMNS, StorageAuditEvent, StorageObjectRecord, record_storage_audit_and_outbox,
};
use crate::admin_tx::{AdminTxError, AdminTxResult};
use crate::time::iso;

/// The one guarded `retainUntil` write: only while `retainUntil`, the legal
/// hold and `deletionState = ACTIVE` are as read; Prisma's `updatedAt` is
/// stamped. Returns the rows changed.
pub(crate) async fn write_retain_until(
    conn: &mut PgConnection,
    storage_object_id: &str,
    expected_retain_until: Option<NaiveDateTime>,
    legal_hold_state: &str,
    until: NaiveDateTime,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        r#"UPDATE "StorageObject" SET "retainUntil" = $4, "updatedAt" = $5
           WHERE id = $1 AND "retainUntil" IS NOT DISTINCT FROM $2 AND "legalHoldState" = $3 AND "deletionState" = 'ACTIVE'"#,
    )
    .bind(storage_object_id)
    .bind(expected_retain_until)
    .bind(legal_hold_state)
    .bind(until)
    .bind(crate::time::now())
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// The command fields the extension records.
pub struct RetentionExtension<'a> {
    pub storage_object_id: &'a str,
    /// `input.days` (1–3650 when present).
    pub days: Option<i64>,
    pub actor_id: &'a str,
    pub request_id: &'a str,
    pub reason: &'a str,
    /// The command's `now`.
    pub now: NaiveDateTime,
}

/// `storageObject.findUniqueOrThrow({ where: { id } })`; `Ok(false)` where
/// the TypeScript refuses (`PlatformDocumentError`: no `days`, or a
/// `deletionState` other than `ACTIVE`); otherwise `retainUntil =
/// max(now, retainUntil) + days`, then the `storage.retention_extended`
/// audit event and outbox row (`idempotencyKey: platform-document:<requestId>`).
pub async fn extend_retention_tx(
    conn: &mut PgConnection,
    input: &RetentionExtension<'_>,
) -> AdminTxResult<bool> {
    let row = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS}, "retainUntil", "legalHoldState" FROM "StorageObject" WHERE id = $1"#
    ))
    .bind(input.storage_object_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Err(AdminTxError::Unexpected("No StorageObject found".into()));
    };
    let record = StorageObjectRecord::from_row(&row);
    let Some(days) = input.days.filter(|_| record.deletion_state == "ACTIVE") else {
        return Ok(false);
    };
    let retain_until: Option<NaiveDateTime> = row.get("retainUntil");
    let legal_hold: String = row.get("legalHoldState");
    // `Math.max(now, retainUntil ?? 0) + days * 86400000`.
    let base = retain_until.map_or(input.now, |current| current.max(input.now));
    let until = base + chrono::Duration::days(days);
    if write_retain_until(conn, &record.id, retain_until, &legal_hold, until).await? != 1 {
        return Err(AdminTxError::Unexpected("No StorageObject found".into()));
    }
    let Value::Object(context) = json!({
        "organisationId": record.organisation_id,
        "workspaceId": record.workspace_id,
        "actorType": "user",
        "actorId": input.actor_id,
        "policyDecisionId": null,
        "requestId": input.request_id,
        "traceId": input.request_id,
        "spanId": input.request_id,
    }) else {
        unreachable!("an object literal")
    };
    record_storage_audit_and_outbox(
        conn,
        &record,
        &context,
        StorageAuditEvent {
            event_type: "storage.retention_extended",
            previous_state: json!({ "retainUntil": retain_until.map(iso), "legalHoldState": legal_hold }),
            current_state: json!({ "retainUntil": iso(until), "legalHoldState": legal_hold }),
            reason_reference: Some(input.reason),
            outbox_payload: None,
            idempotency_key: format!("platform-document:{}", input.request_id),
        },
    )
    .await?;
    Ok(true)
}
