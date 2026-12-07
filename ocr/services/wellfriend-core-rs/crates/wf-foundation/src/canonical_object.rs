//! The canonical object store: `writeCanonicalStorageObject` and
//! `readCanonicalStorageObject` (`src/backend/application/storage/canonical-object.ts`)
//! with `assertStoragePolicy` (`storage/policy.ts`), the opaque key scheme
//! (`storage/opaque-keys.ts`), the storage-object repository writes
//! (`repositories/storage/storage-object.repository.ts`) and
//! `readLegacyToolOutput` (`integrations/storage/legacy-tool-output.ts`).
//!
//! Domain crates call this module through thin adapters that keep their own
//! operation, configuration and error types. The operation context is the
//! TypeScript `StorageOperationContext` object as the caller built it; it is
//! persisted as `keyContext` and forwarded to the key service unchanged
//! (`wrap_data_key_json` / `unwrap_data_key_json`), so a stored context reaches
//! the key service with the digest it was wrapped under.
//!
//! Every refusal is the TypeScript `Error` message ([`CanonicalObjectError::Refused`]);
//! database and object-store failures keep their source error so callers map
//! them as before. Storage metrics (`observeStorageOperation`) are not
//! emitted by Rust.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::NaiveDateTime;
use rand::RngCore;
use serde_json::{Map, Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};

use crate::envelope::{
    EncryptedObjectBytes, EnvelopeEncryptionMetadata, STORAGE_OBJECT_NAMESPACES,
    SharedEnvelopeKeyService, decrypt_object_bytes_json, encrypt_object_bytes_json,
};
use crate::ids::{public_id, row_id};
use crate::policy::PolicyDecision;
use crate::state::AppState;
use crate::storage::{PutObject, SharedStorage, StorageError, stitched};
use crate::time::now;

pub mod delta;
pub mod platform_tx;
pub mod retention;

/// A canonical object store failure.
#[derive(Debug, thiserror::Error)]
pub enum CanonicalObjectError {
    /// An `Error` thrown by the TypeScript store (policy, configuration,
    /// registration, verification and envelope refusals), with its message.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl CanonicalObjectError {
    fn refused(message: impl Into<String>) -> Self {
        Self::Refused(message.into())
    }
}

pub type CanonicalObjectResult<T> = Result<T, CanonicalObjectError>;

const UNAVAILABLE: &str = "Canonical storage object is unavailable.";
const CIPHERTEXT_CHECKSUM: &str = "Canonical object ciphertext checksum verification failed.";

use crate::canonical_evidence::sha256_hex;

// ------------------------------------------------------------------ policy

/// The `StorageAuthorizedOperation.policy` fields `assertStoragePolicy` reads.
/// A `None` tenant id is the TypeScript `null`.
#[derive(Debug, Clone, Copy)]
pub struct StoragePolicy<'a> {
    pub allowed: bool,
    pub reason: &'a str,
    pub decision_id: &'a str,
    pub tenant_organisation_id: Option<&'a str>,
    pub tenant_workspace_id: Option<&'a str>,
}

impl<'a> From<&'a PolicyDecision> for StoragePolicy<'a> {
    fn from(policy: &'a PolicyDecision) -> Self {
        Self {
            allowed: policy.decision.allowed,
            reason: &policy.decision.reason,
            decision_id: &policy.decision.decision_id,
            tenant_organisation_id: policy.tenant.organisation_id.as_deref(),
            tenant_workspace_id: policy.tenant.workspace_id.as_deref(),
        }
    }
}

/// `StorageAuthorizedOperation`: the policy and the `StorageOperationContext`
/// object exactly as the caller built it.
#[derive(Debug, Clone, Copy)]
pub struct StorageAuthorizedOperation<'a> {
    pub policy: StoragePolicy<'a>,
    pub context: &'a Map<String, Value>,
}

