//! Shared fixtures for the database tests: a pool on the disposable database
//! (`WF_CORE_TEST_DATABASE_URL`) with the OCR migrations applied, a signed-in
//! person, an in-memory object store and a request helper that signs the
//! transport facts the way the edge does.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use bytes::Bytes;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use wf_foundation::cache::Cache;
use wf_foundation::config::Config;
use wf_foundation::envelope::TestEnvelopeKeyService;
use wf_foundation::session::SessionCredentials;
use wf_foundation::state::AppState;
use wf_foundation::storage::{
    Inventory, MultipartPart, MultipartUpload, ObjectMetadata, ObjectStorage, Provider, PutObject,
    StorageError, StorageResult, StoredObject,
};
use wf_foundation::transport::{TRANSPORT_HEADER, TransportFacts, TransportKey};
use wf_ocr::OcrConfig;
pub use wf_ocr::queue::test_clock::TestClock;

const SECRET: &[u8] = b"wf-ocr-db-test-secret-0123456789abcdef0123";
pub const PEPPER: &[u8] = b"wf-ocr-test-pepper-0123456789abcdef0123456789";
/// Every OCR migration, in order: the engine's tables, page purchases,
/// templates and the dedupe hash, then the service gaps (templates built
/// from plain English, plan payments, top-up reconciliation), the ledger
/// reconciliation stamp, queue fairness, template output shaping, model
/// monitoring, operations, the AI-processing agreement, the worker's queue
/// and sweeper indexes, billing events that arrive out of order, the
/// monthly browser allowance, the guests' free runs, the core's AI
/// processing agreement reader and the AI model switch (QF-6400, which
/// seeds the registry and keeps OCR on its seeded model).
const MIGRATIONS: [&str; 16] = [
    include_str!("../../../../../../prisma/migrations/20261030000100_ocr_engine/migration.sql"),
    include_str!("../../../../../../prisma/migrations/20261030000200_ocr_billing/migration.sql"),
    include_str!("../../../../../../prisma/migrations/20261031000100_ocr_templates/migration.sql"),
    include_str!(
        "../../../../../../prisma/migrations/20261101000100_ocr_service_gaps/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261101000200_ocr_ledger_reconciliation/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261101000300_ocr_queue_fairness/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261101000500_ocr_template_shaping/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261101000600_ocr_model_monitoring/migration.sql"
    ),
    include_str!("../../../../../../prisma/migrations/20261101000700_ocr_operations/migration.sql"),
    include_str!("../../../../../../prisma/migrations/20261101000900_ocr_consent/migration.sql"),
    include_str!(
        "../../../../../../prisma/migrations/20261102000200_ocr_worker_indexes/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261102000400_ocr_billing_order/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261102200100_ocr_monthly_free_runs/migration.sql"
    ),
    include_str!("../../../../../../prisma/migrations/20261103100200_ocr_guest_runs/migration.sql"),
    // The core's AI processing agreement reader (QF-2591).
    include_str!(
        "../../../../../../prisma/migrations/20261104020000_ai_processing_agreement_reader/migration.sql"
    ),
    include_str!(
        "../../../../../../prisma/migrations/20261204090000_ocr_ai_model_switch/migration.sql"
    ),
];

static NEXT: AtomicU64 = AtomicU64::new(0);
static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

pub fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "{prefix}{nanos:x}{:x}{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

/// The test database with the OCR migration (CHECKs and the append-only
/// trigger, which `prisma db push` does not create). `None` skips the test.
pub async fn pool() -> Option<PgPool> {
    clocked_pool().await.map(|(pool, _)| pool)
}

