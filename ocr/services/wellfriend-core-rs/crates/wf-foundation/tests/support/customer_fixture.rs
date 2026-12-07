//! Rows for the transaction-level Admin writer tests (RC2-23): a customer
//! with their personal tenant and the records the private Admin commands
//! change. Included by path from the tests of `wf-foundation`,
//! `wf-fill-sign` and `wf-documents`, so every crate builds the same rows.
//! Every id embeds the caller's `key`.

#![allow(dead_code)]

use chrono::NaiveDateTime;
use serde_json::json;
use sqlx::PgConnection;

pub const VERSION: &str = "2020-01-02T03:04:05.678Z";
pub const OWNER_EMAIL: &str = "demisuga01@gmail.com";

pub fn at(text: &str) -> NaiveDateTime {
    wf_foundation::js::parse_iso_datetime(text).unwrap()
}

pub fn unique(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        &uuid::Uuid::new_v4().simple().to_string()[..20]
    )
}

/// A customer and their personal tenant.
#[derive(Debug, Clone)]
pub struct Customer {
    pub key: String,
    pub user_id: String,
    pub organisation_id: String,
    pub workspace_id: String,
    pub membership_id: String,
    /// A separate user acting as the owner (audit and evidence actors are
    /// foreign keys to `User`).
    pub actor_id: String,
}

pub async fn user(conn: &mut PgConnection, id: &str, role: &str) {
    sqlx::query(
        r#"INSERT INTO "User" (id, email, "emailVerified", "loginOtpRequired", role, plan, "updatedAt", "createdAt",
             "termsAgreedAt", "termsVersion", "privacyAgreedAt", "privacyVersion", name)
           VALUES ($1, $2, true, false, $3, 'FREE', $4, $4, $4, '2026-10-27', $4, '2026-10-27', 'Fixture Customer')"#,
    )
    .bind(id)
    .bind(format!("{id}@example.com"))
    .bind(role)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
}

/// A `user`-role customer, their personal organisation (owned and personal),
/// its default workspace and their owner membership.
pub async fn customer(conn: &mut PgConnection, key: &str) -> Customer {
    let user_id = format!("{key}u");
    user(conn, &user_id, "user").await;
    let actor_id = format!("{key}x");
    user(conn, &actor_id, "owner").await;
    let organisation_id = format!("{key}o");
    let workspace_id = format!("{key}w");
    let membership_id = format!("{key}m");
    let created = at(VERSION);
    sqlx::query(
        r#"INSERT INTO "Organisation" (id, "publicId", name, kind, "ownerUserId", "personalOwnerUserId", status, "createdAt", "updatedAt")
           VALUES ($1, $2, 'Fixture organisation', 'personal', $3, $3, 'active', $4, $4)"#,
    )
    .bind(&organisation_id)
    .bind(format!("org_{key}"))
    .bind(&user_id)
    .bind(created)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "Workspace" (id, "publicId", "organisationId", name, status, "isDefault", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 'Personal workspace', 'active', true, $4, $4)"#,
    )
    .bind(&workspace_id)
    .bind(format!("ws_{key}"))
    .bind(&organisation_id)
    .bind(created)
    .execute(&mut *conn)
    .await
    .unwrap();
    membership(conn, &membership_id, &organisation_id, &user_id, "owner").await;
    Customer {
        key: key.to_owned(),
        user_id,
        organisation_id,
        workspace_id,
        membership_id,
        actor_id,
    }
}

pub async fn membership(
    conn: &mut PgConnection,
    id: &str,
    organisation_id: &str,
    user_id: &str,
    role: &str,
) {
    sqlx::query(
        r#"INSERT INTO "Membership" (id, "organisationId", "userId", status, "membershipRole", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 'active', $4, $5, $5)"#,
    )
    .bind(id)
    .bind(organisation_id)
    .bind(user_id)
    .bind(role)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
}

/// Another user's membership in the customer's organisation.
pub async fn member(conn: &mut PgConnection, customer: &Customer, suffix: &str) -> String {
    let user_id = format!("{}{suffix}u", customer.key);
    user(conn, &user_id, "user").await;
    let id = format!("{}{suffix}m", customer.key);
    membership(conn, &id, &customer.organisation_id, &user_id, "member").await;
    id
}