impl StorageAuthorizedOperation<'_> {
    /// A context property when it is a string.
    pub fn context_str(&self, key: &str) -> Option<&str> {
        self.context.get(key).and_then(Value::as_str)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageAction {
    Read,
    Write,
    Delete,
}

/// `left === right` for a policy id (`None` is `null`) and a context property
/// (`None` is `undefined`).
fn strict_equals(policy: Option<&str>, context: Option<&Value>) -> bool {
    match (policy, context) {
        (Some(left), Some(Value::String(right))) => left == right,
        (None, Some(Value::Null)) => true,
        _ => false,
    }
}

/// `assertStoragePolicy(operation, action)`.
pub fn assert_storage_policy(
    operation: &StorageAuthorizedOperation<'_>,
    action: StorageAction,
) -> CanonicalObjectResult<()> {
    let policy = operation.policy;
    if !policy.allowed {
        return Err(CanonicalObjectError::Refused(format!(
            "Storage policy denied: {}",
            policy.reason
        )));
    }
    let context = operation.context;
    if !strict_equals(Some(policy.decision_id), context.get("policyDecisionId"))
        || !strict_equals(policy.tenant_organisation_id, context.get("organisationId"))
        || !strict_equals(policy.tenant_workspace_id, context.get("workspaceId"))
    {
        return Err(CanonicalObjectError::refused(
            "Storage policy context does not match the canonical tenant context.",
        ));
    }
    if action == StorageAction::Delete && operation.context_str("actorType") == Some("guest") {
        return Err(CanonicalObjectError::refused(
            "Guest principals cannot request canonical object deletion.",
        ));
    }
    Ok(())
}

// ------------------------------------------------------------------ keys

/// `createOpaqueObjectKey(namespace)`.
pub fn create_opaque_object_key(namespace: &str) -> CanonicalObjectResult<String> {
    if !STORAGE_OBJECT_NAMESPACES.contains(&namespace) {
        return Err(CanonicalObjectError::refused(
            "Storage object namespace is not registered.",
        ));
    }
    let mut shard = [0_u8; 2];
    let mut opaque = [0_u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut shard);
    rand::rngs::OsRng.fill_bytes(&mut opaque);
    Ok(format!(
        "{namespace}/{}/{}",
        hex::encode(shard),
        URL_SAFE_NO_PAD.encode(opaque)
    ))
}

/// `assertOpaqueObjectKey(key, namespace)`.
pub fn assert_opaque_object_key(key: String, namespace: &str) -> CanonicalObjectResult<String> {
    let lower = key.to_ascii_lowercase();
    if !key.starts_with(&format!("{namespace}/"))
        || key.starts_with('/')
        || key.contains('\\')
        || key
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || ["%2e", "%2f", "%5c"]
            .iter()
            .any(|encoded| lower.contains(encoded))
    {
        return Err(CanonicalObjectError::refused(
            "Storage object key is not a safe controlled namespace key.",
        ));
    }
    Ok(key)
}

// ------------------------------------------------------------------ configuration

/// The `ObjectStorageConfig` fields the canonical store reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalStorageConfig {
    pub provider: String,
    pub required: bool,
    pub bucket: Option<String>,
    pub region: Option<String>,
}

impl CanonicalStorageConfig {
    /// The storage identity must match before any provider operation.
    pub fn matches_identity(&self, provider: &str, bucket: &str, region: &str) -> bool {
        self.provider == provider
            && self.bucket.as_deref() == Some(bucket)
            && self.region.as_deref() == Some(region)
    }

    /// The provider, `required`, bucket and region rules of
    /// `readObjectStorageConfig(env)`: `vps_local` requires
    /// `WELLFRIEND_OBJECT_STORAGE_REQUIRED=true` and uses the `vps-local`
    /// bucket and region. (The remote-provider credential checks run where
    /// the object store itself is created.)
    pub fn from_environment<F>(env: F) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let trimmed = |name: &str| {
            env(name)
                .map(|value| crate::js::trim(&value).to_owned())
                .filter(|value| !value.is_empty())
        };
        let provider =
            trimmed("WELLFRIEND_OBJECT_STORAGE_PROVIDER").unwrap_or_else(|| "local".to_owned());
        if !["local", "bunny_s3", "s3_compatible", "vps_local"].contains(&provider.as_str()) {
            return Err("WELLFRIEND_OBJECT_STORAGE_PROVIDER must be local, bunny_s3, s3_compatible, or vps_local.".into());
        }
        let required = match env("WELLFRIEND_OBJECT_STORAGE_REQUIRED") {
            None => false,
            Some(value) if crate::js::trim(&value).is_empty() => false,
            Some(value) if value == "true" => true,
            Some(value) if value == "false" => false,
            Some(_) => {
                return Err("WELLFRIEND_OBJECT_STORAGE_REQUIRED must be true or false.".into());
            }
        };
        let (mut bucket, mut region) = (
            trimmed("WELLFRIEND_OBJECT_STORAGE_BUCKET"),
            trimmed("WELLFRIEND_OBJECT_STORAGE_REGION"),
        );
        if provider == "vps_local" {
            if !required {
                return Err(
                    "vps_local canonical storage requires WELLFRIEND_OBJECT_STORAGE_REQUIRED=true."
                        .into(),
                );
            }
            bucket = Some("vps-local".to_owned());
            region = Some("vps-local".to_owned());
        } else if provider == "local" && required {
            return Err("WELLFRIEND_OBJECT_STORAGE_REQUIRED=true requires provider bunny_s3, s3_compatible, or vps_local.".into());
        }
        Ok(Self {
            provider,
            required,
            bucket,
            region,
        })
    }

    /// `isRequiredCanonicalObjectStorage(config)`.
    pub fn is_required_canonical(&self) -> bool {
        self.required && self.provider != "local"
    }

    fn target(&self) -> Option<(&str, &str)> {
        let bucket = self.bucket.as_deref().filter(|v| !v.is_empty())?;
        let region = self.region.as_deref().filter(|v| !v.is_empty())?;
        self.is_required_canonical().then_some((bucket, region))
    }
}

