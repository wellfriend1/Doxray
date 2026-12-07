//! `wf_foundation::canonical_object` against PostgreSQL and a private
//! `vps_local` store, plus TypeScript parity: the real
//! `canonical-object.ts` (tests/fixtures/canonical-object-oracle.mjs, with an
//! in-memory Prisma context) writes objects Rust reads and reads objects Rust
//! writes. Database tests run when `WF_CORE_TEST_DATABASE_URL` names a
//! database with the canonical schema; the parity test also needs `node` and
//! the repository's `node_modules/tsx`.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};
use wf_foundation::cache::Cache;
use wf_foundation::canonical_object::retention::{
    AccountErasurePurge, AccountErasurePurgeOutcome, purge_object_for_account_erasure,
};
use wf_foundation::canonical_object::{
    CanonicalObjectError, CanonicalObjectResult, CanonicalObjectWrite, CanonicalStorageConfig,
    LegacyToolOutput, LocalResource, StorageAction, StorageAuthorizedOperation,
    StorageObjectRecord, StoragePolicy, assert_opaque_object_key, assert_storage_policy,
    create_opaque_object_key, read_canonical_storage_object, read_legacy_tool_output,
    write_canonical_storage_object,
};
use wf_foundation::config::Config;
use wf_foundation::envelope::{
    EnvelopeError, EnvelopeKeyService, EnvelopeResult, KeyServiceHealth, SharedEnvelopeKeyService,
    StorageOperationContext, TestEnvelopeKeyService, WrappedDataKey,
};
use wf_foundation::session::SessionCredentials;
use wf_foundation::state::AppState;
use wf_foundation::storage::config::ObjectStorageConfig;
use wf_foundation::storage::vps_local::VpsLocalObjectStorage;
use wf_foundation::storage::{ObjectStorage, PutObject};
use wf_foundation::transport::TransportKey;
use zeroize::Zeroizing;

const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";
const DECISION: &str = "dec_canonical_fixture";
const PREFIX: &str = "wellfriend";
const ROOT_KEY: [u8; 32] = [5; 32];

// ------------------------------------------------------------------ fixtures