/// A storage object of the customer's tenant (`owner_user` makes the
/// customer its owner principal).
pub async fn storage_object(
    conn: &mut PgConnection,
    customer: &Customer,
    suffix: &str,
    retain_until: Option<NaiveDateTime>,
    deletion_state: &str,
) -> String {
    let id = format!("{}{suffix}s", customer.key);
    sqlx::query(
        r#"INSERT INTO "StorageObject" (id, "publicId", "organisationId", "workspaceId", "ownerPrincipalType", "ownerPrincipalId",
             "logicalPurpose", "resourceType", "resourceId", provider, bucket, "providerKey", "regionProfile", "objectNamespace",
             "mimeType", "sizeBytes", "plaintextSha256", "ciphertextSha256", "encryptionMode", "retentionProfile", "createdBy",
             "retainUntil", "deletionState", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'USER', $5, 'document_version', 'Fixture', $1, 'local', 'fixture', $1, 'local', 'fixture',
             'application/pdf', 10, $6, $6, 'none', 'standard', $5, $7, $8, $9, $9)"#,
    )
    .bind(&id)
    .bind(format!("obj_{id}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(&customer.user_id)
    .bind("0".repeat(64))
    .bind(retain_until)
    .bind(deletion_state)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

/// A document of the customer's tenant with one current version: `(document, version)`.
pub async fn document(
    conn: &mut PgConnection,
    customer: &Customer,
    suffix: &str,
) -> (String, String) {
    let object = storage_object(conn, customer, &format!("{suffix}d"), None, "ACTIVE").await;
    let id = format!("{}{suffix}d", customer.key);
    let version = format!("{}{suffix}v", customer.key);
    sqlx::query(
        r#"INSERT INTO "Document" (id, "publicId", "organisationId", "workspaceId", title, "retentionProfile", "sourceSystem",
             "sourceRecordType", "sourceRecordId", "createdByType", "createdById", "ownerUserId", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'Fixture title', 'standard', 'fixture', 'fixture', $1, 'USER', $5, $5, $6, $6)"#,
    )
    .bind(&id)
    .bind(format!("doc_{id}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(&customer.user_id)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "DocumentVersion" (id, "publicId", "documentId", "versionNumber", "storageObjectId", operation, "mimeType",
             "sizeBytes", sha256, "validationState", "sourceSystem", "sourceRecordType", "sourceRecordId", "createdByType", "createdById", "createdAt")
           VALUES ($1, $2, $3, 1, $4, 'UPLOAD', 'application/pdf', 10, $5, 'VALID', 'fixture', 'fixture', $1, 'USER', $6, $7)"#,
    )
    .bind(&version)
    .bind(format!("dv_{version}"))
    .bind(&id)
    .bind(&object)
    .bind("0".repeat(64))
    .bind(&customer.user_id)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(r#"UPDATE "Document" SET "currentVersionId" = $2, "updatedAt" = $3 WHERE id = $1"#)
        .bind(&id)
        .bind(&version)
        .bind(at(VERSION))
        .execute(&mut *conn)
        .await
        .unwrap();
    (id, version)
}

pub async fn annotation(
    conn: &mut PgConnection,
    customer: &Customer,
    (document, version): (&str, &str),
    suffix: &str,
    status: &str,
) -> String {
    let id = format!("{}{suffix}a", customer.key);
    sqlx::query(
        r#"INSERT INTO "Annotation" (id, "publicId", "organisationId", "workspaceId", "documentId", "documentVersionId", "pageNumber",
             "annotationType", geometry, "authorPrincipalType", "authorPrincipalId", "creationIdempotencyKey", status, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, 1, 'COMMENT', $7, 'USER', $8, $1, $9, $10, $10)"#,
    )
    .bind(&id)
    .bind(format!("ann_{id}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(document)
    .bind(version)
    .bind(json!({ "x": 0.1, "y": 0.1, "width": 0.2, "height": 0.1 }))
    .bind(&customer.user_id)
    .bind(status)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

pub async fn form(
    conn: &mut PgConnection,
    customer: &Customer,
    (document, version): (&str, &str),
    suffix: &str,
    status: &str,
) -> String {
    let id = format!("{}{suffix}f", customer.key);
    sqlx::query(
        r#"INSERT INTO "FormDefinition" (id, "publicId", "organisationId", "workspaceId", "documentId", "documentVersionId", "schemaVersion",
             "createdByType", "createdById", "creationIdempotencyKey", status, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, 1, 'USER', $7, $1, $8, $9, $9)"#,
    )
    .bind(&id)
    .bind(format!("frm_{id}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(document)
    .bind(version)
    .bind(&customer.user_id)
    .bind(status)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

pub async fn webhook_endpoint(
    conn: &mut PgConnection,
    customer: &Customer,
    suffix: &str,
    status: &str,
) -> String {
    let id = format!("{}{suffix}e", customer.key);
    sqlx::query(
        r#"INSERT INTO "WebhookEndpoint" (id, "publicId", "organisationId", "workspaceId", "creationIdempotencyKey", url, "eventFilters",
             "createdBy", status, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $1, 'https://hooks.example.com/fixture', '[]', $5, $6, $7, $7)"#,
    )
    .bind(&id)
    .bind(format!("whe_{id}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(&customer.user_id)
    .bind(status)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

/// A delivery of a fresh domain event to `endpoint` at `generation`.
pub async fn delivery(
    conn: &mut PgConnection,
    customer: &Customer,
    endpoint: &str,
    suffix: &str,
    status: &str,
) -> String {
    let event = format!("{}{suffix}ev", customer.key);
    sqlx::query(
        r#"INSERT INTO "DomainEventOutbox" (id, "publicId", "organisationId", "workspaceId", "aggregateType", "aggregateId", "eventType",
             "schemaVersion", payload, "idempotencyKey", "createdAt", "updatedAt", "availableAt")
           VALUES ($1, $2, $3, $4, 'Document', 'doc_fixture', 'com.wellfriend.document.created.v1', '1', '{}', $1, $5, $5, $5)"#,
    )
    .bind(&event)
    .bind(format!("evt_{event}"))
    .bind(&customer.organisation_id)
    .bind(&customer.workspace_id)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    let id = format!("{}{suffix}dl", customer.key);
    sqlx::query(
        r#"INSERT INTO "WebhookDelivery" (id, "publicId", "endpointId", "domainEventId", "eventPublicId", "eventType", body, "bodySha256",
             status, attempts, "maximumAttempts", "resourceRevision", "resourceSequence", "orderingKey", "createdAt", "updatedAt", "nextAttemptAt")
           VALUES ($1, $2, $3, $4, $5, 'com.wellfriend.document.created.v1', $6, $7, $8, 3, 8, 2, 7, 'order-key', $9, $9, $9)"#,
    )
    .bind(&id)
    .bind(format!("whdel_{id}"))
    .bind(endpoint)
    .bind(&event)
    .bind(format!("evt_{event}"))
    .bind(json!({ "type": "fixture", "data": { "n": 1 } }))
    .bind("1".repeat(64))
    .bind(status)
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

/// The `ToolConfig` of `slug` in a known state (shared across tests: upserted).
pub async fn tool_config(
    conn: &mut PgConnection,
    slug: &str,
    enabled: bool,
    maintenance: bool,
    archived: bool,
) -> String {
    sqlx::query_scalar(
        r#"INSERT INTO "ToolConfig" (id, "toolSlug", "canonicalToolSlug", "displayName", category, enabled, "maintenanceMode",
             "maintenanceMessage", "archivedAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $2, $2, 'pdf', $3, $4, NULL, $5, $6, $6)
           ON CONFLICT ("toolSlug") DO UPDATE SET enabled = $3, "maintenanceMode" = $4, "maintenanceMessage" = NULL,
             "archivedAt" = $5, "updatedAt" = $6, "updatedById" = NULL
           RETURNING id"#,
    )
    .bind(format!("tc_{slug}"))
    .bind(slug)
    .bind(enabled)
    .bind(maintenance)
    .bind(archived.then(|| at(VERSION)))
    .bind(at(VERSION))
    .fetch_one(&mut *conn)
    .await
    .unwrap()
}

/// A live override of the customer for `slug`, created `minutes_ago`.
pub async fn tool_override(
    conn: &mut PgConnection,
    customer: &Customer,
    suffix: &str,
    slug: &str,
    mode: &str,
    daily_limit: Option<i32>,
    minutes_ago: i64,
) -> String {
    let id = format!("{}{suffix}t", customer.key);
    let created = wf_foundation::time::now() - chrono::Duration::minutes(minutes_ago);
    sqlx::query(
        r#"INSERT INTO "UserToolOverride" (id, "userId", "toolSlug", mode, reason, "dailyLimit", "maxPages", "startsAt", active, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'Fixture override for tests', $5, 40, $6, true, $6, $6)"#,
    )
    .bind(&id)
    .bind(&customer.user_id)
    .bind(slug)
    .bind(mode)
    .bind(daily_limit)
    .bind(created)
    .execute(&mut *conn)
    .await
    .unwrap();
    id
}

/// A tool job of the customer: `(id, publicJobId)`.
pub async fn tool_job(
    conn: &mut PgConnection,
    customer: &Customer,
    suffix: &str,
    tool: &str,
    status: &str,
    expires_in_hours: i64,
) -> (String, String) {
    let id = format!("{}{suffix}j", customer.key);
    let public = format!("job_{id}");
    sqlx::query(
        r#"INSERT INTO "ToolJob" (id, "publicJobId", "toolId", status, "userId", "expiresAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $7)"#,
    )
    .bind(&id)
    .bind(&public)
    .bind(tool)
    .bind(status)
    .bind(&customer.user_id)
    .bind(wf_foundation::time::now() + chrono::Duration::hours(expires_in_hours))
    .bind(at(VERSION))
    .execute(&mut *conn)
    .await
    .unwrap();
    (id, public)
}