/// `input.keyService ?? createEnvelopeKeyService()`: evaluated only where
/// TypeScript creates the service (a sensitive write, an enveloped read). An
/// `Err` is the configuration `Error` TypeScript throws.
pub type KeyServiceResolver<'a> =
    &'a (dyn Fn() -> Result<SharedEnvelopeKeyService, String> + Send + Sync);

// ------------------------------------------------------------------ records

/// One envelope-encrypted, already verified canonical document object, as the
/// Go platform API's ingestion (`documents.CreateIngestion`) registers it.
/// The platform v2 server writes its rows through
/// [`register_platform_document_object`] so `StorageObject` registration has
/// one home.
pub struct PlatformDocumentObject<'a> {
    pub id: &'a str,
    pub public_id: &'a str,
    pub organisation_id: &'a str,
    pub workspace_id: &'a str,
    pub created_by: &'a str,
    pub version_id: &'a str,
    pub provider: &'a str,
    pub bucket: &'a str,
    pub provider_key: &'a str,
    pub mime_type: &'a str,
    pub size_bytes: i64,
    pub plaintext_sha256: &'a str,
    pub ciphertext_sha256: &'a str,
    pub provider_etag: Option<&'a str>,
    pub encryption_algorithm: &'a str,
    pub encryption_version: i32,
    pub encryption_key_reference: &'a str,
    pub encryption_metadata: &'a Value,
    pub request_id: &'a str,
    pub created_at: NaiveDateTime,
}

/// Inserts a [`PlatformDocumentObject`] in the caller's transaction.
pub async fn register_platform_document_object(
    connection: &mut PgConnection,
    object: &PlatformDocumentObject<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
		INSERT INTO "StorageObject" (
		  id,"publicId","organisationId","workspaceId","ownerPrincipalType","ownerPrincipalId",
		  "logicalPurpose","resourceType","resourceId",provider,bucket,"providerKey","regionProfile",
		  "objectNamespace","mimeType","sizeBytes","plaintextSha256","ciphertextSha256","providerEtag",
		  "encryptionMode","encryptionAlgorithm","encryptionVersion","encryptionKeyReference","encryptionMetadata",
		  "storageStatus","verificationStatus","retentionProfile","createdBy","requestId",
		  "traceId","createdAt","updatedAt"
		) VALUES ($1,$2,$3,$4,'user',$5,'canonical_document','document_version',$6,$7,$8,$9,
		  'primary','source',$10,$11,$12,$13,$14,'envelope',$15,$16,$17,$18,'verified','verified',
		  'document-platform-default',$5,$19,$19,$20,$20)
	"#,
    )
    .bind(object.id)
    .bind(object.public_id)
    .bind(object.organisation_id)
    .bind(object.workspace_id)
    .bind(object.created_by)
    .bind(object.version_id)
    .bind(object.provider)
    .bind(object.bucket)
    .bind(object.provider_key)
    .bind(object.mime_type)
    .bind(object.size_bytes)
    .bind(object.plaintext_sha256)
    .bind(object.ciphertext_sha256)
    .bind(object.provider_etag)
    .bind(object.encryption_algorithm)
    .bind(object.encryption_version)
    .bind(object.encryption_key_reference)
    .bind(sqlx::types::Json(object.encryption_metadata))
    .bind(object.request_id)
    .bind(object.created_at)
    .execute(connection)
    .await
    .map(|_| ())
}