/// A `TestEnvelopeKeyService` that records the contexts it is handed and can
/// refuse to unwrap.
#[derive(Debug)]
struct RecordingKeys {
    inner: TestEnvelopeKeyService,
    contexts: Mutex<Vec<(&'static str, Value)>>,
    fail_unwrap: AtomicBool,
}

impl RecordingKeys {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: TestEnvelopeKeyService::new(&ROOT_KEY, true).unwrap(),
            contexts: Mutex::new(Vec::new()),
            fail_unwrap: AtomicBool::new(false),
        })
    }

    fn recorded(&self) -> Vec<(&'static str, Value)> {
        self.contexts.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl EnvelopeKeyService for RecordingKeys {
    fn provider(&self) -> &str {
        "recording"
    }

    async fn health(&self) -> KeyServiceHealth {
        KeyServiceHealth::Healthy
    }

    async fn wrap_data_key(
        &self,
        data_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<WrappedDataKey> {
        self.wrap_data_key_json(data_key, &serde_json::to_value(context).unwrap())
            .await
    }

    async fn unwrap_data_key(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &StorageOperationContext,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        self.unwrap_data_key_json(
            key_reference,
            wrapped_key,
            &serde_json::to_value(context).unwrap(),
        )
        .await
    }

    async fn wrap_data_key_json(
        &self,
        data_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<WrappedDataKey> {
        self.contexts
            .lock()
            .unwrap()
            .push(("wrap", context.clone()));
        let typed = serde_json::to_value(fixture_context("req_wrap")).unwrap();
        self.inner.wrap_data_key_json(data_key, &typed).await
    }

    async fn unwrap_data_key_json(
        &self,
        key_reference: &str,
        wrapped_key: &[u8],
        context: &Value,
    ) -> EnvelopeResult<Zeroizing<Vec<u8>>> {
        self.contexts
            .lock()
            .unwrap()
            .push(("unwrap", context.clone()));
        if self.fail_unwrap.load(Ordering::SeqCst) {
            return Err(EnvelopeError("fixture unwrap refused".into()));
        }
        let typed = serde_json::to_value(fixture_context("req_unwrap")).unwrap();
        self.inner
            .unwrap_data_key_json(key_reference, wrapped_key, &typed)
            .await
    }
}

fn fixture_context(request_id: &str) -> StorageOperationContext {
    serde_json::from_value(json!({
        "requestId": request_id, "traceId": "t", "spanId": "s", "organisationId": "o",
        "workspaceId": "w", "actorType": "user", "actorId": "a", "policyDecisionId": null,
    }))
    .unwrap()
}

struct Env {
    pool: PgPool,
    state: AppState,
    storage: Arc<VpsLocalObjectStorage>,
    root: tempfile::TempDir,
    user_id: String,
    organisation_id: String,
    workspace_id: String,
}

fn unique(label: &str) -> String {
    format!("{label}{}", wf_foundation::ids::row_id())
}

async fn env() -> Option<Env> {
    let url = std::env::var("WF_CORE_TEST_DATABASE_URL").ok()?;
    let pool = PgPool::connect(&url).await.expect("test database");
    let user_id = unique("u");
    sqlx::query(
        r#"INSERT INTO "User" (id, email, "emailVerified", "loginOtpRequired", "updatedAt", "termsAgreedAt", "termsVersion", "privacyAgreedAt", "privacyVersion")
           VALUES ($1, $2, true, false, now(), now(), '2026-10-27', now(), '2026-10-27')"#,
    )
    .bind(&user_id)
    .bind(format!("{}@canonical.example", unique("c")))
    .execute(&pool)
    .await
    .unwrap();
    let tenant = wf_foundation::tenancy::ensure_personal_tenant(&pool, &user_id)
        .await
        .unwrap();
    let root = common::private_dir();
    let root_path = root.path().to_str().unwrap().to_owned();
    let config = ObjectStorageConfig::from_environment(move |name| match name {
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER" => Some("vps_local".into()),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED" => Some("true".into()),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT" => Some(root_path.clone()),
        "WELLFRIEND_OBJECT_STORAGE_PREFIX" => Some(PREFIX.into()),
        _ => None,
    })
    .unwrap();
    let storage = Arc::new(VpsLocalObjectStorage::new(&config).unwrap());
    let core = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        database_url: String::new(),
        database_max_connections: 4,
        redis_url: None,
        credentials: SessionCredentials::new(true, SECRET).unwrap(),
        transport_key: TransportKey::new(SECRET).unwrap(),
        test_mode: true,
    };
    let state =
        AppState::from_parts(core, pool.clone(), Cache::disabled()).with_storage(storage.clone());
    Some(Env {
        pool,
        state,
        storage,
        root,
        user_id,
        organisation_id: tenant.organisation_id,
        workspace_id: tenant.workspace_id,
    })
}

impl Env {
    fn context(&self, request_id: &str) -> Map<String, Value> {
        json!({
            "requestId": request_id,
            "traceId": format!("trace_{request_id}"),
            "spanId": format!("span_{request_id}"),
            "organisationId": self.organisation_id,
            "workspaceId": self.workspace_id,
            "actorType": "user",
            "actorId": self.user_id,
            "policyDecisionId": DECISION,
            "documentId": "doc_fixture",
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn policy(&self) -> StoragePolicy<'_> {
        StoragePolicy {
            allowed: true,
            reason: "allowed",
            decision_id: DECISION,
            tenant_organisation_id: Some(&self.organisation_id),
            tenant_workspace_id: Some(&self.workspace_id),
        }
    }

    async fn write(
        &self,
        context: &Map<String, Value>,
        keys: &SharedEnvelopeKeyService,
        input: CanonicalObjectWrite<'_>,
    ) -> CanonicalObjectResult<wf_foundation::canonical_object::StorageObjectRecord> {
        let resolve = {
            let keys = keys.clone();
            move || Ok(keys.clone())
        };
        let operation = StorageAuthorizedOperation {
            policy: self.policy(),
            context,
        };
        write_canonical_storage_object(&self.state, &operation, &config(), &resolve, input).await
    }

    async fn read(
        &self,
        context: &Map<String, Value>,
        keys: &SharedEnvelopeKeyService,
        object_id: &str,
    ) -> CanonicalObjectResult<Vec<u8>> {
        let resolve = {
            let keys = keys.clone();
            move || Ok(keys.clone())
        };
        let operation = StorageAuthorizedOperation {
            policy: self.policy(),
            context,
        };
        read_canonical_storage_object(&self.state, &operation, object_id, &resolve).await
    }

    async fn row(&self, id: &str) -> Value {
        sqlx::query_scalar(r#"SELECT to_jsonb(s) FROM "StorageObject" s WHERE id = $1"#)
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// `(eventType, previousState, currentState)` of the object's audit rows.
    async fn audits(&self, id: &str) -> Vec<(String, Value, Value)> {
        let mut rows: Vec<(String, Value, Value)> = sqlx::query(
            r#"SELECT "eventType", "previousState", "currentState", "actorType", "actorId", "policyDecisionId"
               FROM "StorageObjectAuditEvent" WHERE "storageObjectId" = $1"#,
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            assert_eq!(row.get::<String, _>("actorType"), "user");
            assert_eq!(row.get::<String, _>("actorId"), self.user_id);
            assert_eq!(row.get::<Option<String>, _>("policyDecisionId").as_deref(), Some(DECISION));
            (row.get("eventType"), row.get("previousState"), row.get("currentState"))
        })
        .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    /// `(idempotencyKey, eventType, payload)` of the object's outbox rows.
    async fn outbox(&self, public_id: &str) -> Vec<(String, String, Value)> {
        let mut rows: Vec<(String, String, Value)> = sqlx::query(
            r#"SELECT "idempotencyKey", "eventType", payload FROM "DomainEventOutbox"
               WHERE "aggregateType" = 'storage_object' AND "aggregateId" = $1 AND "schemaVersion" = 'domain_event_v1'"#,
        )
        .bind(public_id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get("idempotencyKey"), row.get("eventType"), row.get("payload")))
        .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }
}

fn config() -> CanonicalStorageConfig {
    CanonicalStorageConfig {
        provider: "vps_local".into(),
        required: true,
        bucket: Some("vps-local".into()),
        region: Some("vps-local".into()),
    }
}

fn input<'a>(resource_id: &'a str, bytes: &'a [u8], sensitive: bool) -> CanonicalObjectWrite<'a> {
    CanonicalObjectWrite {
        namespace: "derivative",
        bytes,
        mime_type: "application/pdf",
        sensitive,
        logical_purpose: "canonical-fixture",
        resource_type: "CanonicalFixture",
        resource_id,
        retention_profile: "standard",
        retain_until: None,
        local_resource: None,
    }
}

fn refused<T: std::fmt::Debug>(result: CanonicalObjectResult<T>) -> String {
    match result {
        Err(CanonicalObjectError::Refused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn shared(keys: &Arc<RecordingKeys>) -> SharedEnvelopeKeyService {
    keys.clone()
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn plain_and_sensitive_objects_round_trip() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_round_trip");

    let plain_id = unique("plain");
    let plain = env
        .write(
            &context,
            &shared(&keys),
            input(&plain_id, b"%PDF plain", false),
        )
        .await
        .unwrap();
    assert_eq!(
        keys.recorded(),
        Vec::new(),
        "a plain write never creates a key service"
    );
    assert_eq!(plain.encryption_mode, "none");
    assert_eq!(plain.encryption_metadata, json!({}));
    assert_eq!(plain.ciphertext_sha256, plain.plaintext_sha256);
    assert_eq!(
        (
            plain.storage_status.as_str(),
            plain.verification_status.as_str()
        ),
        ("verified", "verified")
    );
    assert_eq!(
        plain.provider_etag.as_deref(),
        Some(plain.ciphertext_sha256.as_str())
    );
    assert!(plain.provider_key.starts_with("derivative/"));
    assert_eq!(
        env.read(&context, &shared(&keys), &plain.public_id)
            .await
            .unwrap(),
        b"%PDF plain"
    );
    // Lookup by row id as well as public id.
    assert_eq!(
        env.read(&context, &shared(&keys), &plain.id).await.unwrap(),
        b"%PDF plain"
    );

    let sensitive_id = unique("sensitive");
    let sensitive = env
        .write(
            &context,
            &shared(&keys),
            input(&sensitive_id, b"%PDF secret", true),
        )
        .await
        .unwrap();
    assert_eq!(sensitive.encryption_mode, "envelope");
    assert_ne!(sensitive.ciphertext_sha256, sensitive.plaintext_sha256);
    assert_eq!(sensitive.size_bytes, b"%PDF secret".len() as i64);
    let metadata = &sensitive.encryption_metadata;
    assert_eq!(metadata["keyContext"], Value::Object(context.clone()));
    assert_eq!(metadata["envelope"]["algorithm"], "AES-256-GCM");
    assert_eq!(metadata["envelope"]["version"], 1);
    assert!(metadata["wrappedKeyBase64"].is_string());
    let row = env.row(&sensitive.id).await;
    assert_eq!(row["encryptionAlgorithm"], "AES-256-GCM");
    assert_eq!(
        row["encryptionKeyReference"],
        metadata["envelope"]["keyReference"]
    );
    assert_eq!(row["ownerPrincipalType"], "user");
    assert_eq!(row["createdBy"], json!(env.user_id));
    assert_eq!(row["requestId"], "req_round_trip");
    assert_eq!(row["traceId"], "trace_req_round_trip");
    let stored = env
        .storage
        .get_object(&sensitive.provider_key)
        .await
        .unwrap();
    assert_ne!(stored.body.as_ref(), b"%PDF secret");
    assert_eq!(
        env.read(&context, &shared(&keys), &sensitive.public_id)
            .await
            .unwrap(),
        b"%PDF secret"
    );

    assert_eq!(
        env.audits(&sensitive.id).await,
        vec![
            (
                "storage.object.registered".to_owned(),
                json!({}),
                json!({ "storageStatus": "pending", "verificationStatus": "pending" })
            ),
            (
                "storage.object.verified".to_owned(),
                json!({ "storageStatus": "pending", "verificationStatus": "pending" }),
                json!({ "storageStatus": "verified", "verificationStatus": "verified", "plaintextSha256": sensitive.plaintext_sha256 })
            ),
        ]
    );
    let public = &sensitive.public_id;
    assert_eq!(
        env.outbox(public).await,
        vec![
            (
                format!("storage:{public}:registered"),
                "storage.object.registered".to_owned(),
                json!({ "storageObjectId": public, "eventType": "storage.object.registered" })
            ),
            (
                format!("storage:{public}:verified"),
                "storage.object.verified".to_owned(),
                json!({ "storageObjectId": public, "eventType": "storage.object.verified" })
            ),
        ]
    );
}

#[tokio::test]
async fn a_verified_registration_is_returned_without_rewriting() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_again");
    let resource = unique("again");
    let first = env
        .write(&context, &shared(&keys), input(&resource, b"first", true))
        .await
        .unwrap();
    let calls = keys.recorded().len();
    let resolved = Arc::new(AtomicUsize::new(0));
    let resolve = {
        let keys = shared(&keys);
        let resolved = resolved.clone();
        move || {
            resolved.fetch_add(1, Ordering::SeqCst);
            Ok(keys.clone())
        }
    };
    let operation = StorageAuthorizedOperation {
        policy: env.policy(),
        context: &context,
    };
    let second = write_canonical_storage_object(
        &env.state,
        &operation,
        &config(),
        &resolve,
        input(&resource, b"different bytes", true),
    )
    .await
    .unwrap();
    assert_eq!(second, first);
    assert_eq!(
        resolved.load(Ordering::SeqCst),
        0,
        "no key service for an existing object"
    );
    assert_eq!(keys.recorded().len(), calls);
    assert_eq!(env.audits(&first.id).await.len(), 2);
    assert_eq!(
        env.read(&context, &shared(&keys), &first.id).await.unwrap(),
        b"first"
    );
}

#[tokio::test]
async fn unverified_or_purged_registrations_are_refused() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_unverified");
    let resource = unique("unverified");
    let object = env
        .write(&context, &shared(&keys), input(&resource, b"bytes", false))
        .await
        .unwrap();
    const NOT_VERIFIED: &str =
        "Canonical storage registration exists but is not verified; reconcile it before retrying.";

    sqlx::query(r#"UPDATE "StorageObject" SET "verificationStatus" = 'failed' WHERE id = $1"#)
        .bind(&object.id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        refused(
            env.write(&context, &shared(&keys), input(&resource, b"bytes", false))
                .await
        ),
        NOT_VERIFIED
    );
    assert_eq!(
        refused(env.read(&context, &shared(&keys), &object.id).await),
        "Canonical storage object is unavailable."
    );

    sqlx::query(r#"UPDATE "StorageObject" SET "verificationStatus" = 'verified', "deletionState" = 'PURGED' WHERE id = $1"#)
        .bind(&object.id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        refused(
            env.write(&context, &shared(&keys), input(&resource, b"bytes", false))
                .await
        ),
        NOT_VERIFIED
    );
    assert_eq!(
        refused(env.read(&context, &shared(&keys), &object.public_id).await),
        "Canonical storage object is unavailable."
    );
    assert_eq!(
        refused(env.read(&context, &shared(&keys), "obj_missing").await),
        "Canonical storage object is unavailable."
    );
}

#[tokio::test]
async fn policy_tenant_and_configuration_mismatches_are_refused() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_policy");
    let object = env
        .write(
            &context,
            &shared(&keys),
            input(&unique("policy"), b"bytes", false),
        )
        .await
        .unwrap();
    let resolve = {
        let keys = shared(&keys);
        move || Ok(keys.clone())
    };
    let other = unique("other");

    let denied = StoragePolicy {
        allowed: false,
        reason: "not a member",
        ..env.policy()
    };
    let mismatched_decision = StoragePolicy {
        decision_id: "dec_other",
        ..env.policy()
    };
    let mismatched_tenant = StoragePolicy {
        tenant_workspace_id: Some(&other),
        ..env.policy()
    };
    for (policy, message) in [
        (denied, "Storage policy denied: not a member"),
        (
            mismatched_decision,
            "Storage policy context does not match the canonical tenant context.",
        ),
        (
            mismatched_tenant,
            "Storage policy context does not match the canonical tenant context.",
        ),
    ] {
        let operation = StorageAuthorizedOperation {
            policy,
            context: &context,
        };
        assert_eq!(
            refused(
                read_canonical_storage_object(&env.state, &operation, &object.id, &resolve).await
            ),
            message
        );
        assert_eq!(
            refused(
                write_canonical_storage_object(
                    &env.state,
                    &operation,
                    &config(),
                    &resolve,
                    input(&unique("p"), b"x", false)
                )
                .await
            ),
            message
        );
    }

    // A consistent operation for another tenant does not find the object.
    let mut foreign = context.clone();
    foreign.insert("workspaceId".into(), json!(other));
    let operation = StorageAuthorizedOperation {
        policy: mismatched_tenant,
        context: &foreign,
    };
    assert_eq!(
        refused(read_canonical_storage_object(&env.state, &operation, &object.id, &resolve).await),
        "Canonical storage object is unavailable."
    );

    let mut guest = context.clone();
    guest.insert("actorType".into(), json!("guest"));
    let operation = StorageAuthorizedOperation {
        policy: env.policy(),
        context: &guest,
    };
    assert!(assert_storage_policy(&operation, StorageAction::Read).is_ok());
    assert_eq!(
        refused(assert_storage_policy(&operation, StorageAction::Delete)),
        "Guest principals cannot request canonical object deletion."
    );

    let operation = StorageAuthorizedOperation {
        policy: env.policy(),
        context: &context,
    };
    for unconfigured in [
        CanonicalStorageConfig {
            provider: "local".into(),
            ..config()
        },
        CanonicalStorageConfig {
            required: false,
            ..config()
        },
        CanonicalStorageConfig {
            bucket: None,
            ..config()
        },
        CanonicalStorageConfig {
            region: Some(String::new()),
            ..config()
        },
    ] {
        assert_eq!(
            refused(
                write_canonical_storage_object(
                    &env.state,
                    &operation,
                    &unconfigured,
                    &resolve,
                    input(&unique("c"), b"x", false)
                )
                .await
            ),
            "Canonical object storage is not configured."
        );
    }
    assert_eq!(
        refused(
            write_canonical_storage_object(
                &env.state,
                &operation,
                &config(),
                &resolve,
                CanonicalObjectWrite {
                    namespace: "uploads",
                    ..input(&unique("n"), b"x", false)
                }
            )
            .await
        ),
        "Storage object namespace is not registered."
    );
    let unavailable = || {
        Err::<SharedEnvelopeKeyService, _>(
            "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET is required.".to_owned(),
        )
    };
    assert_eq!(
        refused(
            write_canonical_storage_object(
                &env.state,
                &operation,
                &config(),
                &unavailable,
                input(&unique("k"), b"x", true)
            )
            .await
        ),
        "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET is required."
    );
    // A plain write and a plain read never create the key service.
    let plain = write_canonical_storage_object(
        &env.state,
        &operation,
        &config(),
        &unavailable,
        input(&unique("k"), b"x", false),
    )
    .await
    .unwrap();
    assert_eq!(
        read_canonical_storage_object(&env.state, &operation, &plain.id, &unavailable)
            .await
            .unwrap(),
        b"x"
    );
}

#[tokio::test]
async fn tampered_ciphertext_fails_the_checksum() {
    use std::os::unix::fs::PermissionsExt;
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_tamper");
    let set_ciphertext_sha = |id: String, sha: String| {
        let pool = env.pool.clone();
        async move {
            sqlx::query(r#"UPDATE "StorageObject" SET "ciphertextSha256" = $2 WHERE id = $1"#)
                .bind(id)
                .bind(sha)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    for (sensitive, opened) in [
        (false, "Stored plaintext checksum verification failed."),
        (true, "Unsupported state or unable to authenticate data"),
    ] {
        let object = env
            .write(
                &context,
                &shared(&keys),
                input(&unique("tamper"), b"original", sensitive),
            )
            .await
            .unwrap();

        // The record no longer matches the stored ciphertext.
        set_ciphertext_sha(object.id.clone(), "0".repeat(64)).await;
        assert_eq!(
            refused(env.read(&context, &shared(&keys), &object.id).await),
            "Canonical object ciphertext checksum verification failed."
        );
        set_ciphertext_sha(object.id.clone(), object.ciphertext_sha256.clone()).await;

        // The stored bytes change: the object store's own checksum refuses them.
        let data = env.root.path().join(PREFIX).join(&object.provider_key);
        let metadata = std::path::PathBuf::from(format!("{}.metadata.json", data.display()));
        for path in [&data, &metadata] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut tampered = std::fs::read(&data).unwrap();
        tampered[0] ^= 0x01;
        std::fs::write(&data, &tampered).unwrap();
        assert!(matches!(
            env.read(&context, &shared(&keys), &object.id).await,
            Err(CanonicalObjectError::Storage(
                wf_foundation::storage::StorageError::Checksum
            ))
        ));

        // Consistently re-hashed tampered bytes fail decryption (or the
        // plaintext checksum of an unencrypted object).
        let tampered_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&tampered));
        let mut sidecar: Value =
            serde_json::from_slice(&std::fs::read(&metadata).unwrap()).unwrap();
        sidecar["sha256"] = json!(tampered_sha);
        std::fs::write(&metadata, serde_json::to_vec(&sidecar).unwrap()).unwrap();
        set_ciphertext_sha(object.id.clone(), tampered_sha).await;
        assert_eq!(
            refused(env.read(&context, &shared(&keys), &object.id).await),
            opened
        );
    }
}

#[tokio::test]
async fn the_persisted_key_context_reaches_the_key_service_unchanged() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    // No `policyDecisionId` normalisation and an unknown property: the stored
    // context must come back exactly as written.
    let mut writer = env.context("req_writer");
    writer.insert("legacyMarker".into(), json!(3));
    writer.insert("versionId".into(), Value::Null);
    let object = env
        .write(
            &writer,
            &shared(&keys),
            input(&unique("ctx"), b"context bound", true),
        )
        .await
        .unwrap();
    assert_eq!(
        keys.recorded(),
        vec![
            ("wrap", Value::Object(writer.clone())),
            ("unwrap", Value::Object(writer.clone()))
        ]
    );
    let reader = env.context("req_reader");
    assert_eq!(
        env.read(&reader, &shared(&keys), &object.public_id)
            .await
            .unwrap(),
        b"context bound"
    );
    assert_eq!(
        keys.recorded().last().unwrap(),
        &("unwrap", Value::Object(writer.clone()))
    );

    // An object without a stored context is read under the current one.
    let mut metadata = object.encryption_metadata.clone();
    metadata.as_object_mut().unwrap().remove("keyContext");
    set_metadata(&env, &object.id, &metadata).await;
    assert_eq!(
        env.read(&reader, &shared(&keys), &object.id).await.unwrap(),
        b"context bound"
    );
    assert_eq!(
        keys.recorded().last().unwrap(),
        &("unwrap", Value::Object(reader.clone()))
    );

    // A stored context for another tenant, or without the request identity, is refused.
    for (key, value) in [
        ("workspaceId", json!("ws_other")),
        ("organisationId", Value::Null),
        ("spanId", json!(7)),
        ("actorId", Value::Null),
    ] {
        let mut stored = writer.clone();
        stored.insert(key.into(), value);
        let mut metadata = object.encryption_metadata.clone();
        metadata["keyContext"] = Value::Object(stored);
        set_metadata(&env, &object.id, &metadata).await;
        assert_eq!(
            refused(env.read(&reader, &shared(&keys), &object.id).await),
            "Canonical object envelope context is invalid.",
            "{key}"
        );
    }

    // `keyContext` must be an object (or array) to be used at all.
    let mut metadata = object.encryption_metadata.clone();
    metadata["keyContext"] = json!("not an object");
    set_metadata(&env, &object.id, &metadata).await;
    assert_eq!(
        env.read(&reader, &shared(&keys), &object.id).await.unwrap(),
        b"context bound"
    );
    metadata["keyContext"] = json!([]);
    set_metadata(&env, &object.id, &metadata).await;
    assert_eq!(
        refused(env.read(&reader, &shared(&keys), &object.id).await),
        "Canonical object envelope context is invalid."
    );

    // An envelope without a wrapped key cannot be opened.
    let mut metadata = object.encryption_metadata.clone();
    metadata.as_object_mut().unwrap().remove("wrappedKeyBase64");
    set_metadata(&env, &object.id, &metadata).await;
    assert_eq!(
        refused(env.read(&reader, &shared(&keys), &object.id).await),
        "Sensitive object encryption key service is unavailable."
    );
}

async fn set_metadata(env: &Env, id: &str, metadata: &Value) {
    sqlx::query(r#"UPDATE "StorageObject" SET "encryptionMetadata" = $2 WHERE id = $1"#)
        .bind(id)
        .bind(metadata)
        .execute(&env.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failed_verification_marks_the_object_degraded() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    keys.fail_unwrap.store(true, Ordering::SeqCst);
    let context = env.context("req_degraded");
    let resource = unique("degraded");
    let local = unique("local");
    let write = CanonicalObjectWrite {
        local_resource: Some(LocalResource {
            resource_type: "DocumentIngestion",
            resource_id: &local,
        }),
        ..input(&resource, b"never verified", true)
    };
    assert_eq!(
        refused(env.write(&context, &shared(&keys), write).await),
        "fixture unwrap refused"
    );
    let row: (String, String, String, String) = sqlx::query_as(
        r#"SELECT id, "publicId", "storageStatus", "verificationStatus" FROM "StorageObject"
           WHERE "resourceType" = 'CanonicalFixture' AND "resourceId" = $1"#,
    )
    .bind(&resource)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((row.2.as_str(), row.3.as_str()), ("degraded", "failed"));
    let audits = env.audits(&row.0).await;
    assert_eq!(
        audits.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(),
        ["storage.object.registered", "storage.object.write_failed"]
    );
    assert_eq!(
        audits[1].2,
        json!({ "storageStatus": "degraded", "verificationStatus": "failed" })
    );
    assert!(
        env.outbox(&row.1)
            .await
            .iter()
            .any(|event| event.0 == format!("storage:{}:write_failed", row.1))
    );
    let attempt: (String, Option<String>) = sqlx::query_as(
        r#"SELECT status, "failureCode" FROM "StorageDualWriteAttempt" WHERE "storageObjectId" = $1"#,
    )
    .bind(&row.0)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        attempt,
        (
            "partial_failure".to_owned(),
            Some("STORAGE_DUAL_WRITE_FAILED".to_owned())
        )
    );

    keys.fail_unwrap.store(false, Ordering::SeqCst);
    assert_eq!(
        refused(
            env.write(&context, &shared(&keys), input(&resource, b"retry", true))
                .await
        ),
        "Canonical storage registration exists but is not verified; reconcile it before retrying."
    );
}

#[tokio::test]
async fn a_dual_write_records_the_verified_local_resource() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_dual");
    let local = unique("local");
    let object = env
        .write(
            &context,
            &shared(&keys),
            CanonicalObjectWrite {
                local_resource: Some(LocalResource {
                    resource_type: "DocumentIngestion",
                    resource_id: &local,
                }),
                ..input(&unique("dual"), b"dual bytes", true)
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            object.storage_status.as_str(),
            object.verification_status.as_str()
        ),
        ("dual_written", "verified")
    );
    let attempt = sqlx::query(
        r#"SELECT status, "localResourceType", "localResourceId", "localSizeBytes", "localSha256", "localMimeType",
                  "remoteSizeBytes", "remoteSha256", "remoteMimeType", "parityVerifiedAt", "failureCode", "requestId", "traceId"
           FROM "StorageDualWriteAttempt" WHERE "storageObjectId" = $1"#,
    )
    .bind(&object.id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(attempt.get::<String, _>("status"), "verified");
    assert_eq!(
        attempt.get::<String, _>("localResourceType"),
        "DocumentIngestion"
    );
    assert_eq!(attempt.get::<String, _>("localResourceId"), local);
    assert_eq!(attempt.get::<i64, _>("localSizeBytes"), 10);
    assert_eq!(attempt.get::<Option<i64>, _>("remoteSizeBytes"), Some(10));
    assert_eq!(
        attempt.get::<String, _>("localSha256"),
        object.plaintext_sha256
    );
    assert_eq!(
        attempt.get::<Option<String>, _>("remoteSha256").as_deref(),
        Some(object.plaintext_sha256.as_str())
    );
    assert_eq!(
        attempt
            .get::<Option<String>, _>("remoteMimeType")
            .as_deref(),
        Some("application/pdf")
    );
    assert!(
        attempt
            .get::<Option<chrono::NaiveDateTime>, _>("parityVerifiedAt")
            .is_some()
    );
    assert_eq!(attempt.get::<Option<String>, _>("failureCode"), None);
    assert_eq!(
        attempt.get::<Option<String>, _>("requestId").as_deref(),
        Some("req_dual")
    );
    let audits = env.audits(&object.id).await;
    assert_eq!(audits[1].2["storageStatus"], "dual_written");
}

#[tokio::test]
async fn legacy_tool_output_prefers_the_matching_canonical_object() {
    let Some(env) = env().await else { return };
    let local = env.root.path().join("legacy-output.pdf");
    std::fs::write(&local, b"local bytes").unwrap();
    let local = local.to_str().unwrap();
    env.storage
        .put_object(PutObject {
            key: "tool-output/legacy.pdf".into(),
            body: bytes::Bytes::from_static(b"canonical bytes"),
            content_type: "application/pdf".into(),
            cache_control: None,
        })
        .await
        .unwrap();
    let read = |provider: Option<&'static str>,
                key: Option<&'static str>,
                configured: Option<&'static str>| {
        let state = env.state.clone();
        let local = local.to_owned();
        async move {
            read_legacy_tool_output(
                &state,
                configured,
                LegacyToolOutput {
                    storage_path: &local,
                    storage_provider: provider,
                    object_key: key,
                },
            )
            .await
        }
    };
    let key = Some("tool-output/legacy.pdf");
    assert_eq!(
        read(Some("vps_local"), key, Some("vps_local"))
            .await
            .unwrap(),
        b"canonical bytes"
    );
    assert_eq!(
        read(Some("bunny_s3"), key, Some("vps_local"))
            .await
            .unwrap(),
        b"local bytes"
    );
    assert_eq!(
        read(Some("vps_local"), key, None).await.unwrap(),
        b"local bytes"
    );
    assert_eq!(
        read(
            Some("vps_local"),
            Some("tool-output/missing.pdf"),
            Some("vps_local")
        )
        .await
        .unwrap(),
        b"local bytes"
    );
    assert_eq!(
        read(Some(""), Some(""), Some("vps_local")).await.unwrap(),
        b"local bytes"
    );
    assert_eq!(
        read(None, None, Some("vps_local")).await.unwrap(),
        b"local bytes"
    );
    let missing = read_legacy_tool_output(
        &env.state,
        Some("vps_local"),
        LegacyToolOutput {
            storage_path: "/nonexistent/legacy.pdf",
            storage_provider: None,
            object_key: None,
        },
    )
    .await;
    assert_eq!(missing.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn opaque_keys_and_configuration_follow_typescript() {
    let key = create_opaque_object_key("evidence").unwrap();
    let parts: Vec<&str> = key.split('/').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], "evidence");
    assert!(parts[1].len() == 4 && parts[1].bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(parts[2].len() == 32 && !parts[2].contains(['+', '/', '=']));
    assert_eq!(
        assert_opaque_object_key(key.clone(), "evidence").unwrap(),
        key
    );
    for bad in [
        "derivative/ab/cd",
        "evidence//cd",
        "evidence/../cd",
        "evidence/ab/%2E%2e",
        "evidence/ab\\cd",
        "evidence/ab/c%5Cd",
        "evidence",
    ] {
        assert_eq!(
            refused(assert_opaque_object_key(bad.to_owned(), "evidence")),
            "Storage object key is not a safe controlled namespace key.",
            "{bad}"
        );
    }
    assert_eq!(
        refused(create_opaque_object_key("uploads")),
        "Storage object namespace is not registered."
    );

    let read = |pairs: &[(&str, &str)]| {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        CanonicalStorageConfig::from_environment(move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        })
    };
    assert_eq!(
        read(&[]).unwrap(),
        CanonicalStorageConfig {
            provider: "local".into(),
            required: false,
            bucket: None,
            region: None
        }
    );
    let vps = read(&[
        ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", " vps_local "),
        ("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "true"),
        ("WELLFRIEND_OBJECT_STORAGE_BUCKET", "ignored"),
    ])
    .unwrap();
    assert_eq!(vps, config());
    assert!(vps.is_required_canonical());
    assert_eq!(
        read(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "vps_local")]).unwrap_err(),
        "vps_local canonical storage requires WELLFRIEND_OBJECT_STORAGE_REQUIRED=true."
    );
    assert_eq!(
        read(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "true")]).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED=true requires provider bunny_s3, s3_compatible, or vps_local."
    );
    assert_eq!(
        read(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "yes")]).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED must be true or false."
    );
    assert_eq!(
        read(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "s3")]).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER must be local, bunny_s3, s3_compatible, or vps_local."
    );
    let bunny = read(&[
        ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "bunny_s3"),
        ("WELLFRIEND_OBJECT_STORAGE_REQUIRED", " "),
        ("WELLFRIEND_OBJECT_STORAGE_BUCKET", " zone "),
        ("WELLFRIEND_OBJECT_STORAGE_REGION", "de"),
    ])
    .unwrap();
    assert_eq!(bunny.bucket.as_deref(), Some("zone"));
    assert!(!bunny.is_required_canonical());
}