/// [`pool`] with the database clock the queue reads (`wf_ocr::queue::DB_NOW`)
/// under the test's control: [`TestClock::set`] moves it for this pool's
/// connections only, so tests running beside it keep the real clock.
pub async fn clocked_pool() -> Option<(PgPool, TestClock)> {
    let Ok(url) = std::env::var("WF_CORE_TEST_DATABASE_URL") else {
        eprintln!("skipping: WF_CORE_TEST_DATABASE_URL is not set");
        return None;
    };
    let clock = TestClock::default();
    let pool = clock
        .install(sqlx::postgres::PgPoolOptions::new())
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(20))
        .connect(&url)
        .await
        .expect("WF_CORE_TEST_DATABASE_URL is reachable");
    // Once per test process: re-running the DDL while other tests query the
    // tables would deadlock on their locks.
    MIGRATED
        .get_or_init(|| async {
            let mut connection = pool.acquire().await.unwrap();
            sqlx::query("SELECT pg_advisory_lock(hashtext('wf-ocr-test-migration'))")
                .execute(&mut *connection)
                .await
                .unwrap();
            // The billing migration seeds the tier table (`prisma db push`
            // does not): whether it ran before on this database.
            let billing_applied = sqlx::query_scalar::<_, i64>(
                r#"SELECT COUNT(*) FROM "OcrTopUpTier" WHERE id LIKE 'ocrtier_usd%'"#,
            )
            .fetch_one(&mut *connection)
            .await
            .is_ok_and(|seeded| seeded > 0);
            let mut applied: Result<(), sqlx::Error> = Ok(());
            for (index, migration) in MIGRATIONS.iter().enumerate() {
                let mut tx = sqlx::Connection::begin(&mut *connection).await.unwrap();
                match sqlx::raw_sql(migration).execute(&mut *tx).await {
                    Ok(_) => tx.commit().await.unwrap(),
                    // Later migrations widened CHECKs earlier ones add
                    // (REVERSAL entries, reversed top-up and plan buckets,
                    // templates being built). Once rows rely on that,
                    // re-running an earlier migration cannot validate them; it
                    // has applied before, so it is skipped and the later
                    // migration re-applies its own constraints.
                    Err(sqlx::Error::Database(error))
                        if index + 1 < MIGRATIONS.len()
                            && error.code().as_deref() == Some("23514")
                            && billing_applied =>
                    {
                        tx.rollback().await.unwrap();
                    }
                    Err(error) => {
                        applied = Err(error);
                        break;
                    }
                }
            }
            sqlx::query("SELECT pg_advisory_unlock(hashtext('wf-ocr-test-migration'))")
                .execute(&mut *connection)
                .await
                .unwrap();
            applied.expect("the OCR migration applies (and re-applies)");
        })
        .await;
    Some((pool, clock))
}

/// An object store in memory, so retention and deletion can be inspected.
#[derive(Debug, Default)]
pub struct MemoryStorage {
    pub objects: Mutex<BTreeMap<String, (Bytes, String)>>,
}