/// A `StorageObject` row as the canonical store returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageObjectRecord {
    pub id: String,
    pub public_id: String,
    pub organisation_id: String,
    pub workspace_id: String,
    pub logical_purpose: String,
    pub resource_type: String,
    pub resource_id: String,
    pub provider: String,
    pub bucket: String,
    pub provider_key: String,
    pub region_profile: String,
    pub object_namespace: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub plaintext_sha256: String,
    pub ciphertext_sha256: String,
    pub provider_etag: Option<String>,
    pub encryption_mode: String,
    pub encryption_metadata: Value,
    pub storage_status: String,
    pub verification_status: String,
    pub deletion_state: String,
    pub retention_profile: String,
}

/// The record columns `from_row` reads (also file retention's StorageObject
/// purge, QF-2364).
pub const RECORD_COLUMNS: &str = r#"id, "publicId", "organisationId", "workspaceId", "logicalPurpose", "resourceType", "resourceId",
    provider, bucket, "providerKey", "regionProfile", "objectNamespace", "mimeType", "sizeBytes", "plaintextSha256",
    "ciphertextSha256", "providerEtag", "encryptionMode", "encryptionMetadata", "storageStatus", "verificationStatus",
    "deletionState", "retentionProfile""#;

impl StorageObjectRecord {
    pub fn from_row(row: &PgRow) -> Self {
        Self {
            id: row.get("id"),
            public_id: row.get("publicId"),
            organisation_id: row.get("organisationId"),
            workspace_id: row.get("workspaceId"),
            logical_purpose: row.get("logicalPurpose"),
            resource_type: row.get("resourceType"),
            resource_id: row.get("resourceId"),
            provider: row.get("provider"),
            bucket: row.get("bucket"),
            provider_key: row.get("providerKey"),
            region_profile: row.get("regionProfile"),
            object_namespace: row.get("objectNamespace"),
            mime_type: row.get("mimeType"),
            size_bytes: row.get("sizeBytes"),
            plaintext_sha256: row.get("plaintextSha256"),
            ciphertext_sha256: row.get("ciphertextSha256"),
            provider_etag: row.get("providerEtag"),
            encryption_mode: row.get("encryptionMode"),
            encryption_metadata: row.get("encryptionMetadata"),
            storage_status: row.get("storageStatus"),
            verification_status: row.get("verificationStatus"),
            deletion_state: row.get("deletionState"),
            retention_profile: row.get("retentionProfile"),
        }
    }
}

/// `findStorageObjectForTenant`: by row id or public id, inside the tenant.
pub async fn find_storage_object_for_tenant(
    pool: &PgPool,
    object_id: &str,
    organisation_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<Option<StorageObjectRecord>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT {RECORD_COLUMNS} FROM "StorageObject"
           WHERE (id = $1 OR "publicId" = $1) AND "organisationId" = $2 AND "workspaceId" = $3
           LIMIT 1"#
    ))
    .bind(object_id)
    .bind(organisation_id)
    .bind(workspace_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(StorageObjectRecord::from_row))
}

/// One `recordStorageAuditAndOutbox` call.
#[derive(Debug, Clone)]
pub struct StorageAuditEvent<'a> {
    pub event_type: &'a str,
    pub previous_state: Value,
    pub current_state: Value,
    pub reason_reference: Option<&'a str>,
    /// `None` is the default `{ storageObjectId, eventType }` payload.
    pub outbox_payload: Option<Value>,
    pub idempotency_key: String,
}

/// `recordStorageAuditAndOutbox`: a `StorageObjectAuditEvent` row and an
/// idempotent `DomainEventOutbox` row (`upsert` with an empty update).
pub async fn record_storage_audit_and_outbox(
    tx: &mut PgConnection,
    object: &StorageObjectRecord,
    context: &Map<String, Value>,
    event: StorageAuditEvent<'_>,
) -> Result<(), sqlx::Error> {
    let field = |key: &str| context.get(key).and_then(Value::as_str);
    let at = now();
    sqlx::query(
        r#"INSERT INTO "StorageObjectAuditEvent" (id, "publicId", "storageObjectId", "organisationId", "workspaceId", "actorType",
             "actorId", "policyDecisionId", "eventType", "previousState", "currentState", "reasonReference", "requestId", "traceId", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)"#,
    )
    .bind(row_id())
    .bind(public_id("aud"))
    .bind(&object.id)
    .bind(&object.organisation_id)
    .bind(&object.workspace_id)
    .bind(field("actorType"))
    .bind(field("actorId"))
    .bind(field("policyDecisionId"))
    .bind(event.event_type)
    .bind(&event.previous_state)
    .bind(&event.current_state)
    .bind(event.reason_reference)
    .bind(field("requestId"))
    .bind(field("traceId"))
    .bind(at)
    .execute(&mut *tx)
    .await?;
    let payload = event.outbox_payload.unwrap_or_else(
        || json!({ "storageObjectId": object.public_id, "eventType": event.event_type }),
    );
    sqlx::query(
        r#"INSERT INTO "DomainEventOutbox" (id, "publicId", "organisationId", "workspaceId", "aggregateType", "aggregateId", "eventType",
             "schemaVersion", payload, "idempotencyKey", "requestId", "traceId", "availableAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'storage_object', $5, $6, 'domain_event_v1', $7, $8, $9, $10, $11, $11, $11)
           ON CONFLICT ("idempotencyKey") DO NOTHING"#,
    )
    .bind(row_id())
    .bind(public_id("evt"))
    .bind(&object.organisation_id)
    .bind(&object.workspace_id)
    .bind(&object.public_id)
    .bind(event.event_type)
    .bind(&payload)
    .bind(&event.idempotency_key)
    .bind(field("requestId"))
    .bind(field("traceId"))
    .bind(at)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