// ------------------------------------------------------------------ account-erasure purge

/// `(eventType, reasonReference)` of the erasure audit rows, sorted; they carry
/// the system actor and no policy decision.
async fn erasure_events(env: &Env, record: &StorageObjectRecord) -> Vec<(String, Option<String>)> {
    let rows = sqlx::query(
        r#"SELECT "eventType", "reasonReference", "actorType", "actorId", "policyDecisionId", "requestId"
           FROM "StorageObjectAuditEvent" WHERE "storageObjectId" = $1 AND "actorType" = 'system' ORDER BY "eventType""#,
    )
    .bind(&record.id)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    rows.iter()
        .map(|row| {
            assert_eq!(row.get::<String, _>("actorId"), "account-erasure");
            assert_eq!(row.get::<Option<String>, _>("policyDecisionId"), None);
            assert_eq!(
                row.get::<Option<String>, _>("requestId").as_deref(),
                Some("adr_fixture")
            );
            (row.get("eventType"), row.get("reasonReference"))
        })
        .collect()
}

#[tokio::test]
async fn account_erasure_verifies_missing_tool_authority_without_deleting_it() {
    let Some(env) = env().await else { return };
    let id = unique("authority");
    let resource_id = unique("orphan-tool-file");
    let key = format!("derivative/{id}");
    let bytes = b"fixture";
    let fingerprint = wf_foundation::canonical_evidence::sha256_hex(bytes);
    env.storage.put_object(PutObject {
        key: key.clone(),
        body: bytes.to_vec().into(),
        content_type: "application/octet-stream".into(),
        cache_control: None,
    }).await.unwrap();
    sqlx::query(
        r#"INSERT INTO "StorageObject" (id, "publicId", "organisationId", "workspaceId",
           "ownerPrincipalType", "ownerPrincipalId", "logicalPurpose", "resourceType", "resourceId",
           provider, bucket, "providerKey", "regionProfile", "objectNamespace", "mimeType", "sizeBytes",
           "plaintextSha256", "ciphertextSha256", "encryptionMode", "encryptionMetadata", "storageStatus",
           "verificationStatus", "retentionProfile", "deletionRequestId", "createdBy", "updatedAt")
           VALUES ($1,$2,$3,$4,'user',$5,'derivative','ToolFile',$6,'vps_local','tool-file-authority',
             $7,'local','derivative','application/octet-stream',$8,$9,$9,'none',
             jsonb_build_object('authority','ToolFile','storagePathReference',$6::text),
             'verified','verified','tool-output-ttl','adr_fixture',$5,now())"#,
    )
    .bind(&id)
    .bind(wf_foundation::ids::public_id("obj"))
    .bind(&env.organisation_id)
    .bind(&env.workspace_id)
    .bind(&env.user_id)
    .bind(&resource_id)
    .bind(&key)
    .bind(bytes.len() as i64)
    .bind(&fingerprint)
    .execute(&env.pool)
    .await
    .unwrap();
    let identity = config();
    let verify = || purge_object_for_account_erasure(
        &env.pool,
        AccountErasurePurge {
            storage: env.storage.as_ref(),
            config: &identity,
            storage_object_id: &id,
            deletion_request_id: "adr_fixture",
            now: None,
            verify_tool_file_absence: true,
        },
    );
    assert_eq!(refused(verify().await), "Tool-file bytes remain on the configured tools backend.");
    assert_eq!(env.row(&id).await["deletionState"], "ACTIVE");
    assert!(env.storage.head_object(&key).await.unwrap().is_some());
    env.storage.delete_object(&key).await.unwrap();
    assert_eq!(verify().await.unwrap(), AccountErasurePurgeOutcome::Purged);
    assert_eq!(env.row(&id).await["deletionState"], "PURGED");
}