impl MemoryStorage {
    pub fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    pub fn put(&self, key: &str, body: &[u8]) {
        self.objects.lock().unwrap().insert(
            key.to_owned(),
            (
                Bytes::copy_from_slice(body),
                "application/octet-stream".into(),
            ),
        );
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

#[async_trait::async_trait]
impl ObjectStorage for MemoryStorage {
    fn provider(&self) -> Provider {
        Provider::VpsLocal
    }
    fn presigned_urls(&self) -> bool {
        false
    }
    async fn put_object(&self, input: PutObject) -> StorageResult<ObjectMetadata> {
        let meta = metadata(&input.key, &input.body, &input.content_type);
        self.objects
            .lock()
            .unwrap()
            .insert(input.key, (input.body, input.content_type));
        Ok(meta)
    }
    async fn get_object(&self, key: &str) -> StorageResult<StoredObject> {
        let objects = self.objects.lock().unwrap();
        let (body, content_type) = objects
            .get(key)
            .ok_or(StorageError::Unavailable("missing".into()))?;
        Ok(StoredObject {
            metadata: metadata(key, body, content_type),
            body: body.clone(),
        })
    }
    async fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>> {
        Ok(self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .map(|(body, content_type)| metadata(key, body, content_type)))
    }
    async fn delete_object(&self, key: &str) -> StorageResult<()> {
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }
    async fn copy_object(&self, _: &str, _: &str) -> StorageResult<ObjectMetadata> {
        Err(StorageError::Invalid("copy is not used"))
    }
    async fn list_objects(
        &self,
        prefix: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        // Refuse what the real stores refuse: a prefix is a key path
        // (QF-2592: a trailing `/` passed here and failed in production).
        if let Some(prefix) = prefix {
            wf_foundation::storage::validate_relative_key(prefix)?;
        }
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
        Err(StorageError::Invalid("multipart is not used"))
    }
    async fn upload_part(
        &self,
        _: &MultipartUpload,
        _: u32,
        _: Bytes,
    ) -> StorageResult<MultipartPart> {
        Err(StorageError::Invalid("multipart is not used"))
    }
    async fn complete_multipart_upload(
        &self,
        _: &MultipartUpload,
        _: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata> {
        Err(StorageError::Invalid("multipart is not used"))
    }
    async fn abort_multipart_upload(&self, _: &MultipartUpload) -> StorageResult<()> {
        Ok(())
    }
    async fn presigned_download_url(&self, _: &str, _: Option<u32>) -> StorageResult<String> {
        Err(StorageError::Invalid("no presigning"))
    }
    async fn presigned_upload_url(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<u32>,
    ) -> StorageResult<String> {
        Err(StorageError::Invalid("no presigning"))
    }
}

pub struct Env {
    pub pool: PgPool,
    /// The database clock of `pool` (and `state.pool`).
    pub clock: TestClock,
    pub state: AppState,
    pub config: OcrConfig,
    pub app: Router,
    pub storage: Arc<MemoryStorage>,
    pub user: String,
    pub email: String,
    pub cookie: String,
}

pub fn config() -> OcrConfig {
    let mut config = OcrConfig::disabled();
    config.enabled = true;
    config.api_key_pepper = Some(Arc::from(PEPPER));
    config.key_service = Some(Arc::new(
        TestEnvelopeKeyService::with_environment(&[7_u8; 32], true, false).unwrap(),
    ));
    config.sync_wait = Duration::from_millis(400);
    config.sync_poll = Duration::from_millis(20);
    config.limits.writes_per_minute = 10_000;
    config.limits.concurrent_jobs_free = 50;
    // No agreement gate unless a test sets one (`wf_ocr::consent`): the
    // owner's wording, once written, must not change the other tests.
    config.agreement = None;
    // The legacy page-ledger tests; credit billing (QF-3240) is tested in credits_db.rs.
    config.credit_billing = false;
    config
}

/// A signed-in person (verified e-mail or not) and the OCR router.
pub async fn env(verified: bool) -> Option<Env> {
    env_with(verified, config()).await
}

/// [`env`] with the router built from `config`.
pub async fn env_with(verified: bool, config: OcrConfig) -> Option<Env> {
    let (pool, clock) = clocked_pool().await?;
    let core = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        database_url: String::new(),
        database_max_connections: 4,
        redis_url: None,
        credentials: SessionCredentials::new(false, SECRET).unwrap(),
        transport_key: TransportKey::new(SECRET).unwrap(),
        test_mode: true,
    };
    let storage = Arc::new(MemoryStorage::default());
    let state =
        AppState::from_parts(core, pool.clone(), {
            // QF-4621: spending throttles fail closed; use the test Redis when named.
            match std::env::var("WF_CORE_TEST_REDIS_URL") {
                Ok(url) if !url.is_empty() => Cache::connect(Some(&url)).await,
                _ => Cache::disabled(),
            }
        }).with_storage(storage.clone());
    let user = unique("ocr_");
    let email = format!("{user}@example.test");
    sqlx::query(
        r#"INSERT INTO "User" (id, email, name, "emailVerified", "loginOtpRequired", "updatedAt", "termsAgreedAt", "termsVersion", "privacyAgreedAt", "privacyVersion")
           VALUES ($1, $2, 'OCR Tester', $3, false, now(), now(), '2026-10-27', now(), '2026-10-27')"#,
    )
    .bind(&user)
    .bind(&email)
    .bind(verified)
    .execute(&pool)
    .await
    .unwrap();
    set_ai_processing(&pool, &user, true).await;
    let token = unique("tok");
    sqlx::query(r#"INSERT INTO "session" (id, token, "userId", "expiresAt", "createdAt", "updatedAt") VALUES ($1, $2, $3, now() + interval '1 day', now(), now())"#)
        .bind(unique("ses_"))
        .bind(&token)
        .bind(&user)
        .execute(&pool)
        .await
        .unwrap();
    let cookie = format!(
        "better-auth.session_token={}",
        state
            .config
            .credentials
            .sign(&token)
            .replace('+', "%2B")
            .replace('/', "%2F")
            .replace('=', "%3D")
    );
    let app = wf_ocr::router_with(config.clone()).with_state(state.clone());
    Some(Env {
        pool,
        clock,
        state,
        config,
        app,
        storage,
        user,
        email,
        cookie,
    })
}

pub enum Auth<'a> {
    Session,
    Key(&'a str),
    Nobody,
}

pub enum Payload<'a> {
    Empty,
    Json(Value),
    Upload {
        options: Value,
        name: &'a str,
        bytes: &'a [u8],
    },
}

pub const BOUNDARY: &str = "wfocrtestboundary";

pub fn multipart(options: &Value, name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{options}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
    pub raw: Bytes,
}

impl Env {
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        auth: Auth<'_>,
        idempotency: Option<&str>,
        payload: Payload<'_>,
    ) -> Reply {
        let facts = TransportFacts {
            public_origin: Some("https://wellfriend.dev".into()),
            client_ip: Some("203.0.113.7".into()),
            method: method.into(),
            path: path.into(),
            production: false,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut request = Request::builder().method(method).uri(path).header(
            TRANSPORT_HEADER,
            self.state.config.transport_key.sign(&facts, now),
        );
        request = match auth {
            Auth::Session => request.header("cookie", &self.cookie),
            Auth::Key(key) => request.header("authorization", format!("Bearer {key}")),
            Auth::Nobody => request,
        };
        if let Some(key) = idempotency {
            request = request.header("idempotency-key", key);
        }
        let body = match payload {
            Payload::Empty => Body::empty(),
            Payload::Json(value) => {
                request = request.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            Payload::Upload {
                options,
                name,
                bytes,
            } => {
                request = request.header(
                    "content-type",
                    format!("multipart/form-data; boundary={BOUNDARY}"),
                );
                Body::from(multipart(&options, name, bytes))
            }
        };
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let raw = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&raw).unwrap_or(Value::Null),
            raw,
        }
    }

    /// A request from `client_ip` with the given headers and no other
    /// credential (a Studio guest when no session or key is among them).
    pub async fn call_as(
        &self,
        method: &str,
        path: &str,
        client_ip: &str,
        headers: &[(&str, String)],
        payload: Payload<'_>,
    ) -> Reply {
        let facts = TransportFacts {
            public_origin: Some("https://wellfriend.dev".into()),
            client_ip: Some(client_ip.into()),
            method: method.into(),
            path: path.into(),
            production: false,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut request = Request::builder().method(method).uri(path).header(
            TRANSPORT_HEADER,
            self.state.config.transport_key.sign(&facts, now),
        );
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let body = match payload {
            Payload::Empty => Body::empty(),
            Payload::Json(value) => {
                request = request.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            Payload::Upload {
                options,
                name,
                bytes,
            } => {
                request = request.header(
                    "content-type",
                    format!("multipart/form-data; boundary={BOUNDARY}"),
                );
                Body::from(multipart(&options, name, bytes))
            }
        };
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let raw = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&raw).unwrap_or(Value::Null),
            raw,
        }
    }

    /// A request with no sign-in and the given headers (the provider's webhook).
    pub async fn call_raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: String,
    ) -> Reply {
        let facts = TransportFacts {
            public_origin: Some("https://wellfriend.dev".into()),
            client_ip: Some("203.0.113.8".into()),
            method: method.into(),
            path: path.into(),
            production: false,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut request = Request::builder().method(method).uri(path).header(
            TRANSPORT_HEADER,
            self.state.config.transport_key.sign(&facts, now),
        );
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let raw = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&raw).unwrap_or(Value::Null),
            raw,
        }
    }

    /// Takes `runs` of this person's free browser runs this UTC month (the
    /// database's clock, `wf_ocr::allowance`), as jobs that never existed.
    pub async fn take_free_runs(&self, runs: i64) {
        sqlx::query(&format!(
            r#"INSERT INTO "OcrMonthlyFreeRun" (id, "userId", month, "jobId", pages, "createdAt")
               SELECT $1 || n, $2, to_char({}, 'YYYY-MM'), $1 || 'job' || n, 1, now() FROM generate_series(1, $3) AS n"#,
            wf_ocr::queue::DB_NOW
        ))
        .bind(unique("ocrfree_"))
        .bind(&self.user)
        .bind(runs)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// Uses up this month's free browser runs, so browser jobs are charged
    /// from the page balance (tests of browser charging).
    pub async fn use_up_free_runs(&self) {
        self.take_free_runs(wf_ocr::allowance::FREE_RUNS_PER_MONTH)
            .await;
    }

    /// A new API key of this person (`live` or `test`).
    pub async fn key(&self, mode: &str) -> (String, String) {
        let reply = self
            .call(
                "POST",
                "/api/ocr/v1/keys",
                Auth::Session,
                Some(&unique("k")),
                Payload::Json(serde_json::json!({ "name": "t", "mode": mode })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        (
            reply.body["id"].as_str().unwrap().to_owned(),
            reply.body["key"].as_str().unwrap().to_owned(),
        )
    }
}

/// Accept (as sign-up and the legal gate record it) or withdraw (as the
/// AI processing settings do) the account's AI processing agreement.
pub async fn set_ai_processing(pool: &PgPool, user: &str, accepted: bool) {
    sqlx::query(r#"UPDATE "User" SET "aiProcessingAllowed" = $2 WHERE id = $1"#)
        .bind(user)
        .bind(accepted)
        .execute(pool)
        .await
        .unwrap();
    if accepted {
        sqlx::query(
            r#"INSERT INTO "UserConsent" (id, "userId", type, version, "agreedAt", method, flow, "requestId")
               VALUES ($1, $2, 'ai_processing', $3, clock_timestamp(), 'ai_processing_agreement', 'test', $1)"#,
        )
        .bind(unique("consent_"))
        .bind(user)
        .bind(wf_ocr::consent::AI_PROCESSING_VERSION)
        .execute(pool)
        .await
        .unwrap();
    } else {
        sqlx::query(r#"UPDATE "UserConsent" SET revoked = true, "revokedAt" = clock_timestamp() WHERE "userId" = $1 AND type = 'ai_processing' AND revoked = false"#)
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
    }
}