// ------------------------------------------------------------------ write

/// `localResource`: the local compatibility copy a dual write verifies.
#[derive(Debug, Clone, Copy)]
pub struct LocalResource<'a> {
    pub resource_type: &'a str,
    pub resource_id: &'a str,
}

/// The `writeCanonicalStorageObject` input after `operation`, `storage`,
/// `config` and `keyService`.
#[derive(Debug, Clone, Copy)]
pub struct CanonicalObjectWrite<'a> {
    pub namespace: &'a str,
    pub bytes: &'a [u8],
    pub mime_type: &'a str,
    pub sensitive: bool,
    pub logical_purpose: &'a str,
    pub resource_type: &'a str,
    pub resource_id: &'a str,
    pub retention_profile: &'a str,
    pub retain_until: Option<NaiveDateTime>,
    pub local_resource: Option<LocalResource<'a>>,
}

fn pending_state() -> Value {
    json!({ "storageStatus": "pending", "verificationStatus": "pending" })
}

/// `encryptionJson(encrypted, keyContext)`.
fn encryption_json(encrypted: &EncryptedObjectBytes, key_context: &Map<String, Value>) -> Value {
    match &encrypted.metadata {
        Some(metadata) => json!({
            "envelope": metadata,
            "wrappedKeyBase64": encrypted.wrapped_key_base64,
            "keyContext": key_context,
        }),
        None => json!({}),
    }
}