#[tokio::test]
async fn account_erasure_purges_verified_objects_and_honours_holds() {
    let Some(env) = env().await else { return };
    let keys = RecordingKeys::new();
    let context = env.context("req_erasure");
    let erase = |id: &str, config: CanonicalStorageConfig| {
        let id = id.to_owned();
        let storage = env.storage.clone();
        let pool = env.pool.clone();
        async move {
            purge_object_for_account_erasure(
                &pool,
                AccountErasurePurge {
                    storage: storage.as_ref(),
                    config: &config,
                    storage_object_id: &id,
                    deletion_request_id: "adr_fixture",
                    verify_tool_file_absence: false,
                    now: None,
                },
            )
            .await
        }
    };
    let set = |id: String, assignment: &'static str| {
        let pool = env.pool.clone();
        async move {
            sqlx::query(&format!(
                r#"UPDATE "StorageObject" SET {assignment} WHERE id = $1"#
            ))
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    let id = unique("erase");
    let object = env
        .write(
            &context,
            &shared(&keys),
            input(&id, b"%PDF erase me", false),
        )
        .await
        .unwrap();

    // Holds and unexpired retention are reported and change nothing.
    set(object.id.clone(), r#""legalHoldState" = 'held'"#).await;
    assert_eq!(
        erase(&object.id, config()).await.unwrap(),
        AccountErasurePurgeOutcome::LegalHold
    );
    set(
        object.id.clone(),
        r#""legalHoldState" = 'none', "retainUntil" = now() + interval '1 day'"#,
    )
    .await;
    assert_eq!(
        erase(&object.id, config()).await.unwrap().as_str(),
        "retention_pending"
    );
    set(
        object.id.clone(),
        r#""retainUntil" = now() - interval '1 day'"#,
    )
    .await;
    assert_eq!(env.row(&object.id).await["deletionState"], "ACTIVE");
    // Another bucket, region or provider is refused before anything changes.
    for other in [
        CanonicalStorageConfig {
            bucket: Some("other".into()),
            ..config()
        },
        CanonicalStorageConfig {
            region: None,
            ..config()
        },
        CanonicalStorageConfig {
            provider: "s3_compatible".into(),
            ..config()
        },
    ] {
        assert_eq!(
            refused(erase(&object.id, other).await),
            "Canonical object provider identity does not match the configured storage."
        );
    }
    assert_eq!(env.row(&object.id).await["deletionState"], "ACTIVE");
    assert_eq!(
        refused(erase("missing", config()).await),
        "Canonical storage object was not found."
    );

    // A size that no longer matches the approved metadata fails the purge,
    // keeps the bytes and leaves PURGE_FAILED for a retry.
    let path = env.root.path().join(PREFIX).join(&object.provider_key);
    let original = std::fs::read(&path).unwrap();
    let mut damaged = original.clone();
    damaged.push(0);
    std::fs::write(&path, damaged).unwrap();
    assert_eq!(
        refused(erase(&object.id, config()).await),
        "Provider object size does not match approved deletion metadata."
    );
    let failed = env.row(&object.id).await;
    assert_eq!(failed["deletionState"], "PURGE_FAILED");
    assert_eq!(
        failed["lastPurgeErrorCode"],
        "STORAGE_PROVIDER_DELETE_FAILED"
    );
    assert_eq!(failed["purgeAttempts"], 1);
    assert_eq!(failed["deletionRequestId"], "adr_fixture");
    assert_eq!(failed["deletionApprovalId"], "adr_fixture");
    assert!(
        env.storage
            .head_object(&object.provider_key)
            .await
            .unwrap()
            .is_some()
    );

    // The retry skips the approval, purges, proves the object gone and tombstones.
    std::fs::write(&path, original).unwrap();
    assert_eq!(
        erase(&object.id, config()).await.unwrap(),
        AccountErasurePurgeOutcome::Purged
    );
    let purged = env.row(&object.id).await;
    assert_eq!(purged["deletionState"], "PURGED");
    assert_eq!(purged["storageStatus"], "purged");
    assert_eq!(purged["purgeAttempts"], 2);
    assert_eq!(purged["lastPurgeErrorCode"], Value::Null);
    let tombstone = purged["tombstone"].as_object().unwrap();
    assert_eq!(
        tombstone.keys().cloned().collect::<Vec<_>>(),
        ["provider", "purgedAt", "plaintextSha256", "storageObjectId"],
        "jsonb orders keys by length, then bytes"
    );
    assert_eq!(tombstone["storageObjectId"], object.public_id.as_str());
    assert_eq!(tombstone["provider"], "vps_local");
    assert_eq!(
        tombstone["plaintextSha256"],
        object.plaintext_sha256.as_str()
    );
    assert!(tombstone["purgedAt"].as_str().unwrap().ends_with('Z'));
    assert!(
        env.storage
            .head_object(&object.provider_key)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        erasure_events(&env, &object).await,
        [
            (
                "storage.deletion.approved".to_owned(),
                Some("account_erasure".to_owned())
            ),
            ("storage.purge.completed".to_owned(), None),
            ("storage.purge.failed".to_owned(), None),
            ("storage.purge.started".to_owned(), None),
            ("storage.purge.started".to_owned(), None),
        ]
    );
    let outbox: Vec<String> = env
        .outbox(&object.public_id)
        .await
        .into_iter()
        .map(|(key, _, _)| key)
        .collect();
    let public = &object.public_id;
    for key in [
        format!("storage:{public}:account-erasure:adr_fixture"),
        format!("storage:{public}:purge:1:started"),
        format!("storage:{public}:purge:1:failed"),
        format!("storage:{public}:purge:2:started"),
        format!("storage:{public}:purge:completed"),
    ] {
        assert!(outbox.contains(&key), "{key} in {outbox:?}");
    }
    // Purged is final.
    assert_eq!(
        erase(&object.id, config()).await.unwrap(),
        AccountErasurePurgeOutcome::Purged
    );
    assert_eq!(env.row(&object.id).await["purgeAttempts"], 2);

    // An object the provider no longer holds is tombstoned without a delete.
    let gone_id = unique("gone");
    let gone = env
        .write(
            &context,
            &shared(&keys),
            input(&gone_id, b"%PDF gone", false),
        )
        .await
        .unwrap();
    env.storage.delete_object(&gone.provider_key).await.unwrap();
    assert_eq!(
        erase(&gone.id, config()).await.unwrap(),
        AccountErasurePurgeOutcome::Purged
    );
    assert_eq!(env.row(&gone.id).await["deletionState"], "PURGED");
}