/// `writeCanonicalStorageObject`: registers the object, writes and verifies
/// it (stored size, type and checksum, read-back ciphertext checksum,
/// decryption and plaintext parity), then marks it verified (`dual_written`
/// with a local resource). Any failure after registration marks the object
/// `degraded`/`failed` and rethrows. A verified, unpurged registration of the
/// same resource and purpose is returned as it is.
pub async fn write_canonical_storage_object(
    state: &AppState,
    operation: &StorageAuthorizedOperation<'_>,
    config: &CanonicalStorageConfig,
    key_service: KeyServiceResolver<'_>,
    input: CanonicalObjectWrite<'_>,
) -> CanonicalObjectResult<StorageObjectRecord> {
    // `input.storage`: the caller's `createObjectStorage(config)`.
    let storage = state.storage()?.clone();
    assert_storage_policy(operation, StorageAction::Write)?;
    let Some((bucket, region)) = config.target() else {
        return Err(CanonicalObjectError::refused(
            "Canonical object storage is not configured.",
        ));
    };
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
        input.bytes,
        input.sensitive,
        &context_value,
        service.as_deref(),
    )
    .await
    .map_err(|error| CanonicalObjectError::Refused(error.0))?;
    let object_public_id = public_id("obj");
    let provider_key =
        assert_opaque_object_key(create_opaque_object_key(input.namespace)?, input.namespace)?;

    let mut tx = state.pool.begin().await?;
    let at = now();
    let created = sqlx::query(&format!(
        r#"INSERT INTO "StorageObject" (id, "publicId", "organisationId", "workspaceId", "ownerPrincipalType", "ownerPrincipalId",
             "logicalPurpose", "resourceType", "resourceId", provider, bucket, "providerKey", "regionProfile", "objectNamespace",
             "mimeType", "sizeBytes", "plaintextSha256", "ciphertextSha256", "encryptionMode", "encryptionAlgorithm",
             "encryptionVersion", "encryptionKeyReference", "encryptionMetadata", "retentionProfile", "retainUntil", "createdBy",
             "requestId", "traceId", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23,
                   $24, $25, $26, $27, $28, $29, $29)
           RETURNING {RECORD_COLUMNS}"#
    ))
    .bind(row_id())
    .bind(&object_public_id)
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
    .bind(encrypted.stored_bytes.len() as i64)
    .bind(&encrypted.plaintext_sha256)
    .bind(&encrypted.ciphertext_sha256)
    .bind(encrypted.encryption_mode.as_str())
    .bind(encrypted.metadata.as_ref().map(|m| m.algorithm.as_str()))
    .bind(encrypted.metadata.as_ref().map_or(1, |m| m.version as i32))
    .bind(encrypted.metadata.as_ref().map(|m| m.key_reference.as_str()))
    .bind(encryption_json(&encrypted, context))
    .bind(input.retention_profile)
    .bind(input.retain_until)
    .bind(operation.context_str("actorId"))
    .bind(operation.context_str("requestId"))
    .bind(operation.context_str("traceId"))
    .bind(at)
    .fetch_one(&mut *tx)
    .await?;
    let created = StorageObjectRecord::from_row(&created);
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
    if let Some(local) = input.local_resource {
        sqlx::query(
            r#"INSERT INTO "StorageDualWriteAttempt" (id, "storageObjectId", "localResourceType", "localResourceId", "localSizeBytes",
                 "localSha256", "localMimeType", "requestId", "traceId", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)"#,
        )
        .bind(row_id())
        .bind(&created.id)
        .bind(local.resource_type)
        .bind(local.resource_id)
        .bind(input.bytes.len() as i64)
        .bind(&encrypted.plaintext_sha256)
        .bind(input.mime_type)
        .bind(operation.context_str("requestId"))
        .bind(operation.context_str("traceId"))
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let verified: CanonicalObjectResult<StorageObjectRecord> = async {
        let stored = storage
            .put_object(PutObject {
                key: provider_key.clone(),
                body: bytes::Bytes::from(encrypted.stored_bytes.clone()),
                content_type: input.mime_type.to_owned(),
                cache_control: Some("private, no-store".to_owned()),
            })
            .await?;
        if stored.size != encrypted.stored_bytes.len() as u64
            || stored.content_type.as_deref() != Some(input.mime_type)
            || stored.sha256.as_deref() != Some(encrypted.ciphertext_sha256.as_str())
        {
            return Err(CanonicalObjectError::refused(
                "Canonical object write parity verification failed.",
            ));
        }
        let remote = storage.get_object(&provider_key).await?;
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
        let plaintext_sha256 = sha256_hex(&plaintext);
        if plaintext.len() != input.bytes.len() || plaintext_sha256 != encrypted.plaintext_sha256 {
            return Err(CanonicalObjectError::refused(
                "Canonical object plaintext parity verification failed.",
            ));
        }

        let mut tx = state.pool.begin().await?;
        let at = now();
        let updated = sqlx::query(&format!(
            r#"UPDATE "StorageObject" SET "providerEtag" = $2, "storageStatus" = $3, "verificationStatus" = 'verified',
                 "lastPurgeErrorCode" = NULL, "updatedAt" = $4 WHERE id = $1 RETURNING {RECORD_COLUMNS}"#
        ))
        .bind(&created.id)
        .bind(stored.etag.as_deref())
        .bind(if input.local_resource.is_some() {
            "dual_written"
        } else {
            "verified"
        })
        .bind(at)
        .fetch_one(&mut *tx)
        .await?;
        let updated = StorageObjectRecord::from_row(&updated);
        if input.local_resource.is_some() {
            sqlx::query(
                r#"UPDATE "StorageDualWriteAttempt" SET status = 'verified', "remoteSizeBytes" = $2, "remoteSha256" = $3,
                     "remoteMimeType" = $4, "parityVerifiedAt" = $5, "failureCode" = NULL, "updatedAt" = $5
                   WHERE "storageObjectId" = $1 AND status = 'pending'"#,
            )
            .bind(&created.id)
            .bind(plaintext.len() as i64)
            .bind(&plaintext_sha256)
            .bind(remote.metadata.content_type.as_deref())
            .bind(now())
            .execute(&mut *tx)
            .await?;
        }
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
            // TypeScript awaits this transaction inside `catch`, so a failure
            // here replaces the original error.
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
            sqlx::query(
                r#"UPDATE "StorageDualWriteAttempt" SET status = 'partial_failure', "failureCode" = 'STORAGE_DUAL_WRITE_FAILED', "updatedAt" = $2
                   WHERE "storageObjectId" = $1 AND status = 'pending'"#,
            )
            .bind(&created.id)
            .bind(now())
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
            Err(error)
        }
    }
}

// ------------------------------------------------------------------ read

/// `parseEncryptionMetadata(value)`.
struct ParsedEncryption {
    metadata: Option<EnvelopeEncryptionMetadata>,
    wrapped_key_base64: Option<String>,
    key_context: Option<Value>,
}

fn parse_encryption_metadata(value: &Value) -> ParsedEncryption {
    let Some(record) = value.as_object().filter(|r| r.contains_key("envelope")) else {
        return ParsedEncryption {
            metadata: None,
            wrapped_key_base64: None,
            key_context: None,
        };
    };
    let metadata = record
        .get("envelope")
        .and_then(EnvelopeEncryptionMetadata::from_stored);
    ParsedEncryption {
        metadata,
        wrapped_key_base64: record
            .get("wrappedKeyBase64")
            .and_then(Value::as_str)
            .map(str::to_owned),
        // `record.keyContext && typeof record.keyContext === "object"`.
        key_context: record
            .get("keyContext")
            .filter(|v| v.is_object() || v.is_array())
            .cloned(),
    }
}

/// `persistedEnvelopeKeyContext`: the stored context, unchanged, when it
/// belongs to the record's tenant and carries the request identity.
fn persisted_envelope_key_context(
    stored: Option<Value>,
    current: Value,
    organisation_id: &str,
    workspace_id: &str,
) -> CanonicalObjectResult<Value> {
    let Some(stored) = stored else {
        return Ok(current);
    };
    let text = |key: &str| stored.get(key).and_then(Value::as_str);
    if text("organisationId") != Some(organisation_id)
        || text("workspaceId") != Some(workspace_id)
        || text("requestId").is_none()
        || text("traceId").is_none()
        || text("spanId").is_none()
        || text("actorId").is_none()
    {
        return Err(CanonicalObjectError::refused(
            "Canonical object envelope context is invalid.",
        ));
    }
    Ok(stored)
}

/// `readCanonicalStorageObject`: the verified, unpurged object of the
/// operation's tenant, checksum-verified and decrypted under its persisted
/// `keyContext` (the current context for objects written before it existed).
/// A delta version (QF-2497) is stitched from its base chain by the shared
/// reader, [`crate::storage::stitched`] (QF-2525).
pub async fn read_canonical_storage_object(
    state: &AppState,
    operation: &StorageAuthorizedOperation<'_>,
    object_id: &str,
    key_service: KeyServiceResolver<'_>,
) -> CanonicalObjectResult<Vec<u8>> {
    // `input.storage`: the caller's `createObjectStorage(config)`.
    let storage = state.storage()?.clone();
    assert_storage_policy(operation, StorageAction::Read)?;
    let record = find_storage_object_for_tenant(
        &state.pool,
        object_id,
        operation.context_str("organisationId"),
        operation.context_str("workspaceId"),
    )
    .await?;
    let Some(record) =
        record.filter(|r| r.deletion_state != "PURGED" && r.verification_status == "verified")
    else {
        return Err(CanonicalObjectError::refused(UNAVAILABLE));
    };
    let source = CanonicalSource {
        storage: &storage,
        context: Value::Object(operation.context.clone()),
        key_service,
    };
    let object = stitched_row(&record);
    if object.is_delta() {
        return stitched::read_stitched(
            &state.pool,
            &source,
            object,
            (&record.organisation_id, &record.workspace_id),
            u64::MAX,
        )
        .await
        .map_err(|error| match error {
            stitched::StitchError::Database(error) => CanonicalObjectError::Database(error),
            stitched::StitchError::Refused(_) => CanonicalObjectError::refused(UNAVAILABLE),
        });
    }
    source
        .whole_bytes(&object, (&record.organisation_id, &record.workspace_id))
        .await
}

/// A `StorageObject` record as the stitched reader reads it.
pub fn stitched_row(record: &StorageObjectRecord) -> stitched::StoredObjectRow {
    stitched::StoredObjectRow {
        id: record.id.clone(),
        key: record.provider_key.clone(),
        stored_size: record.size_bytes,
        ciphertext_sha: record.ciphertext_sha256.clone(),
        mode: record.encryption_mode.clone(),
        metadata: record.encryption_metadata.clone(),
        plaintext_sha: record.plaintext_sha256.clone(),
        plaintext_size: record.size_bytes,
    }
}

/// The canonical object store as a [`stitched::StitchSource`]: whole objects
/// are read, checksum-verified and decrypted in memory.
pub struct CanonicalSource<'a> {
    pub storage: &'a SharedStorage,
    /// The operation's `StorageOperationContext`.
    pub context: Value,
    pub key_service: KeyServiceResolver<'a>,
}

impl CanonicalSource<'_> {
    /// The verified plaintext of one whole object.
    pub async fn whole_bytes(
        &self,
        object: &stitched::StoredObjectRow,
        tenant: (&str, &str),
    ) -> CanonicalObjectResult<Vec<u8>> {
        let remote = self.storage.get_object(&object.key).await?;
        if sha256_hex(&remote.body) != object.ciphertext_sha {
            return Err(CanonicalObjectError::refused(CIPHERTEXT_CHECKSUM));
        }
        let encrypted = parse_encryption_metadata(&object.metadata);
        let service = if encrypted.metadata.is_some() {
            Some((self.key_service)().map_err(CanonicalObjectError::Refused)?)
        } else {
            None
        };
        let key_context = persisted_envelope_key_context(
            encrypted.key_context,
            self.context.clone(),
            tenant.0,
            tenant.1,
        )?;
        decrypt_object_bytes_json(
            &remote.body,
            &object.plaintext_sha,
            encrypted.metadata.as_ref(),
            encrypted.wrapped_key_base64.as_deref(),
            &key_context,
            service.as_deref(),
        )
        .await
        .map_err(|error| CanonicalObjectError::Refused(error.0))
    }
}

#[async_trait::async_trait]
impl stitched::StitchSource for CanonicalSource<'_> {
    async fn whole(
        &self,
        object: &stitched::StoredObjectRow,
        tenant: (&str, &str),
    ) -> Result<stitched::ByteStream, stitched::StitchError> {
        let bytes = self
            .whole_bytes(object, tenant)
            .await
            .map_err(|error| stitched::StitchError::Refused(error.to_string()))?;
        Ok(stitched::once(bytes))
    }

    async fn plain(
        &self,
        key: &str,
        size: u64,
    ) -> Result<stitched::ByteStream, stitched::StitchError> {
        let object = self
            .storage
            .get_object(key)
            .await
            .map_err(|error| stitched::StitchError::Refused(error.to_string()))?;
        if object.body.len() as u64 != size {
            return Err(stitched::StitchError::Refused(
                "delta object size verification failed".into(),
            ));
        }
        Ok(stitched::once(object.body))
    }
}

// ------------------------------------------------------------------ legacy tool output

/// A `ToolFile` output as `readLegacyToolOutput` reads it.
#[derive(Debug, Clone, Copy)]
pub struct LegacyToolOutput<'a> {
    pub storage_path: &'a str,
    pub storage_provider: Option<&'a str>,
    pub object_key: Option<&'a str>,
}

/// `readLegacyToolOutput(output)`: the canonical object when the output names
/// the configured provider and the read succeeds, otherwise the local file.
/// `configured_provider` is `readObjectStorageConfig().provider`, `None` when
/// that configuration throws.
pub async fn read_legacy_tool_output(
    state: &AppState,
    configured_provider: Option<&str>,
    output: LegacyToolOutput<'_>,
) -> std::io::Result<Vec<u8>> {
    if let (Some(provider), Some(key)) = (
        output.storage_provider.filter(|v| !v.is_empty()),
        output.object_key.filter(|v| !v.is_empty()),
    ) && configured_provider == Some(provider)
        && let Ok(storage) = state.storage()
    {
        if let Ok(object) = storage.get_object(key).await {
            return Ok(object.body.to_vec());
        }
        // QF-2525: a canonical operation's output may be a delta version,
        // whose key names no object until it is compacted.
        if let Ok(Some((object, organisation, workspace))) =
            stitched::load_delta_by_key(&state.pool, provider, key).await
        {
            let unavailable =
                || std::io::Error::other("tool output delta version could not be read");
            let source = CanonicalSource {
                storage,
                context: serde_json::json!({
                    "organisationId": organisation,
                    "workspaceId": workspace,
                }),
                key_service: &|| {
                    crate::envelope::envelope_from_env().map_err(|error| error.to_string())
                },
            };
            return stitched::read_stitched(
                &state.pool,
                &source,
                object,
                (&organisation, &workspace),
                u64::MAX,
            )
            .await
            .map_err(|_| unavailable());
        }
    }
    tokio::fs::read(output.storage_path).await
}
