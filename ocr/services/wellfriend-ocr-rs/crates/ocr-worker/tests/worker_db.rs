//! The worker end to end against PostgreSQL: a job goes from its intake task
//! to stored outputs through wf-ocr's queue, lifecycle and ledger, with the
//! engine behind the `PageEngine` seam.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL` (a disposable database; the
//! OCR migration is applied here, as wf-ocr's tests do). Jobs are created
//! with the same rows `POST /api/ocr/v1/jobs` writes (`wf_ocr::jobs`), and
//! every worker pass is scoped to the test's own job (`Worker::tick_job`), so
//! tests sharing the database never take each other's tasks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDateTime;
use ocr_core::{BoxN, Geometry, OcrDocument, OcrErrorCode, Page, PageKind, PageUnit};
use ocr_pipeline::mock::PLACEHOLDER;
use ocr_store::{CheckpointStore, MemoryObjectStorage, PgCheckpointStore};
use ocr_worker::PipelineEngine;
use ocr_worker::engine::{JobOptions, PageEngine, PageFailure, PageRun, RunContext};
use ocr_worker::service::{Settings, TaskOutcome, Worker, worker_state};
use serde_json::{Value, json};
use sqlx::PgPool;
use wf_foundation::envelope::TestEnvelopeKeyService;
use wf_foundation::storage::SharedStorage;
use wf_foundation::time::now;
use wf_ocr::OcrConfig;
use wf_ocr::ledger::Source;
use wf_ocr::ledger::db as ledger;
use wf_ocr::lifecycle::{self, JobStatus};
use wf_ocr::queue::test_clock::TestClock;
use wf_ocr::webhooks::{Outgoing, SendFuture, Sender};
use wf_ocr::{secrets, store};

/// Every OCR migration, in order: the engine's tables, page purchases,
/// templates and the dedupe hash, then the service gaps (templates built
/// from plain English, plan payments, top-up reconciliation), the ledger
/// reconciliation stamp, queue fairness, template output shaping, model
/// monitoring, operations, the AI-processing agreement, the worker's queue
/// and sweeper indexes, billing events that arrive out of order, the
/// monthly browser allowance and the AI model switch (QF-6400).
const MIGRATIONS: [&str; 14] = [
    include_str!("../../../../../prisma/migrations/20261030000100_ocr_engine/migration.sql"),
    include_str!("../../../../../prisma/migrations/20261030000200_ocr_billing/migration.sql"),
    include_str!("../../../../../prisma/migrations/20261031000100_ocr_templates/migration.sql"),
    include_str!("../../../../../prisma/migrations/20261101000100_ocr_service_gaps/migration.sql"),
    include_str!(
        "../../../../../prisma/migrations/20261101000200_ocr_ledger_reconciliation/migration.sql"
    ),
    include_str!(
        "../../../../../prisma/migrations/20261101000300_ocr_queue_fairness/migration.sql"
    ),
    include_str!(
        "../../../../../prisma/migrations/20261101000500_ocr_template_shaping/migration.sql"
    ),
    include_str!(
        "../../../../../prisma/migrations/20261101000600_ocr_model_monitoring/migration.sql"
    ),
    include_str!("../../../../../prisma/migrations/20261101000700_ocr_operations/migration.sql"),
    include_str!("../../../../../prisma/migrations/20261101000900_ocr_consent/migration.sql"),
    include_str!(
        "../../../../../prisma/migrations/20261102000200_ocr_worker_indexes/migration.sql"
    ),
    include_str!("../../../../../prisma/migrations/20261102000400_ocr_billing_order/migration.sql"),
    include_str!(
        "../../../../../prisma/migrations/20261102200100_ocr_monthly_free_runs/migration.sql"
    ),
    include_str!(
        "../../../../../prisma/migrations/20261204090000_ocr_ai_model_switch/migration.sql"
    ),
];
static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
/// Held by the tests that sweep the whole database at the real time and by
/// the one that runs an intake on a clock hours behind it: a real-time sweep
/// in between would find that intake's job stuck and fail it.
static WHOLE_DATABASE_SWEEP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn unique(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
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

/// The test database, with the database clock the queue reads
/// (`wf_ocr::queue::DB_NOW`) under this pool's [`TestClock`]: a test moves it
/// to step past a retry's delay or a backoff, other tests keep the real one.
async fn pool() -> Option<(PgPool, TestClock)> {
    // QF-4700: every worker test runs its CPU stages in isolated children of
    // the real worker binary, as the service does.
    ocr_worker::sandbox::configure(ocr_worker::sandbox::Isolation::Child(
        ocr_worker::sandbox::ChildLimits::from_lookup(
            env!("CARGO_BIN_EXE_wellfriend-ocr-worker").into(),
            |_| None,
        ),
    ));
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
    MIGRATED
        .get_or_init(|| async {
            let mut connection = pool.acquire().await.unwrap();
            sqlx::query("SELECT pg_advisory_lock(hashtext('wf-ocr-test-migration'))")
                .execute(&mut *connection)
                .await
                .unwrap();
            let mut applied: Result<(), sqlx::Error> = Ok(());
            for (index, migration) in MIGRATIONS.iter().enumerate() {
                let mut tx = sqlx::Connection::begin(&mut *connection).await.unwrap();
                match sqlx::raw_sql(migration).execute(&mut *tx).await {
                    Ok(_) => tx.commit().await.unwrap(),
                    // A later migration widened a CHECK an earlier one adds
                    // (templates being built, reversed plan buckets); once rows
                    // rely on that, the earlier one cannot re-validate them. It
                    // has applied before, so it is skipped and the later one
                    // re-applies its own constraints (as wf-ocr's tests do).
                    Err(sqlx::Error::Database(error))
                        if index + 1 < MIGRATIONS.len()
                            && error.code().as_deref() == Some("23514") =>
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

fn ocr_config() -> OcrConfig {
    let mut config = OcrConfig::disabled();
    config.enabled = true;
    config.key_service = Some(Arc::new(
        TestEnvelopeKeyService::with_environment(&[7_u8; 32], true, false).unwrap(),
    ));
    config
}

/// A webhook receiver that records instead of sending.
#[derive(Default)]
struct Recorder(Mutex<Vec<Outgoing>>);

impl Sender for Recorder {
    fn send<'a>(&'a self, request: &'a Outgoing) -> SendFuture<'a> {
        self.0.lock().unwrap().push(request.clone());
        Box::pin(async { Ok(204) })
    }
}

/// A test engine: the pipeline on the placeholder model behind a script of
/// failures per page (popped one per call), optionally hanging forever (a
/// crash).
struct Scripted {
    inner: PipelineEngine,
    failures: Mutex<Vec<(u32, VecDeque<PageFailure>)>>,
    hang: bool,
    calls: Mutex<Vec<u32>>,
}

impl Scripted {
    fn new() -> Self {
        Scripted {
            inner: PipelineEngine::mock(None).unwrap(),
            failures: Mutex::new(Vec::new()),
            hang: false,
            calls: Mutex::new(Vec::new()),
        }
    }
    fn failing(self, page: u32, failures: Vec<PageFailure>) -> Self {
        self.failures.lock().unwrap().push((page, failures.into()));
        self
    }
    fn hanging() -> Self {
        Scripted {
            hang: true,
            ..Scripted::new()
        }
    }
    fn calls(&self) -> Vec<u32> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl PageEngine for Scripted {
    async fn run_page(
        &self,
        unit: &PageUnit,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> Result<PageRun, PageFailure> {
        self.calls.lock().unwrap().push(unit.page_no);
        if self.hang {
            std::future::pending::<()>().await;
        }
        let scripted = self
            .failures
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(page, _)| *page == unit.page_no)
            .and_then(|(_, queue)| {
                if queue.len() > 1 {
                    queue.pop_front()
                } else {
                    queue.front().cloned()
                }
            });
        match scripted {
            Some(failure) => Err(failure),
            None => self.inner.run_page(unit, opts, cx).await,
        }
    }
}

/// The pipeline on the ground-truth model, built per page from the unit
/// the worker hands it (the truth's boxes are on the page as the worker
/// renders it). Pages without truth never reach a model.
struct TruthPipeline {
    truth: Vec<Page>,
    pages_read: Mutex<Vec<u32>>,
}

#[async_trait]
impl PageEngine for TruthPipeline {
    async fn run_page(
        &self,
        unit: &PageUnit,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> Result<PageRun, PageFailure> {
        let oracle = ocr_pipeline::testing::truth_oracle(
            &self.truth,
            std::slice::from_ref(unit),
            &ocr_pipeline::PreprocessSettings::default(),
        )
        .expect("the truth maps onto the page");
        let models = ocr_pipeline::testing::truth_engine(oracle).unwrap();
        let run = PipelineEngine::new(models).run_page(unit, opts, cx).await;
        if run.as_ref().is_ok_and(|r| r.model_calls > 0) {
            self.pages_read.lock().unwrap().push(unit.page_no);
        }
        run
    }
}

/// A truth page's boxes moved onto a PDF page that draws its image in the
/// fixture's image box (`cm 540 0 0 720 36 36` on US Letter).
fn onto_letter_page(mut page: Page, page_no: u32) -> Page {
    let map = |b: BoxN| {
        BoxN::new(
            (36.0 + b.x0 * 540.0) / 612.0,
            (36.0 + b.y0 * 720.0) / 792.0,
            (36.0 + b.x1 * 540.0) / 612.0,
            (36.0 + b.y1 * 720.0) / 792.0,
        )
    };
    let geo = |g: &mut Geometry| *g = Geometry::from_box(map(g.bbox));
    page.page_no = page_no;
    for block in &mut page.blocks {
        geo(&mut block.geometry);
        for paragraph in &mut block.paragraphs {
            geo(&mut paragraph.geometry);
            for line in &mut paragraph.lines {
                geo(&mut line.geometry);
                for word in &mut line.words {
                    geo(&mut word.geometry);
                    word.symbols.clear();
                }
            }
        }
    }
    for table in &mut page.tables {
        geo(&mut table.geometry);
        for cell in &mut table.cells {
            geo(&mut cell.geometry);
        }
    }
    for element in &mut page.selection_elements {
        geo(&mut element.geometry);
    }
    page
}

struct Env {
    pool: PgPool,
    /// The database clock of `pool` (and every worker built from it).
    clock: TestClock,
    storage: Arc<MemoryObjectStorage>,
    ocr: OcrConfig,
    user: String,
}

impl Env {
    async fn new() -> Option<Env> {
        let (pool, clock) = pool().await?;
        let user = unique("ocrw_");
        assert!(
            ledger::grant_free(&pool, &user, &format!("{user}@example.test"), true, now())
                .await
                .unwrap()
        );
        Some(Env {
            pool,
            clock,
            storage: Arc::new(MemoryObjectStorage::new()),
            ocr: ocr_config(),
            user,
        })
    }

    fn worker(&self, id: &str, engine: Arc<dyn PageEngine>, config: OcrConfig) -> Arc<Worker> {
        self.worker_with(id, engine, config, 4)
    }

    fn worker_with(
        &self,
        id: &str,
        engine: Arc<dyn PageEngine>,
        config: OcrConfig,
        concurrency: usize,
    ) -> Arc<Worker> {
        let settings = Settings {
            worker_id: id.to_owned(),
            concurrency,
            outage_retry: Duration::from_secs(60),
            ..Settings::default()
        };
        Arc::new(self.build_worker(engine, config, settings, None))
    }

    /// A worker with its own settings and, optionally, its own checkpoint store.
    fn build_worker(
        &self,
        engine: Arc<dyn PageEngine>,
        config: OcrConfig,
        settings: Settings,
        checkpoints: Option<Arc<dyn CheckpointStore>>,
    ) -> Worker {
        let storage: SharedStorage = self.storage.clone();
        let checkpoints = checkpoints.unwrap_or_else(|| {
            Arc::new(PgCheckpointStore::new(self.pool.clone(), storage.clone()))
        });
        Worker::new(
            worker_state(self.pool.clone(), storage, 4),
            config,
            settings,
            engine,
            checkpoints,
            Arc::new(Recorder::default()),
        )
    }

    /// Another person on the same database and object store.
    async fn other_person(&self) -> Env {
        let user = unique("ocrw_");
        assert!(
            ledger::grant_free(
                &self.pool,
                &user,
                &format!("{user}@example.test"),
                true,
                now()
            )
            .await
            .unwrap()
        );
        Env {
            pool: self.pool.clone(),
            clock: self.clock.clone(),
            storage: self.storage.clone(),
            ocr: self.ocr.clone(),
            user,
        }
    }

    /// The rows `POST /api/ocr/v1/jobs` writes: the job (input stored) and
    /// its intake task, with the file password sealed in the payload.
    async fn submit(
        &self,
        name: &str,
        bytes: &[u8],
        options: Value,
        password: Option<&str>,
    ) -> String {
        let job = format!("ocrjob_{}", unique("t"));
        let at = now();
        let input_key = store::input_key(&self.user, &job, name).unwrap();
        self.storage
            .put(&input_key, bytes, "application/octet-stream");
        let mut payload = json!({ "maxPages": 2000, "sync": false });
        if let Some(password) = password {
            let sealed = secrets::seal(
                self.ocr.key_service.as_deref(),
                &secrets::context("file-password", &self.user, &job),
                password.as_bytes(),
            )
            .await
            .unwrap();
            payload["password"] = sealed.to_json();
        }
        let mut options_json = json!({ "mode": "read", "features": ["text"], "outputs": ["json"], "quality": "standard", "languages": [], "save_history": false });
        for (key, value) in options.as_object().unwrap() {
            options_json[key] = value.clone();
        }
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query(
            r#"INSERT INTO "OcrJob" (id, "userId", "apiKeyId", channel, mode, engine, status, "testMode", quality, options, "inputKey", "inputName",
                 "inputMediaType", "inputBytes", "inputSha256", "pageCount", "pagesDone", "pagesFailed", "pagesCharged", "pagesFree",
                 "idempotencyKey", "webhookUrl", "inputExpiresAt", "retentionExpiresAt", "startedAt", "completedAt", "createdAt", "updatedAt")
               VALUES ($1, $2, NULL, 'api', 'read', 'read-v1', 'queued', false, 'standard', $3, $4, $5, 'application/pdf', $6, $7, NULL, 0, 0, 0, 0,
                 $8, NULL, $9, $10, NULL, NULL, $11, $11)"#,
        )
        .bind(&job)
        .bind(&self.user)
        .bind(&options_json)
        .bind(&input_key)
        .bind(name)
        .bind(bytes.len() as i32)
        .bind(ocr_core::sha256_hex(bytes))
        .bind(unique("idem"))
        .bind(at + chrono::Duration::hours(24))
        .bind(at + chrono::Duration::hours(24))
        .bind(at)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
                 payload, "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 0, 'intake', 'queued', 0, 5, 1, $4, $5, $4, $4)"#,
        )
        .bind(format!("ocrtask_{}", unique("i")))
        .bind(&job)
        .bind(&self.user)
        .bind(at)
        .bind(&payload)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        job
    }

    /// A registered endpoint subscribed to every event (secret columns are
    /// placeholders: these tests check what is queued, not delivery).
    async fn webhook_endpoint(&self) {
        sqlx::query(
            r#"INSERT INTO "OcrWebhookEndpoint" (id, "userId", url, events, status, "secretCiphertext", "secretEncryption", "secretWrappedKey",
                 "secretSha256", "secretLast4", "consecutiveFailures", "createdAt", "updatedAt")
               VALUES ($1, $2, 'https://93.184.215.14/hook', ARRAY['ocr.page.completed','ocr.job.completed','ocr.job.failed'], 'active',
                 '\x00'::bytea, '{}'::jsonb, 'none', 'none', 'none', 0, now(), now())"#,
        )
        .bind(unique("ocrwh_"))
        .bind(&self.user)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn job(&self, job: &str) -> lifecycle::JobRow {
        lifecycle::load_job(&self.pool, &self.user, job)
            .await
            .unwrap()
            .unwrap()
    }

    /// Ticks the job until it is terminal (or `max` passes).
    async fn run_job(
        &self,
        worker: &Arc<Worker>,
        job: &str,
        at: NaiveDateTime,
        max: usize,
    ) -> lifecycle::JobRow {
        for _ in 0..max {
            if self.job(job).await.status.terminal() {
                break;
            }
            worker.tick_job(job, at).await;
        }
        self.job(job).await
    }

    /// (used, reserved) of the free API bucket.
    async fn api_bucket(&self) -> (i64, i64) {
        let bucket = ledger::buckets(&self.pool, &self.user)
            .await
            .unwrap()
            .into_iter()
            .find(|b| b.view.source == Source::FreeApi)
            .unwrap()
            .view;
        (bucket.used, bucket.reserved)
    }

    async fn page_statuses(&self, job: &str) -> Vec<(i32, String, bool)> {
        sqlx::query_as(r#"SELECT "pageNo", status, charged FROM "OcrPage" WHERE "jobId" = $1 ORDER BY "pageNo""#)
            .bind(job)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn assert_books_balance(&self) {
        assert_eq!(
            ledger::reconcile(&self.pool, &self.user).await.unwrap(),
            Vec::<String>::new()
        );
    }
}

const INVOICE_LINES: [&str; 2] = [
    "Invoice 1042 for consulting services in March",
    "Total 12.50 due within thirty days of receipt",
];

fn text_pdf(pages: &[&[&str]]) -> Vec<u8> {
    let pages: Vec<_> = pages
        .iter()
        .map(|lines| ocr_raster::fixtures::text_page(lines))
        .collect();
    ocr_raster::fixtures::pdf(&pages)
}

/// A PNG with dark bars where text would be (ink for the blank check).
fn inked_png() -> Vec<u8> {
    inked_png_lines(12)
}

/// [`inked_png`] with `lines` bars: a different page.
fn inked_png_lines(lines: u32) -> Vec<u8> {
    let (w, h) = (600u32, 800u32);
    let mut raw = vec![255u8; (w * h * 3) as usize];
    for line in 0..lines {
        for x in 60..(300 + line * 15) {
            for y in (80 + line * 50)..(96 + line * 50) {
                if (x / 9) % 4 != 3 {
                    let at = ((y * w + x) * 3) as usize;
                    raw[at..at + 3].copy_from_slice(&[20, 20, 20]);
                }
            }
        }
    }
    ocr_raster::encode_png(&ocr_raster::RgbImage::from_raw(w, h, raw).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_from_intake_to_outputs_and_charges_only_pages_that_were_read() {
    let Some(env) = Env::new().await else { return };
    env.webhook_endpoint().await;
    // Three pages: text, blank, text. The engine refuses page 3. (A text
    // layer needs 50 characters to be trusted without a read.)
    let pdf = ocr_raster::fixtures::encrypt(
        &text_pdf(&[
            &[INVOICE_LINES[0], INVOICE_LINES[1]],
            &[],
            &["Refused page"],
        ]),
        "open sesame",
        "owner",
    );
    let job = env
        .submit(
            "scan.pdf",
            &pdf,
            json!({ "outputs": ["json", "txt", "markdown", "searchable_pdf", "hocr"] }),
            Some("open sesame"),
        )
        .await;
    let engine = Arc::new(Scripted::new().failing(
        3,
        vec![PageFailure::Final {
            code: OcrErrorCode::ContentRefused,
            detail: "refused".into(),
        }],
    ));
    let worker = env.worker("worker-e2e", engine.clone(), env.ocr.clone());

    // Pass 1: intake opens the password, counts three pages, stores each unit, reserves three pages.
    let first = worker.tick_job(&job, now()).await;
    assert_eq!(
        first.outcomes,
        [("intake:0".to_owned(), TaskOutcome::Completed)]
    );
    let row = env.job(&job).await;
    assert_eq!((row.status, row.page_count), (JobStatus::Running, Some(3)));
    assert_eq!(
        env.api_bucket().await,
        (0, 3),
        "three pages held before any engine work"
    );
    let payload: Value = sqlx::query_scalar(
        r#"SELECT payload FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'intake'"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        payload,
        json!({}),
        "the sealed password is gone after intake"
    );
    let checkpoints: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrStageCheckpoint" WHERE "jobId" = $1 AND stage = 'intake'"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(checkpoints, 3);

    // Pass 2: the pages. Pass 3: finalize.
    let second = worker.tick_job(&job, now()).await;
    assert_eq!(second.leased, 3);
    let row = env.run_job(&worker, &job, now(), 4).await;
    assert_eq!(row.status, JobStatus::PartiallyCompleted);
    assert_eq!(
        (
            row.pages_done,
            row.pages_failed,
            row.pages_charged,
            row.pages_free
        ),
        (2, 1, 1, 1)
    );
    assert_eq!(
        env.page_statuses(&job).await,
        [
            (1, "succeeded".into(), true),
            (2, "blank".into(), false),
            (3, "failed".into(), false)
        ]
    );
    assert_eq!(
        env.api_bucket().await,
        (1, 0),
        "one page charged, two released"
    );
    env.assert_books_balance().await;

    // Outputs: the canonical document plus every requested format, under the job's prefix.
    let document_key = store::document_key(&env.user, &job).unwrap();
    assert_eq!(row.result_key.as_deref(), Some(document_key.as_str()));
    let document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&document_key).unwrap()).unwrap();
    assert_eq!(
        document
            .pages
            .iter()
            .map(|p| (p.page_no, p.charged))
            .collect::<Vec<_>>(),
        [(1, true), (2, false)]
    );
    assert_eq!(
        document.pages[0].text(),
        INVOICE_LINES.join("\n"),
        "the text layer is read"
    );
    assert_eq!(
        document
            .failed_pages
            .iter()
            .map(|f| (f.page_no, f.code.as_str()))
            .collect::<Vec<_>>(),
        [(3, "content_refused")]
    );
    assert_eq!(
        (document.usage.pages_charged, document.usage.pages_free),
        (1, 1)
    );
    for format in ["txt", "markdown", "searchable_pdf", "hocr"] {
        let key = store::output_key(&env.user, &job, format).unwrap();
        assert!(
            env.storage.bytes(&key).is_some_and(|b| !b.is_empty()),
            "{format} stored"
        );
    }
    let lower = String::from_utf8_lossy(&env.storage.bytes(&document_key).unwrap()).to_lowercase();
    for name in wf_ocr::FORBIDDEN_NAMES {
        assert!(!lower.contains(name), "the result names {name}");
    }
    assert!(
        env.storage
            .keys()
            .iter()
            .all(|k| k.starts_with(&format!("ocr/{}/{job}/", env.user)))
    );

    // Webhooks: one page event (page 1) and the job event, queued for delivery.
    let events: Vec<String> = sqlx::query_scalar(
        r#"SELECT event FROM "OcrWebhookDelivery" WHERE "jobId" = $1 ORDER BY event"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(events, ["ocr.job.completed", "ocr.page.completed"]);
    assert_eq!(engine.calls().iter().filter(|p| **p == 3).count(), 1);
    // The engine read two pages (the refused one reports no cost) in the free
    // lane: the free tier's daily cap and the spend alert see them.
    let spent: (i64, bool) = sqlx::query_as(
        r#"SELECT COALESCE(SUM(pages), 0)::bigint, bool_and(free) FROM "OcrSpendDay" WHERE "userId" = $1 AND mode = 'read'"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(spent, (2, true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_through_the_pipeline_with_the_truth_model_and_charges_only_read_pages() {
    let Some(env) = Env::new().await else { return };
    // A text-layer page, a scanned page (a synthetic page drawn as an
    // image) and a blank page.
    let lib = ocr_eval::synth::FontLibrary::load_default();
    let scan = ocr_eval::synth::generate(
        &ocr_eval::synth::SynthSpec::clean(11, ocr_eval::synth::Layout::SingleColumn, 150.0),
        &lib,
    )
    .expect("the repository fonts load");
    let pdf = ocr_raster::fixtures::pdf(&[
        ocr_raster::fixtures::text_page(&INVOICE_LINES),
        ocr_raster::fixtures::FixturePage {
            image: Some((scan.image.width, scan.image.height, scan.image.data.clone())),
            ..Default::default()
        },
        ocr_raster::fixtures::FixturePage::default(),
    ]);
    let truth = onto_letter_page(scan.truth.clone(), 2);
    let job = env
        .submit(
            "mixed.pdf",
            &pdf,
            json!({ "outputs": ["json", "txt", "searchable_pdf", "textract_json", "alto"] }),
            None,
        )
        .await;
    let engine = Arc::new(TruthPipeline {
        truth: vec![truth.clone()],
        pages_read: Mutex::new(Vec::new()),
    });
    let worker = env.worker("worker-pipeline", engine.clone(), env.ocr.clone());
    // Intake renders the PDF pages and the pipeline reads them, which takes
    // seconds in debug builds: each pass leases at the current time.
    for _ in 0..6 {
        if env.job(&job).await.status.terminal() {
            break;
        }
        worker.tick_job(&job, now()).await;
    }
    let row = env.job(&job).await;
    assert_eq!(row.status, JobStatus::Completed);
    assert_eq!(
        (
            row.pages_done,
            row.pages_failed,
            row.pages_charged,
            row.pages_free
        ),
        (3, 0, 2, 1)
    );
    assert_eq!(
        env.page_statuses(&job).await,
        [
            (1, "succeeded".into(), true),
            (2, "succeeded".into(), true),
            (3, "blank".into(), false)
        ]
    );
    assert_eq!(
        env.api_bucket().await,
        (2, 0),
        "two pages read and charged, the blank one released"
    );
    env.assert_books_balance().await;
    assert_eq!(
        *engine.pages_read.lock().unwrap(),
        [2],
        "only the scanned page called a model"
    );
    // Every model call is recorded for live monitoring, on the page that made it.
    let calls: Vec<(Option<i32>, String, String, String)> = sqlx::query_as(
        r#"SELECT "pageNo", role, "modelKey", outcome FROM "OcrModelCall" WHERE "jobId" = $1 ORDER BY "createdAt", id"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert!(!calls.is_empty(), "the scanned page's calls are recorded");
    assert!(
        calls
            .iter()
            .all(|(page, _, model, outcome)| *page == Some(2)
                && !model.is_empty()
                && outcome == "ok"),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|(_, role, ..)| role == "transcribe"),
        "{calls:?}"
    );

    let document_key = store::document_key(&env.user, &job).unwrap();
    assert_eq!(row.result_key.as_deref(), Some(document_key.as_str()));
    let document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&document_key).unwrap()).unwrap();
    assert_eq!(
        document
            .pages
            .iter()
            .map(|p| (p.page_no, p.kind, p.charged))
            .collect::<Vec<_>>(),
        [
            (1, PageKind::BornDigital, true),
            (2, PageKind::Scanned, true),
            (3, PageKind::Blank, false)
        ]
    );
    assert_eq!(document.pages[0].text(), INVOICE_LINES.join("\n"));
    let read: Vec<&str> = document.pages[1]
        .words()
        .map(|(_, w)| w.text.as_str())
        .collect();
    let expected: Vec<&str> = truth.words().map(|(_, w)| w.text.as_str()).collect();
    assert_eq!(read, expected, "the scanned page's words, in reading order");
    assert_eq!(
        (document.usage.pages_charged, document.usage.pages_free),
        (2, 1)
    );
    for format in ["txt", "searchable_pdf", "textract_json", "alto"] {
        let key = store::output_key(&env.user, &job, format).unwrap();
        assert!(
            env.storage.bytes(&key).is_some_and(|b| !b.is_empty()),
            "{format} stored"
        );
    }
    let txt = String::from_utf8(
        env.storage
            .bytes(&store::output_key(&env.user, &job, "txt").unwrap())
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(txt.contains(INVOICE_LINES[0]) && txt.contains(expected[0]));
    let lower = String::from_utf8_lossy(&env.storage.bytes(&document_key).unwrap()).to_lowercase();
    for name in wf_ocr::FORBIDDEN_NAMES {
        assert!(!lower.contains(name), "the result names {name}");
    }
    // The pipeline's stage checkpoints are stored under the job, next to
    // the worker's own intake and page checkpoints. The page result is
    // stored once, under the worker's `page` key: the pipeline's copy of it
    // (`pipeline_page`, the same bytes) is not kept.
    let stages: Vec<String> = sqlx::query_scalar(
        r#"SELECT DISTINCT stage FROM "OcrStageCheckpoint" WHERE "jobId" = $1 ORDER BY stage"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    for stage in ["intake", "page", "pipeline_read", "pipeline_verify"] {
        assert!(stages.iter().any(|s| s == stage), "{stage} in {stages:?}");
    }
    assert!(
        !stages.iter().any(|s| s == "pipeline_page"),
        "the page result is stored once: {stages:?}"
    );
    let prefix = format!("ocr/{}/{job}/stages/", env.user);
    assert!(
        !env.storage
            .keys()
            .iter()
            .any(|k| k.starts_with(&prefix) && k.contains("/pipeline_page-")),
        "no second copy of a page result in storage"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_lease_is_re_leased_and_a_page_is_never_charged_twice() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "two.pdf",
            &text_pdf(&[&["Page one"], &["Page two"]]),
            json!({}),
            None,
        )
        .await;
    let live = env.worker_with("worker-live", Arc::new(Scripted::new()), env.ocr.clone(), 1);
    live.tick_job(&job, now()).await; // intake

    // A worker leases both page tasks and dies mid-page (its engine never returns).
    let dead_engine = Arc::new(Scripted::hanging());
    let dead = env.worker("worker-dead", dead_engine.clone(), env.ocr.clone());
    let crashed = {
        let (dead, job) = (dead.clone(), job.clone());
        tokio::spawn(async move { dead.tick_job(&job, now()).await })
    };
    for _ in 0..500 {
        if dead_engine.calls().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        dead_engine.calls().len(),
        2,
        "both pages are held by the dead worker"
    );
    crashed.abort();
    assert_eq!(
        live.tick_job(&job, now()).await.leased,
        0,
        "its leases still run"
    );
    assert_eq!(
        env.api_bucket().await,
        (0, 2),
        "nothing charged by the crash"
    );

    // Once the leases expire (on the database's clock, which every lease
    // runs on) another worker re-leases page 1 and reads it.
    expire_leases(&env, &job).await;
    let later = now() + chrono::Duration::minutes(6);
    let report = live.tick_job(&job, later).await;
    assert_eq!(
        report.outcomes,
        [("page:1".to_owned(), TaskOutcome::Completed)]
    );
    assert_eq!(env.api_bucket().await, (1, 1));

    // Page 1's task is made to look as if that worker settled the page and
    // died before completing the task. Re-leased, the page reuses its stored
    // result (no engine call) and the ledger records nothing new.
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'leased', "leaseOwner" = 'worker-dead',
             "leaseExpiresAt" = (now() AT TIME ZONE 'UTC') - interval '1 second'
           WHERE "jobId" = $1 AND stage = 'page' AND "pageNo" = 1"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    let again = Arc::new(Scripted::new());
    let rerun = env.worker_with("worker-rerun", again.clone(), env.ocr.clone(), 1);
    let even_later = later + chrono::Duration::minutes(6);
    let report = rerun.tick_job(&job, even_later).await;
    assert_eq!(
        report.outcomes,
        [("page:1".to_owned(), TaskOutcome::Completed)]
    );
    assert!(
        again.calls().is_empty(),
        "the stored page result is reused, no engine call"
    );
    assert_eq!(
        env.api_bucket().await,
        (1, 1),
        "page 1 is not charged again"
    );

    let row = env.run_job(&live, &job, even_later, 4).await;
    assert_eq!(row.status, JobStatus::Completed);
    assert_eq!(
        (row.pages_done, row.pages_charged),
        (2, 2),
        "each page charged once"
    );
    assert_eq!(env.api_bucket().await, (2, 0));
    env.assert_books_balance().await;
}

/// Ends every lease on `job`'s tasks now, on the database's clock (a lease
/// is never expired by a worker's clock, so a test cannot simply jump ahead).
async fn expire_leases(env: &Env, job: &str) {
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET "leaseExpiresAt" = (now() AT TIME ZONE 'UTC') - interval '1 second'
           WHERE "jobId" = $1 AND status = 'leased'"#,
    )
    .bind(job)
    .execute(&env.pool)
    .await
    .unwrap();
}

/// Waits until `engine` has been called `n` times.
async fn wait_for_calls(engine: &Scripted, n: usize) {
    for _ in 0..1_000 {
        if engine.calls().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the engine was called {:?}, not {n} times", engine.calls());
}

/// `(status, attempts)` of `job`'s page `page_no` task.
async fn page_task(env: &Env, job: &str, page_no: i32) -> (String, i32) {
    sqlx::query_as(
        r#"SELECT status, attempts FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'page' AND "pageNo" = $2"#,
    )
    .bind(job)
    .bind(page_no)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

/// Leases run on the database's clock, never a worker's. Here one worker's
/// clock runs three hours behind and holds a page under a three-second lease
/// it renews every second; workers three hours ahead and on time cannot take
/// it. Before, the lease was set and renewed from the holder's clock, three
/// hours in the past, so any other worker took the page while it was still
/// being read. Once the holder stops (a crash), the lease runs out after its
/// three seconds and a worker whose clock is behind takes the page over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_whose_clock_is_hours_off_keeps_its_live_lease_and_loses_it_when_it_stops() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "skew.pdf",
            &text_pdf(&[&["Clocks disagree"]]),
            json!({}),
            None,
        )
        .await;
    let live = env.worker_with(
        "worker-skew-live",
        Arc::new(Scripted::new()),
        env.ocr.clone(),
        1,
    );
    live.tick_job(&job, now()).await; // intake
    // Queued long enough ago to be due on every clock here.
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET "availableAt" = "availableAt" - interval '4 hours' WHERE "jobId" = $1 AND stage = 'page'"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    let skewed = |id: &str, engine: Arc<dyn PageEngine>, hours: i64| {
        let settings = Settings {
            worker_id: id.to_owned(),
            concurrency: 1,
            lease: Duration::from_secs(3),
            ..Settings::default()
        };
        Arc::new(
            env.build_worker(engine, env.ocr.clone(), settings, None)
                .with_clock(Arc::new(move || now() + chrono::Duration::hours(hours))),
        )
    };
    let reading = Arc::new(Scripted::hanging());
    let holder = skewed("worker-behind", reading.clone(), -3);
    let holding = {
        let (holder, job) = (holder.clone(), job.clone());
        tokio::spawn(async move {
            holder
                .tick_job(&job, now() - chrono::Duration::hours(3))
                .await
        })
    };
    wait_for_calls(&reading, 1).await;
    // Longer than the lease: only its heartbeats keep it.
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    let ahead = skewed("worker-ahead", Arc::new(Scripted::new()), 3);
    assert_eq!(
        ahead
            .tick_job(&job, now() + chrono::Duration::hours(3))
            .await
            .leased,
        0,
        "a clock ahead takes no live lease"
    );
    assert_eq!(live.tick_job(&job, now()).await.leased, 0);
    assert_eq!(page_task(&env, &job, 1).await, ("leased".into(), 1));

    // The holder dies: no more heartbeats, and the lease runs out.
    holding.abort();
    let _ = holding.await;
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    let behind = skewed("worker-behind-2", Arc::new(Scripted::new()), -3);
    let report = behind
        .tick_job(&job, now() - chrono::Duration::hours(3))
        .await;
    assert_eq!(
        report.outcomes,
        [("page:1".to_owned(), TaskOutcome::Completed)],
        "the expired lease is taken over"
    );
    let row = env.run_job(&live, &job, soon(), 4).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    env.assert_books_balance().await;
}

/// Admission, retries, progress and the sweep run on the database's clock
/// too, not only leases (QF-2434 left them on the worker's). A worker whose
/// clock ran five hours behind admitted a job whose reservation expired one
/// hour later instead of six, queued its retry five hours in the past (any
/// worker ran it at once, ignoring the provider's retry-after) and stamped
/// the job's progress five hours old, so the stuck-job sweeper failed a job
/// that had just been admitted and read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_whose_clock_is_hours_behind_admits_retries_and_is_swept_on_the_database_clock() {
    let _sweeping = WHOLE_DATABASE_SWEEP.lock().await;
    let Some(env) = Env::new().await else { return };
    let behind_by = chrono::Duration::hours(5);
    let job = env
        .submit("behind.png", &inked_png(), json!({}), None)
        .await;
    let outage = PageFailure::Unavailable {
        retry_after: Some(Duration::from_secs(30)),
        detail: "CircuitOpen".into(),
    };
    let behind = Arc::new(
        env.build_worker(
            Arc::new(Scripted::new().failing(1, vec![outage])),
            env.ocr.clone(),
            Settings {
                worker_id: unique("worker-behind-"),
                ..Settings::default()
            },
            None,
        )
        .with_clock(Arc::new(move || now() - behind_by)),
    );
    behind.tick_job(&job, now() - behind_by).await; // intake
    // The reservation lives its full lifetime from the database's now.
    let expires: NaiveDateTime =
        sqlx::query_scalar(r#"SELECT "expiresAt" FROM "OcrReservation" WHERE "jobId" = $1"#)
            .bind(&job)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let ttl = chrono::Duration::from_std(env.ocr.limits.reservation_ttl).unwrap();
    assert!(
        expires > now() + ttl - chrono::Duration::minutes(1),
        "reservation until {expires}, not the worker's now plus {ttl}"
    );
    let report = behind.tick_job(&job, now() - behind_by).await;
    assert_eq!(
        report.outcomes,
        [(
            "page:1".to_owned(),
            TaskOutcome::Retrying {
                code: "engine_unavailable".into()
            }
        )]
    );
    // An in-sync worker waits for the retry's delay like everyone else.
    let in_sync = env.worker("worker-in-sync", Arc::new(Scripted::new()), env.ocr.clone());
    assert_eq!(in_sync.tick_job(&job, now()).await.leased, 0);
    // The job was admitted and its page tried a moment ago: not stuck.
    wf_ocr::sweepers::fail_stuck_jobs(&in_sync.state, now())
        .await
        .unwrap();
    assert_eq!(env.job(&job).await.status, JobStatus::Running);
    // Past the delay on the database's clock, the page is read and charged.
    env.clock.shift(chrono::Duration::minutes(1));
    let row = env.run_job(&in_sync, &job, soon(), 4).await;
    env.clock.reset();
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    env.assert_books_balance().await;
}

/// A graceful shutdown hands its page back without spending an attempt
/// (`Worker::release_held`, after the shutdown grace aborts the task). Six
/// rolling restarts during one page used to spend all five attempts and fail
/// the page; now it is read once the restarts stop. A crash, whose lease
/// runs out instead, still spends one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolling_restarts_hand_a_page_back_without_spending_its_attempts() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "restarts.pdf",
            &text_pdf(&[&["Rolling restarts"]]),
            json!({}),
            None,
        )
        .await;
    let live = env.worker_with(
        "worker-restart-live",
        Arc::new(Scripted::new()),
        env.ocr.clone(),
        1,
    );
    live.tick_job(&job, now()).await; // intake
    for restart in 0..6 {
        let reading = Arc::new(Scripted::hanging());
        let worker = env.worker_with(
            &format!("worker-restart-{restart}"),
            reading.clone(),
            env.ocr.clone(),
            1,
        );
        let running = {
            let (worker, job) = (worker.clone(), job.clone());
            tokio::spawn(async move { worker.tick_job(&job, now()).await })
        };
        wait_for_calls(&reading, 1).await;
        // Shutdown: the grace ran out, the task is aborted and handed back.
        running.abort();
        let _ = running.await;
        assert_eq!(worker.release_held().await, 1, "restart {restart}");
        assert_eq!(
            page_task(&env, &job, 1).await,
            ("queued".into(), 0),
            "restart {restart} spent no attempt"
        );
    }
    // A crash: the lease is left to run out, and that spends the attempt.
    let crashing = Arc::new(Scripted::hanging());
    let crashed = env.worker_with("worker-restart-crash", crashing.clone(), env.ocr.clone(), 1);
    let running = {
        let (crashed, job) = (crashed.clone(), job.clone());
        tokio::spawn(async move { crashed.tick_job(&job, now()).await })
    };
    wait_for_calls(&crashing, 1).await;
    running.abort();
    let _ = running.await;
    expire_leases(&env, &job).await;
    let row = env.run_job(&live, &job, soon(), 4).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    assert_eq!(page_task(&env, &job, 1).await, ("succeeded".into(), 2));
    env.assert_books_balance().await;
}

/// A page's intake checkpoint is one object: the unit's JSON head and the
/// reference image as its own bytes (`wf_ocr::store::encode_intake_unit`),
/// not base64 inside JSON (a third larger, encoded and decoded on every
/// write and read). Every checkpoint read is one storage request (no HEAD
/// first, `get_object_optional`). A checkpoint stored before, in the JSON
/// layout, is still read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_intake_checkpoint_keeps_its_image_as_bytes_and_each_checkpoint_read_is_one_request() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "layout.pdf",
            &text_pdf(&[&["Binary layout"], &["Earlier layout"]]),
            json!({}),
            None,
        )
        .await;
    let worker = env.worker_with(
        "worker-layout",
        Arc::new(Scripted::new()),
        env.ocr.clone(),
        1,
    );
    worker.tick_job(&job, now()).await; // intake
    let rows: Vec<(i32, String)> = sqlx::query_as(
        r#"SELECT "pageNo", "outputKey" FROM "OcrStageCheckpoint" WHERE "jobId" = $1 AND stage = 'intake' ORDER BY "pageNo""#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for (page, key) in &rows {
        let stored = env.storage.bytes(key).unwrap();
        assert!(
            stored.starts_with(wf_ocr::store::INTAKE_UNIT_MAGIC),
            "page {page}"
        );
        let unit = wf_ocr::store::decode_intake_unit(&stored).unwrap();
        let png = &unit.image.as_ref().expect("a rendered PDF page").bytes;
        assert!(png.starts_with(b"\x89PNG") && stored.ends_with(png));
        assert_eq!(
            unit.image_sha256.as_deref(),
            Some(ocr_core::sha256_hex(png).as_str())
        );
        let json = serde_json::to_vec(&unit).unwrap();
        assert!(
            stored.len() * 100 <= json.len() * 80,
            "page {page}: {} bytes stored, {} as JSON",
            stored.len(),
            json.len()
        );
    }
    // Page 2's checkpoint as a worker before this change stored it.
    let (_, key) = &rows[1];
    let unit = wf_ocr::store::decode_intake_unit(&env.storage.bytes(key).unwrap()).unwrap();
    let json = serde_json::to_vec(&unit).unwrap();
    env.storage.put(key, &json, "application/json");
    sqlx::query(r#"UPDATE "OcrStageCheckpoint" SET "outputSha256" = $2 WHERE "outputKey" = $1"#)
        .bind(key)
        .bind(ocr_core::sha256_hex(&json))
        .execute(&env.pool)
        .await
        .unwrap();

    let row = env.run_job(&worker, &job, soon(), 6).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 2));
    let requests = env.storage.requests();
    assert_eq!(
        requests.get("head"),
        None,
        "no checkpoint read asks for the object first: {requests:?}"
    );
    env.assert_books_balance().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn canceling_mid_job_keeps_read_pages_charged_and_releases_the_rest() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "three.pdf",
            &text_pdf(&[&["One"], &["Two"], &["Three"]]),
            json!({}),
            None,
        )
        .await;
    let one_at_a_time = env.worker_with(
        "worker-cancel",
        Arc::new(Scripted::new()),
        env.ocr.clone(),
        1,
    );
    one_at_a_time.tick_job(&job, now()).await; // intake
    one_at_a_time.tick_job(&job, now()).await; // page 1
    assert_eq!(env.api_bucket().await, (1, 2));

    let mut tx = env.pool.begin().await.unwrap();
    lifecycle::cancel_tx(&mut tx, &job, now()).await.unwrap();
    tx.commit().await.unwrap();
    let report = one_at_a_time.tick_job(&job, now()).await;
    assert_eq!(report.leased, 0, "a canceled job's tasks are never leased");
    let row = env.job(&job).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Canceled, 1));
    assert_eq!(
        env.api_bucket().await,
        (1, 0),
        "the unread pages are released"
    );
    assert_eq!(
        env.page_statuses(&job).await,
        [
            (1, "succeeded".into(), true),
            (2, "canceled".into(), false),
            (3, "canceled".into(), false)
        ]
    );
    env.assert_books_balance().await;
}

/// `POST /jobs/{id}/cancel` (architecture §13.2): the pages already read stay
/// charged and the worker's finalize gives the canceled job a result that
/// covers exactly them; the unread pages are released and never read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_canceled_job_keeps_its_read_pages_and_finalizes_a_result_for_them() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "three.pdf",
            &text_pdf(&[&["One"], &["Two"], &["Three"]]),
            json!({ "outputs": ["json", "txt", "markdown"] }),
            None,
        )
        .await;
    let engine = Arc::new(Scripted::new());
    let worker = env.worker_with("worker-cancel-keep", engine.clone(), env.ocr.clone(), 1);
    worker.tick_job(&job, now()).await; // intake
    worker.tick_job(&job, now()).await; // page 1
    assert_eq!(env.api_bucket().await, (1, 2));

    let canceled = lifecycle::cancel(&env.pool, &job, now()).await.unwrap();
    assert!(canceled.now && canceled.finalizing);
    assert_eq!(
        env.api_bucket().await,
        (1, 0),
        "the unread pages are released"
    );
    let calls = engine.calls().len();
    let report = worker.tick_job(&job, now()).await;
    assert_eq!(
        report.outcomes,
        [("finalize:0".to_owned(), TaskOutcome::Completed)],
        "only the finalize runs; the canceled pages are never read"
    );
    assert_eq!(
        engine.calls().len(),
        calls,
        "no page is read after the cancel"
    );
    let row = env.job(&job).await;
    assert_eq!(row.status, JobStatus::Canceled, "the job stays canceled");
    assert_eq!((row.pages_done, row.pages_charged), (1, 1));
    let document_key = store::document_key(&env.user, &job).unwrap();
    assert_eq!(row.result_key.as_deref(), Some(document_key.as_str()));
    let document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&document_key).unwrap()).unwrap();
    assert_eq!(
        document
            .pages
            .iter()
            .map(|p| (p.page_no, p.charged))
            .collect::<Vec<_>>(),
        [(1, true)],
        "the result covers the page read before the cancel"
    );
    assert!(
        document.failed_pages.is_empty(),
        "canceled pages are not failures"
    );
    let markdown = store::output_key(&env.user, &job, "markdown").unwrap();
    assert!(
        env.storage.bytes(&markdown).is_some_and(|b| !b.is_empty()),
        "the requested formats are rendered from the read page"
    );
    assert_eq!(
        env.page_statuses(&job).await,
        [
            (1, "succeeded".into(), true),
            (2, "canceled".into(), false),
            (3, "canceled".into(), false)
        ]
    );
    // Run again, nothing changes.
    assert_eq!(worker.tick_job(&job, now()).await.leased, 0);
    assert_eq!(env.api_bucket().await, (1, 0));
    env.assert_books_balance().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provider_outage_retries_the_page_later_and_never_charges_a_failure() {
    let Some(env) = Env::new().await else { return };
    let outage = || PageFailure::Unavailable {
        retry_after: Some(Duration::from_secs(30)),
        detail: "CircuitOpen".into(),
    };
    let job = env.submit("photo.png", &inked_png(), json!({}), None).await;
    let engine = Arc::new(Scripted::new().failing(1, vec![outage(), outage()]));
    let worker = env.worker("worker-outage", engine.clone(), env.ocr.clone());
    worker.tick_job(&job, now()).await; // intake
    let report = worker.tick_job(&job, now()).await;
    assert_eq!(
        report.outcomes,
        [(
            "page:1".to_owned(),
            TaskOutcome::Retrying {
                code: "engine_unavailable".into()
            }
        )]
    );
    assert!(worker.paused(), "leasing pauses while the provider is down");
    // The engine status behind `/health`'s `degraded` flag.
    let status = |env: &Env| {
        let pool = env.pool.clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                r#"SELECT degraded FROM "OcrEngineStatus" WHERE "workerId" = 'worker-outage'"#,
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(worker.report_status().await);
    assert!(
        status(&env).await,
        "a paused worker reports a degraded engine"
    );
    assert_eq!(
        worker
            .tick_job(&job, now() + chrono::Duration::hours(1))
            .await
            .leased,
        0
    );
    assert_eq!(
        env.page_statuses(&job).await,
        [(1, "pending".into(), false)],
        "the page is not failed"
    );
    assert_eq!(
        env.api_bucket().await,
        (0, 1),
        "the job keeps its reservation"
    );

    // Recovered: the scanned page is read by the (mock) model and charged.
    engine.failures.lock().unwrap().clear();
    worker.resume();
    assert!(!worker.report_status().await);
    assert!(!status(&env).await, "recovered");
    assert_eq!(
        worker.tick_job(&job, now()).await.leased,
        0,
        "not before its retry delay"
    );
    // Two minutes on, on the database's clock the retry runs on.
    env.clock.shift(chrono::Duration::minutes(2));
    let row = env
        .run_job(&worker, &job, now() + chrono::Duration::minutes(2), 4)
        .await;
    env.clock.reset();
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    let document: OcrDocument = serde_json::from_slice(
        &env.storage
            .bytes(&store::document_key(&env.user, &job).unwrap())
            .unwrap(),
    )
    .unwrap();
    let text = document.pages[0].text();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(
        !lines.is_empty() && lines.iter().all(|l| *l == PLACEHOLDER),
        "the placeholder model read every measured line: {text:?}"
    );
    env.assert_books_balance().await;

    // An outage that outlasts every attempt fails the page and releases it.
    // A different page: the same one would be reused from the job above (§5.2).
    let job = env
        .submit("photo2.png", &inked_png_lines(11), json!({}), None)
        .await;
    let down = Arc::new(Scripted::new().failing(1, vec![outage()]));
    let worker = env.worker("worker-down", down, env.ocr.clone());
    worker.tick_job(&job, now()).await;
    sqlx::query(r#"UPDATE "OcrPageTask" SET attempts = 4 WHERE "jobId" = $1 AND stage = 'page'"#)
        .bind(&job)
        .execute(&env.pool)
        .await
        .unwrap();
    let report = worker.tick_job(&job, now()).await;
    assert_eq!(
        report.outcomes,
        [(
            "page:1".to_owned(),
            TaskOutcome::Exhausted {
                code: "engine_unavailable".into()
            }
        )]
    );
    worker.resume();
    let row = env.run_job(&worker, &job, now(), 3).await;
    assert_eq!(
        (row.status, row.pages_charged, row.error_code.as_deref()),
        (JobStatus::Failed, 0, Some("engine_unavailable"))
    );
    assert_eq!(env.page_statuses(&job).await, [(1, "failed".into(), false)]);
    env.assert_books_balance().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_ocr_off_the_worker_leases_nothing_and_sweeps_nothing() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit("off.pdf", &text_pdf(&[&["Off"]]), json!({}), None)
        .await;
    let off = env.worker(
        "worker-off",
        Arc::new(Scripted::new()),
        OcrConfig::disabled(),
    );
    let report = off.tick_job(&job, now()).await;
    assert_eq!(report.leased, 0);
    assert_eq!(off.tick(now()).await.leased, 0);
    assert!(
        ocr_worker::service::sweep::sweep_once(&off.state, &off.ocr, &Recorder::default())
            .await
            .is_none()
    );
    assert_eq!(env.job(&job).await.status, JobStatus::Queued);
    // Clean up: this queued job must not be left for other workers.
    lifecycle::fail(&env.pool, &job, "internal_error", now())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweepers_run_on_one_worker_at_a_time() {
    let _sweeping = WHOLE_DATABASE_SWEEP.lock().await;
    let Some(env) = Env::new().await else { return };
    let worker = env.worker("worker-sweep", Arc::new(Scripted::new()), env.ocr.clone());
    let mut holder = env.pool.acquire().await.unwrap();
    // Wait for any concurrent sweep to finish, then hold the lock as another worker.
    let mut locked = false;
    for _ in 0..100 {
        locked = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1))")
            .bind(ocr_worker::service::sweep::LOCK)
            .fetch_one(&mut *holder)
            .await
            .unwrap();
        if locked {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(locked);
    assert!(
        ocr_worker::service::sweep::sweep_once(&worker.state, &worker.ocr, &Recorder::default())
            .await
            .is_none()
    );
    sqlx::query("SELECT pg_advisory_unlock(hashtext($1))")
        .bind(ocr_worker::service::sweep::LOCK)
        .execute(&mut *holder)
        .await
        .unwrap();
    assert!(
        ocr_worker::service::sweep::sweep_once(&worker.state, &worker.ocr, &Recorder::default())
            .await
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// Dedupe, intake progress, the batch path, corrections (QF-2431 open items)

/// A time just ahead, so tasks queued during a run are already due.
fn soon() -> NaiveDateTime {
    now() + chrono::Duration::seconds(30)
}

async fn ledger_reasons(env: &Env, job: &str) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        r#"SELECT type, reason FROM "OcrLedgerEntry" WHERE "jobId" = $1 AND type IN ('COMMIT','RELEASE') ORDER BY "createdAt", id"#,
    )
    .bind(job)
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_person_reuses_a_page_within_24_hours_for_free_and_never_across_people() {
    let Some(env) = Env::new().await else { return };
    let page = inked_png_lines(7);
    let engine = Arc::new(Scripted::new());
    let worker = env.worker("worker-dedupe", engine.clone(), env.ocr.clone());
    let first = env.submit("scan.png", &page, json!({}), None).await;
    let row = env.run_job(&worker, &first, soon(), 6).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    assert_eq!(engine.calls(), [1], "the first upload is read");

    // The same page again within 24 hours: no engine call, no charge.
    let again = env.submit("scan-again.png", &page, json!({}), None).await;
    let row = env.run_job(&worker, &again, soon(), 6).await;
    assert_eq!(
        (row.status, row.pages_charged, row.pages_free),
        (JobStatus::Completed, 0, 1)
    );
    assert_eq!(engine.calls(), [1], "no engine call for the duplicate");
    assert_eq!(
        env.page_statuses(&again).await,
        [(1, "duplicate".into(), false)]
    );
    assert_eq!(
        ledger_reasons(&env, &again).await,
        [("RELEASE".to_owned(), Some("duplicate".to_owned()))],
        "released with reason duplicate"
    );
    assert_eq!(env.api_bucket().await, (1, 0), "one page charged in all");
    let copied: Page = serde_json::from_slice(
        &env.storage
            .bytes(&store::document_key(&env.user, &again).unwrap())
            .unwrap(),
    )
    .map(|d: OcrDocument| d.pages[0].clone())
    .unwrap();
    assert!(
        !copied.text().trim().is_empty(),
        "the stored result is reused"
    );
    assert!(
        env.storage
            .keys()
            .iter()
            .any(|k| k.starts_with(&format!("ocr/{}/{again}/stages/1/page-", env.user))),
        "the reused page is copied under the new job's own prefix"
    );
    env.assert_books_balance().await;

    // Another person uploading the same page is read and charged: never shared.
    let other = env.other_person().await;
    let theirs = other.submit("scan.png", &page, json!({}), None).await;
    let row = other.run_job(&worker, &theirs, soon(), 6).await;
    assert_eq!((row.status, row.pages_charged), (JobStatus::Completed, 1));
    assert_eq!(engine.calls(), [1, 1], "read again for another person");
    other.assert_books_balance().await;

    // Other options change the result: read again.
    let high = env
        .submit("scan-high.png", &page, json!({ "quality": "high" }), None)
        .await;
    let row = env.run_job(&worker, &high, soon(), 6).await;
    assert_eq!(row.pages_charged, 1);
    assert_eq!(engine.calls(), [1, 1, 1]);

    // Older than 24 hours: read again.
    sqlx::query(
        r#"UPDATE "OcrPage" SET "updatedAt" = now() - interval '25 hours' WHERE "userId" = $1"#,
    )
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    let late = env.submit("scan-late.png", &page, json!({}), None).await;
    let row = env.run_job(&worker, &late, soon(), 6).await;
    assert_eq!(row.pages_charged, 1);
    assert_eq!(engine.calls(), [1, 1, 1, 1]);
    env.assert_books_balance().await;
}

/// A checkpoint store that runs the stuck-job sweeper (at the fake clock's
/// time) every time intake stores a page, as if the sweeper ran while a long
/// intake worked through the file.
struct SweepDuringIntake {
    inner: PgCheckpointStore,
    state: wf_foundation::AppState,
    clock: Arc<Mutex<NaiveDateTime>>,
    swept: Mutex<usize>,
}

#[async_trait]
impl CheckpointStore for SweepDuringIntake {
    async fn get(
        &self,
        scope: &ocr_store::JobScope,
        key: &ocr_store::StageKey,
    ) -> ocr_store::StoreResult<Option<Vec<u8>>> {
        self.inner.get(scope, key).await
    }
    async fn put(
        &self,
        scope: &ocr_store::JobScope,
        key: &ocr_store::StageKey,
        value: Vec<u8>,
        content_type: &str,
    ) -> ocr_store::StoreResult<ocr_store::StoredCheckpoint> {
        if key.stage == "intake" {
            let at = *self.clock.lock().unwrap();
            wf_ocr::sweepers::fail_stuck_jobs(&self.state, at)
                .await
                .unwrap();
            *self.swept.lock().unwrap() += 1;
        }
        self.inner.put(scope, key, value, content_type).await
    }
    async fn remove_stage(
        &self,
        scope: &ocr_store::JobScope,
        page_no: u32,
        stage: &str,
    ) -> ocr_store::StoreResult<usize> {
        self.inner.remove_stage(scope, page_no, stage).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_intake_stamps_progress_so_the_stuck_job_sweeper_leaves_it_alone() {
    let _sweeping = WHOLE_DATABASE_SWEEP.lock().await;
    let Some(env) = Env::new().await else { return };
    let pages: Vec<Vec<String>> = (1..=6)
        .map(|n| {
            vec![format!(
                "Page {n} of a long scanned contract with enough text to trust"
            )]
        })
        .collect();
    let pages: Vec<Vec<&str>> = pages
        .iter()
        .map(|lines| lines.iter().map(String::as_str).collect())
        .collect();
    let pages: Vec<&[&str]> = pages.iter().map(Vec::as_slice).collect();
    let pdf = text_pdf(&pages);
    // Every reading of the worker's clock is ten minutes later: the intake of
    // six pages spans over an hour, twice the stuck-job limit.
    // The database's clock (progress stamps, the sweeper's windows) follows it.
    let run = |progress_every: Duration| {
        env.clock.reset();
        let clock = Arc::new(Mutex::new(now() - chrono::Duration::hours(4)));
        let database = env.clock.clone();
        let storage: SharedStorage = env.storage.clone();
        let checkpoints = Arc::new(SweepDuringIntake {
            inner: PgCheckpointStore::new(env.pool.clone(), storage.clone()),
            state: worker_state(env.pool.clone(), storage, 2),
            clock: clock.clone(),
            swept: Mutex::new(0),
        });
        let settings = Settings {
            worker_id: unique("worker-intake-"),
            progress_every,
            ..Settings::default()
        };
        let ticking = clock.clone();
        let worker = env
            .build_worker(
                Arc::new(Scripted::new()),
                env.ocr.clone(),
                settings,
                Some(checkpoints.clone() as Arc<dyn CheckpointStore>),
            )
            .with_clock(Arc::new(move || {
                let mut at = ticking.lock().unwrap();
                *at += chrono::Duration::minutes(10);
                database.shift(*at - now());
                *at
            }));
        (Arc::new(worker), checkpoints)
    };

    // Stamping progress (every stored page is progress): the sweeper, running
    // after each page, never finds the job stuck, and intake admits it.
    let job = env.submit("contract.pdf", &pdf, json!({}), None).await;
    let (worker, checkpoints) = run(Duration::from_secs(60));
    let report = worker.tick_job(&job, now()).await;
    assert_eq!(
        report.outcomes,
        [("intake:0".to_owned(), TaskOutcome::Completed)]
    );
    assert_eq!(
        *checkpoints.swept.lock().unwrap(),
        6,
        "the sweeper ran at every page"
    );
    let row = env.job(&job).await;
    assert_eq!((row.status, row.page_count), (JobStatus::Running, Some(6)));

    // The same intake stamping only once: the sweeper fails it mid-file.
    let job = env.submit("contract-2.pdf", &pdf, json!({}), None).await;
    let (worker, _) = run(Duration::from_secs(24 * 3600));
    worker.tick_job(&job, now()).await;
    let row = env.job(&job).await;
    assert_eq!(
        (row.status, row.error_code.as_deref()),
        (JobStatus::Failed, Some("engine_timeout")),
        "without progress stamps the job looks stuck"
    );
    env.clock.reset();
    env.assert_books_balance().await;
}

/// A model with only a batch API: a live call is counted (and must not
/// happen); each batch answers "in progress" to its first poll.
struct BatchOnly {
    inner: ocr_models::MockModel,
    live: Mutex<usize>,
    polls: Mutex<std::collections::HashMap<String, usize>>,
    in_progress: Mutex<usize>,
    submitted: Mutex<Vec<Vec<String>>>,
}

impl BatchOnly {
    fn new() -> Self {
        BatchOnly {
            inner: ocr_models::MockModel::haiku_like().with_fallback(|req, _| {
                let value = ocr_pipeline::mock::reply(req);
                Ok(ocr_models::MockReply::json(value).with_usage(req.estimate_input_tokens(), 20))
            }),
            live: Mutex::new(0),
            polls: Mutex::new(Default::default()),
            in_progress: Mutex::new(0),
            submitted: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ocr_models::VisionModel for BatchOnly {
    fn descriptor(&self) -> &ocr_models::ModelDescriptor {
        self.inner.descriptor()
    }
    async fn run(
        &self,
        _req: ocr_models::ModelRequest,
    ) -> Result<ocr_models::ModelResult, ocr_models::ModelError> {
        *self.live.lock().unwrap() += 1;
        Err(ocr_models::ModelError::new(
            ocr_models::ModelErrorKind::Server,
            "a live call on the batch path",
        ))
    }
    async fn submit_batch(
        &self,
        reqs: Vec<(String, ocr_models::ModelRequest)>,
    ) -> Result<ocr_models::BatchHandle, ocr_models::ModelError> {
        self.submitted
            .lock()
            .unwrap()
            .push(reqs.iter().map(|(id, _)| id.clone()).collect());
        self.inner.submit_batch(reqs).await
    }
    async fn poll_batch(
        &self,
        handle: &ocr_models::BatchHandle,
    ) -> Result<ocr_models::BatchPoll, ocr_models::ModelError> {
        let first = {
            let mut polls = self.polls.lock().unwrap();
            let count = polls.entry(handle.id.clone()).or_default();
            *count += 1;
            *count == 1
        };
        if first {
            *self.in_progress.lock().unwrap() += 1;
            return Ok(ocr_models::BatchPoll::InProgress(ocr_models::BatchCounts {
                processing: handle.submitted.len() as u64,
                ..Default::default()
            }));
        }
        self.inner.poll_batch(handle).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_job_reads_its_pages_through_provider_batches_and_completes() {
    let Some(env) = Env::new().await else { return };
    let model = Arc::new(BatchOnly::new());
    let models = ocr_models::Engine::builder()
        .model(model.clone())
        .routes(ocr_models::RouteTable::default_for(
            &ocr_models::ModelKey::new("mock/haiku"),
        ))
        .build()
        .unwrap();
    let engine: Arc<dyn PageEngine> = Arc::new(PipelineEngine::new(Arc::new(models)));
    let settings = Settings {
        worker_id: "worker-batch".into(),
        batch_poll: Duration::ZERO,
        ..Settings::default()
    };
    let worker = Arc::new(env.build_worker(engine, env.ocr.clone(), settings, None));
    let job = env
        .submit(
            "batch.png",
            &inked_png_lines(9),
            json!({ "batch": true }),
            None,
        )
        .await;
    // Intake, then the page: submit → wait → poll (in progress) → wait →
    // poll (ended) → run from the stored results → … → settled → finalize.
    let mut outcomes = Vec::new();
    for _ in 0..40 {
        if env.job(&job).await.status.terminal() {
            break;
        }
        outcomes.extend(worker.tick_job(&job, now()).await.outcomes);
    }
    let row = env.job(&job).await;
    assert_eq!(
        (row.status, row.pages_charged),
        (JobStatus::Completed, 1),
        "{outcomes:?}"
    );
    assert_eq!(*model.live.lock().unwrap(), 0, "no call went out live");
    let submitted = model.submitted.lock().unwrap().clone();
    assert!(
        !submitted.is_empty(),
        "the page's calls went out as batches"
    );
    assert!(
        *model.in_progress.lock().unwrap() >= 1,
        "a poll found a batch still running"
    );
    let waits = outcomes
        .iter()
        .filter(|(task, outcome)| task == "page:1" && *outcome == TaskOutcome::Waiting)
        .count();
    assert!(waits >= 2, "the page waited for its batch: {outcomes:?}");
    // Every result was stored by its request, whatever order it came back in.
    let stored: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrStageCheckpoint" WHERE "jobId" = $1 AND stage = 'batch'"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        stored as usize,
        submitted.iter().map(Vec::len).sum::<usize>()
    );
    // Waiting spent no attempt, and the task's payload is cleared once done.
    let (attempts, payload): (i32, Value) = sqlx::query_as(
        r#"SELECT attempts, payload FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'page'"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((attempts, payload), (1, json!({})));
    let document: OcrDocument = serde_json::from_slice(
        &env.storage
            .bytes(&store::document_key(&env.user, &job).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(document.pages[0].text().contains(PLACEHOLDER));
    assert_eq!(env.api_bucket().await, (1, 0));
    env.assert_books_balance().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_correction_rerenders_the_formats_that_show_values_and_a_multi_table_csv_is_a_zip() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "invoice.pdf",
            &text_pdf(&[&[INVOICE_LINES[0], INVOICE_LINES[1]]]),
            json!({ "outputs": ["json", "csv", "markdown"] }),
            None,
        )
        .await;
    let worker = env.worker(
        "worker-rerender",
        Arc::new(Scripted::new()),
        env.ocr.clone(),
    );
    let row = env.run_job(&worker, &job, soon(), 6).await;
    assert_eq!(row.status, JobStatus::Completed);
    let single = format!("ocr/{}/{job}/result/output.csv", env.user);
    let zipped = format!("{single}.zip");
    assert!(env.storage.bytes(&single).is_some(), "one table: one CSV");
    assert!(env.storage.bytes(&zipped).is_none());

    // An extracted document (fields and line items: two CSV tables), then a
    // correction stored next to the original value, as the API's PATCH does.
    let key = store::document_key(&env.user, &job).unwrap();
    let mut document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&key).unwrap()).unwrap();
    let mut fields = serde_json::Map::new();
    fields.insert(
        "invoice_number".into(),
        json!({ "value": "1042", "confidence": 0.7 }),
    );
    let mut item = serde_json::Map::new();
    item.insert("amount".into(), json!({ "value": "990.00" }));
    document.documents = vec![ocr_core::ExtractedDocument {
        doc_type: "invoice".into(),
        type_confidence: 0.9,
        pages: vec![1],
        fields,
        line_items: vec![item],
        checks: Vec::new(),
        document_inconsistent: false,
        flags: Vec::new(),
    }];
    ocr_core::edits::apply(
        &mut document,
        0,
        &ocr_core::edits::DocumentEdits {
            fields: vec![("invoice_number".into(), Some(json!("INV-1043")))],
            line_items: vec![(0, "amount".into(), Some(json!("13.75")))],
        },
    )
    .unwrap();
    env.storage.put(
        &key,
        &serde_json::to_vec(&document).unwrap(),
        "application/json",
    );
    sqlx::query(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
             payload, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 1, 'finalize', 'queued', 0, 5, 2, now(), '{}'::jsonb, now(), now())"#,
    )
    .bind(unique("ocrtask_"))
    .bind(&job)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    // `soon()`: the task is due at the database's `now()`, which keeps microseconds
    // that the process clock's millisecond `now()` can trail.
    let report = worker.tick_job(&job, soon()).await;
    assert_eq!(
        report.outcomes,
        [("finalize:1".to_owned(), TaskOutcome::Completed)]
    );
    let markdown = String::from_utf8(
        env.storage
            .bytes(&store::output_key(&env.user, &job, "markdown").unwrap())
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        markdown.contains("INV-1043") && markdown.contains("13.75"),
        "{markdown}"
    );
    assert!(
        !markdown.contains("990.00"),
        "the corrected value replaces the original in downloads"
    );
    // Two tables: a zip of CSV files, stored and named as one.
    let bundle = env
        .storage
        .bytes(&zipped)
        .expect("the CSV bundle is a .csv.zip");
    assert!(bundle.starts_with(b"PK\x03\x04"));
    assert!(
        env.storage.bytes(&single).is_none(),
        "the single CSV is gone"
    );
    // The canonical document keeps both values; the job is untouched.
    let kept: OcrDocument = serde_json::from_slice(&env.storage.bytes(&key).unwrap()).unwrap();
    assert_eq!(kept.documents[0].fields["invoice_number"]["value"], "1042");
    assert_eq!(
        kept.documents[0].fields["invoice_number"]["edited_value"],
        "INV-1043"
    );
    assert_eq!(env.job(&job).await.status, JobStatus::Completed);
}

/// The members of a ZIP (a CSV bundle), in order.
fn zip_members(bytes: &[u8]) -> Vec<(String, String)> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut file = archive.by_index(i).unwrap();
            let mut text = String::new();
            std::io::Read::read_to_string(&mut file, &mut text).unwrap();
            (file.name().unwrap().into_owned(), text)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_output_shaping_travels_with_the_result_and_shapes_the_rerendered_csv() {
    let Some(env) = Env::new().await else { return };
    let shaping = json!({ "columns": [{ "key": "$document", "name": "No." }, { "key": "invoice_number", "name": "Invoice" },
        { "key": "invoice_date", "name": "Date" }, { "key": "total", "name": "Total" }, { "key": "line_items.amount", "name": "Amount" }],
        "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "thousands": ".", "currency": "code" });
    // The API stores the shaping with its defaults written out.
    let stored = ocr_core::Shaping::parse(&shaping).unwrap().to_value();
    let job = env
        .submit(
            "invoice.pdf",
            &text_pdf(&[&[INVOICE_LINES[0], INVOICE_LINES[1]]]),
            json!({ "mode": "extract", "outputs": ["json", "csv", "xlsx"], "shaping": stored }),
            None,
        )
        .await;
    let worker = env.worker("worker-shaping", Arc::new(Scripted::new()), env.ocr.clone());
    let row = env.run_job(&worker, &job, soon(), 6).await;
    assert_eq!(row.status, JobStatus::Completed);
    let key = store::document_key(&env.user, &job).unwrap();
    let mut document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&key).unwrap()).unwrap();
    let carried = document
        .shaping
        .clone()
        .expect("the result names its shaping");
    assert_eq!((carried.columns.len(), carried.decimal.as_str()), (5, ","));
    // An invoice as Extract gives it (built-in kinds: total is money, the
    // date a date, the number text), then a correction of the line item.
    let mut fields = serde_json::Map::new();
    fields.insert("invoice_number".into(), json!({ "value": "1042" }));
    fields.insert("invoice_date".into(), json!({ "value": "2024-03-14" }));
    fields.insert("currency".into(), json!({ "value": "EUR" }));
    fields.insert("total".into(), json!({ "value": "1234.50" }));
    let mut item = serde_json::Map::new();
    item.insert("amount".into(), json!({ "value": "990.00" }));
    document.documents = vec![ocr_core::ExtractedDocument {
        doc_type: "invoice".into(),
        type_confidence: 0.9,
        pages: vec![1],
        fields,
        line_items: vec![item],
        checks: Vec::new(),
        document_inconsistent: false,
        flags: Vec::new(),
    }];
    ocr_core::edits::apply(
        &mut document,
        0,
        &ocr_core::edits::DocumentEdits {
            fields: vec![],
            line_items: vec![(0, "amount".into(), Some(json!("1013.75")))],
        },
    )
    .unwrap();
    env.storage.put(
        &key,
        &serde_json::to_vec(&document).unwrap(),
        "application/json",
    );
    sqlx::query(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
             payload, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 1, 'finalize', 'queued', 0, 5, 2, now(), '{}'::jsonb, now(), now())"#,
    )
    .bind(unique("ocrtask_"))
    .bind(&job)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    let report = worker.tick_job(&job, now()).await;
    assert_eq!(
        report.outcomes,
        [("finalize:1".to_owned(), TaskOutcome::Completed)]
    );
    let bundle = env
        .storage
        .bytes(&format!("ocr/{}/{job}/result/output.csv.zip", env.user))
        .expect("summary, line items and the table: a CSV bundle");
    let members = zip_members(&bundle);
    assert_eq!(members[0].0, "summary.csv");
    assert_eq!(
        members[0].1,
        "\u{FEFF}No.,Invoice,Date,Total\r\n1,1042,14/03/2024,\"1.234,50 EUR\"\r\n"
    );
    assert_eq!(members[1].0, "line-items.csv");
    assert_eq!(
        members[1].1,
        "\u{FEFF}No.,Invoice,Date,Total,Amount\r\n1,1042,14/03/2024,\"1.234,50 EUR\",\"1.013,75 EUR\"\r\n"
    );
    let xlsx = env
        .storage
        .bytes(&store::output_key(&env.user, &job, "xlsx").unwrap())
        .unwrap();
    let workbook = zip_members(&xlsx)
        .into_iter()
        .find(|(name, _)| name == "xl/workbook.xml")
        .unwrap()
        .1;
    assert!(workbook.contains("name=\"Summary\"") && workbook.contains("name=\"Line items\""));
}

/// A `building` template, as `POST /api/ocr/v1/templates` with a
/// description saves it.
async fn building_template(env: &Env, name: &str, description: &str) -> String {
    let id = format!("ocrtpl_{}", unique("t"));
    sqlx::query(
        r#"INSERT INTO "OcrTemplate" (id, "userId", name, queries, status, description, "buildAvailableAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, ARRAY[]::text[], 'building', $4, now() - interval '1 second', now(), now())"#,
    )
    .bind(&id)
    .bind(&env.user)
    .bind(name)
    .bind(description)
    .execute(&env.pool)
    .await
    .unwrap();
    id
}

/// (status, schema, errorCode) of a template.
async fn template_row(env: &Env, id: &str) -> (String, Option<Value>, Option<String>) {
    sqlx::query_as(r#"SELECT status, schema, "errorCode" FROM "OcrTemplate" WHERE id = $1"#)
        .bind(id)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// An engine whose provider is down.
struct Down;

#[async_trait]
impl PageEngine for Down {
    async fn run_page(
        &self,
        _unit: &PageUnit,
        _opts: &JobOptions,
        _cx: &RunContext,
    ) -> Result<PageRun, PageFailure> {
        unreachable!("no pages in this test")
    }

    async fn build_schema(
        &self,
        _description: &str,
        _cx: &RunContext,
    ) -> Result<Value, PageFailure> {
        Err(PageFailure::Unavailable {
            retry_after: Some(Duration::from_secs(90)),
            detail: "circuit open".into(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_template_described_in_plain_english_is_built_through_the_model_and_validated() {
    let Some(env) = Env::new().await else { return };
    // The pipeline on the placeholder model, which answers build_schema.
    let worker = env.worker(
        "worker-templates",
        Arc::new(PipelineEngine::mock(None).unwrap()),
        env.ocr.clone(),
    );
    let built = building_template(
        &env,
        "GST invoice",
        "vendor, invoice date, GST number and grand total",
    )
    .await;
    // Nothing comes back from the model that a schema rule refuses.
    let empty = building_template(&env, "Nothing", "!!!").await;
    let mut settled = worker.build_templates(Some(&env.user), now()).await;
    settled.sort();
    let mut expected = vec![(built.clone(), "ready"), (empty.clone(), "failed")];
    expected.sort();
    assert_eq!(settled, expected);
    let (status, schema, code) = template_row(&env, &built).await;
    assert_eq!((status.as_str(), code), ("ready", None));
    let schema = schema.unwrap();
    let names: Vec<&str> = schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["vendor", "invoice_date", "gst_number", "grand_total"]
    );
    // The stored schema is one the API and the extractor both accept.
    wf_ocr::schema::validate(&schema).unwrap();
    ocr_pipeline::extract::schemas::validate_custom("custom", &schema).unwrap();
    let (status, schema, code) = template_row(&env, &empty).await;
    assert_eq!(
        (status.as_str(), schema, code.as_deref()),
        ("failed", None, Some("schema_invalid"))
    );
    // Built once: nothing is left to lease.
    assert!(
        worker
            .build_templates(Some(&env.user), now())
            .await
            .is_empty()
    );

    // The provider down: the template waits for the backoff, then retries,
    // and fails engine_busy once its attempts are spent. Never a 500.
    let down = env.worker("worker-down", Arc::new(Down), env.ocr.clone());
    let waiting = building_template(&env, "Later", "total").await;
    let mut at = now();
    let mut passes = 0;
    loop {
        let settled = down.build_templates(Some(&env.user), at).await;
        passes += 1;
        let (status, _, code) = template_row(&env, &waiting).await;
        if status == "failed" {
            assert_eq!(code.as_deref(), Some("engine_busy"));
            break;
        }
        assert_eq!(settled, [(waiting.clone(), "building")]);
        assert!(
            down.build_templates(Some(&env.user), at).await.is_empty(),
            "held back for the provider's retry-after"
        );
        at += chrono::Duration::seconds(91);
        // The backoff runs on the database's clock.
        env.clock.shift(at - now());
        assert!(passes < 10);
    }
    assert_eq!(passes, wf_ocr::templates::MAX_BUILD_ATTEMPTS as usize);
    env.clock.reset();
    // With OCR off nothing is leased.
    let mut off = env.ocr.clone();
    off.enabled = false;
    let idle = env.worker(
        "worker-off",
        Arc::new(PipelineEngine::mock(None).unwrap()),
        off,
    );
    building_template(&env, "Off", "vendor").await;
    assert!(
        idle.build_templates(Some(&env.user), now())
            .await
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_the_page_images_are_deleted_a_corrected_html_says_each_page_is_text_only() {
    let Some(env) = Env::new().await else { return };
    let job = env
        .submit(
            "scan.png",
            &inked_png(),
            json!({ "outputs": ["json", "html"] }),
            None,
        )
        .await;
    let worker = env.worker("worker-html", Arc::new(Scripted::new()), env.ocr.clone());
    let row = env.run_job(&worker, &job, soon(), 6).await;
    assert_eq!(row.status, JobStatus::Completed);
    let html_key = store::output_key(&env.user, &job, "html").unwrap();
    let html =
        |env: &Env| String::from_utf8(env.storage.bytes(&html_key).unwrap().to_vec()).unwrap();
    // The printable page with its highlights: the page image, word boxes.
    let first = html(&env);
    assert!(
        first.contains("class=\"overlay\""),
        "the page image is drawn"
    );
    assert!(first.contains("<img src=\"data:image/"));
    assert!(!first.contains("data-page-image=\"not-kept\""));

    // The inputs and page images are deleted (retention, 24 hours), as
    // `wf_ocr::sweepers::retention` does for this job.
    let prefix = store::job_prefix(&env.user, &job).unwrap();
    for part in ["input/", "pages/", "stages/"] {
        store::delete_prefix(env.storage.as_ref(), &format!("{prefix}{part}"))
            .await
            .unwrap();
    }
    sqlx::query(r#"UPDATE "OcrJob" SET "inputKey" = NULL WHERE id = $1"#)
        .bind(&job)
        .execute(&env.pool)
        .await
        .unwrap();
    // A correction, then its re-render (version 1).
    let key = store::document_key(&env.user, &job).unwrap();
    let mut document: OcrDocument =
        serde_json::from_slice(&env.storage.bytes(&key).unwrap()).unwrap();
    let mut fields = serde_json::Map::new();
    fields.insert("invoice_number".into(), json!({ "value": "1042" }));
    document.documents = vec![ocr_core::ExtractedDocument {
        doc_type: "invoice".into(),
        type_confidence: 0.9,
        pages: vec![1],
        fields,
        line_items: Vec::new(),
        checks: Vec::new(),
        document_inconsistent: false,
        flags: Vec::new(),
    }];
    ocr_core::edits::apply(
        &mut document,
        0,
        &ocr_core::edits::DocumentEdits {
            fields: vec![("invoice_number".into(), Some(json!("INV-1043")))],
            line_items: Vec::new(),
        },
    )
    .unwrap();
    env.storage.put(
        &key,
        &serde_json::to_vec(&document).unwrap(),
        "application/json",
    );
    sqlx::query(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
             payload, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 1, 'finalize', 'queued', 0, 5, 2, now(), '{}'::jsonb, now(), now())"#,
    )
    .bind(unique("ocrtask_"))
    .bind(&job)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    let report = worker.tick_job(&job, soon()).await; // due at the database's `now()`, as above
    assert_eq!(
        report.outcomes,
        [("finalize:1".to_owned(), TaskOutcome::Completed)]
    );
    let corrected = html(&env);
    assert!(
        corrected.contains("INV-1043"),
        "the corrected value is shown"
    );
    assert!(
        !corrected.contains("<img "),
        "no page image is left to draw"
    );
    // Each page says, on purpose, that it is text only.
    let pages = document.pages.len();
    assert!(pages >= 1);
    assert_eq!(
        corrected.matches("data-page-image=\"not-kept\"").count(),
        pages
    );
    assert!(corrected.contains(ocr_worker::output::PAGE_IMAGE_NOT_KEPT));
    assert!(
        corrected.contains(PLACEHOLDER),
        "the page text is all there"
    );
}

/// The placeholder pipeline on two mock models (`mock/haiku`, the built-in
/// routes' model, and `mock/strong`), with the engine kept to read its routes.
fn two_model_engine() -> (Arc<ocr_models::Engine>, Arc<PipelineEngine>) {
    let answer = |req: &ocr_models::ModelRequest| {
        let value = ocr_pipeline::mock::reply(req);
        Ok(ocr_models::MockReply::json(value).with_usage(req.estimate_input_tokens(), 20))
    };
    let haiku = ocr_models::MockModel::haiku_like().with_fallback(move |req, _| answer(req));
    let mut strong =
        ocr_models::VisionModel::descriptor(&ocr_models::MockModel::haiku_like()).clone();
    strong.key = ocr_models::ModelKey::new("mock/strong");
    let strong = ocr_models::MockModel::new(strong).with_fallback(move |req, _| answer(req));
    let models = Arc::new(
        ocr_models::Engine::builder()
            .model(Arc::new(haiku))
            .model(Arc::new(strong))
            .routes(ocr_models::RouteTable::default_for(
                &ocr_models::ModelKey::new("mock/haiku"),
            ))
            .build()
            .unwrap(),
    );
    (models.clone(), Arc::new(PipelineEngine::new(models)))
}

fn transcribe_model(models: &ocr_models::Engine) -> String {
    models
        .routes()
        .unwrap()
        .resolve(
            ocr_models::Role::Transcribe,
            ocr_models::QualityTier::Standard,
            None,
        )
        .unwrap()
        .steps[0]
        .model
        .to_string()
}

/// The built-in table with transcription on `model`.
fn routes_with_transcription_on(model: &str) -> ocr_models::RouteTable {
    let mut config =
        ocr_models::RouteTable::default_for(&ocr_models::ModelKey::new("mock/haiku")).to_config();
    for route in &mut config.routes {
        if route.role == ocr_models::Role::Transcribe {
            route.steps[0].model = ocr_models::ModelKey::new(model);
        }
    }
    ocr_models::RouteTable::from_config(config).unwrap()
}

async fn save_routes(env: &Env, table: Option<&ocr_models::RouteTable>) -> String {
    let mut tx = env.pool.begin().await.unwrap();
    let revision =
        wf_ocr::model_routes::replace(&mut tx, table, "owner_test", "worker test", now())
            .await
            .unwrap();
    tx.commit().await.unwrap();
    revision
}

async fn route_status(env: &Env, worker: &str) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        r#"SELECT "routesRevision", "routesNote" FROM "OcrEngineStatus" WHERE "workerId" = $1"#,
    )
    .bind(worker)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

/// Architecture §7.1: the worker runs the routes saved in `OcrModelRoute`,
/// and its built-in routes while the table is empty or invalid (a row that
/// is not a route, or a model the engine does not have). The only test that
/// writes the route table; every other test's worker never reloads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_runs_routes_saved_in_the_table_and_its_built_in_routes_when_they_are_invalid() {
    let Some(env) = Env::new().await else { return };
    let (models, engine) = two_model_engine();
    let id = unique("worker-routes");
    let worker = env.worker(&id, engine, env.ocr.clone());

    // An empty table: the built-in routes.
    save_routes(&env, None).await;
    let running = worker.reload_routes(None).await.unwrap();
    assert_eq!(
        (running.running.as_str(), running.note.as_deref()),
        ("builtin", None)
    );
    assert_eq!(transcribe_model(&models), "mock/haiku");

    // A saved table runs, and a page job reads through its route.
    let revision = save_routes(&env, Some(&routes_with_transcription_on("mock/strong"))).await;
    let running = worker.reload_routes(Some(&running)).await.unwrap();
    assert_eq!(
        (running.running.as_str(), running.note.as_deref()),
        (revision.as_str(), None)
    );
    assert_eq!(transcribe_model(&models), "mock/strong");
    assert_eq!(
        route_status(&env, &id).await,
        (Some(revision.clone()), None)
    );
    let job = env.submit("scan.png", &inked_png(), json!({}), None).await;
    for _ in 0..4 {
        if env.job(&job).await.status.terminal() {
            break;
        }
        worker.tick_job(&job, now()).await;
    }
    assert_eq!(env.job(&job).await.status, JobStatus::Completed);
    let transcribed: Vec<String> = sqlx::query_scalar(
        r#"SELECT DISTINCT "modelKey" FROM "OcrModelCall" WHERE "jobId" = $1 AND role = 'transcribe'"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        transcribed,
        ["mock/strong"],
        "the page was transcribed on the saved route"
    );

    // Unchanged: no work, the same answer.
    assert_eq!(worker.reload_routes(Some(&running)).await.unwrap(), running);

    // A model the engine does not have: refused, the built-in routes run.
    let unknown = save_routes(
        &env,
        Some(&routes_with_transcription_on("anthropic/claude-haiku-5-5")),
    )
    .await;
    let running = worker.reload_routes(Some(&running)).await.unwrap();
    assert_eq!(
        (running.read.as_str(), running.running.as_str()),
        (unknown.as_str(), "builtin")
    );
    assert!(
        running
            .note
            .as_deref()
            .unwrap()
            .contains("is not registered"),
        "{running:?}"
    );
    assert_eq!(transcribe_model(&models), "mock/haiku");
    let (status, note) = route_status(&env, &id).await;
    assert_eq!(status.as_deref(), Some("builtin"));
    assert!(note.unwrap().contains("refused by the engine"));

    // A valid table runs again, then a row that is not a route refuses the
    // whole table and the built-in routes come back.
    save_routes(&env, Some(&routes_with_transcription_on("mock/strong"))).await;
    worker.reload_routes(Some(&running)).await.unwrap();
    assert_eq!(transcribe_model(&models), "mock/strong");
    sqlx::query(
        r#"UPDATE "OcrModelRoute" SET role = 'summarise' WHERE active AND role = 'verify'"#,
    )
    .execute(&env.pool)
    .await
    .unwrap();
    // The revision names the rows, so an edit in place is read on the next
    // change; a fresh worker reads it at once.
    let running = worker.reload_routes(None).await.unwrap();
    assert_eq!(running.running, "builtin");
    assert!(
        running
            .note
            .as_deref()
            .unwrap()
            .contains("unknown role \"summarise\""),
        "{running:?}"
    );
    assert_eq!(transcribe_model(&models), "mock/haiku");

    save_routes(&env, None).await;
}

/// Counts the reads of each page's `intake` checkpoint (its unit and image).
struct CountingIntakeReads {
    inner: PgCheckpointStore,
    intake_reads: Mutex<usize>,
}

#[async_trait]
impl CheckpointStore for CountingIntakeReads {
    async fn get(
        &self,
        scope: &ocr_store::JobScope,
        key: &ocr_store::StageKey,
    ) -> ocr_store::StoreResult<Option<Vec<u8>>> {
        if key.stage == "intake" {
            *self.intake_reads.lock().unwrap() += 1;
        }
        self.inner.get(scope, key).await
    }
    async fn put(
        &self,
        scope: &ocr_store::JobScope,
        key: &ocr_store::StageKey,
        value: Vec<u8>,
        content_type: &str,
    ) -> ocr_store::StoreResult<ocr_store::StoredCheckpoint> {
        self.inner.put(scope, key, value, content_type).await
    }
    async fn remove_stage(
        &self,
        scope: &ocr_store::JobScope,
        page_no: u32,
        stage: &str,
    ) -> ocr_store::StoreResult<usize> {
        self.inner.remove_stage(scope, page_no, stage).await
    }
}

/// An Extract job with HTML output: its finalize reads each page's unit
/// (with its image) once for the document step and draws the HTML page
/// images from those same units, instead of reading and holding every image
/// a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_extract_job_with_html_reads_each_page_image_once_at_finalize() {
    let Some(env) = Env::new().await else { return };
    let pdf = ocr_raster::fixtures::pdf(&[
        ocr_raster::fixtures::text_page(&INVOICE_LINES),
        ocr_raster::fixtures::text_page(&["Receipt 7 for a second page of the same invoice run"]),
    ]);
    let job = env
        .submit(
            "invoice.pdf",
            &pdf,
            json!({ "mode": "extract", "outputs": ["json", "html"] }),
            None,
        )
        .await;
    let storage: SharedStorage = env.storage.clone();
    let checkpoints = Arc::new(CountingIntakeReads {
        inner: PgCheckpointStore::new(env.pool.clone(), storage),
        intake_reads: Mutex::new(0),
    });
    let settings = Settings {
        worker_id: unique("worker-extract-html-"),
        ..Settings::default()
    };
    let worker = Arc::new(env.build_worker(
        Arc::new(PipelineEngine::mock(None).unwrap()),
        env.ocr.clone(),
        settings,
        Some(checkpoints.clone() as Arc<dyn CheckpointStore>),
    ));
    worker.tick_job(&job, now()).await; // intake
    for _ in 0..4 {
        if env.job(&job).await.status.terminal() {
            break;
        }
        let before = *checkpoints.intake_reads.lock().unwrap();
        let report = worker.tick_job(&job, soon()).await;
        let reads = *checkpoints.intake_reads.lock().unwrap() - before;
        if report
            .outcomes
            .iter()
            .any(|(label, _)| label == "finalize:0")
        {
            assert_eq!(reads, 2, "one read per page at finalize");
        }
    }
    let row = env.job(&job).await;
    assert_eq!(row.status, JobStatus::Completed);
    let html = env
        .storage
        .bytes(&store::output_key(&env.user, &job, "html").unwrap())
        .unwrap();
    let html = String::from_utf8_lossy(&html);
    assert_eq!(
        html.matches("<img src=\"data:image/").count(),
        2,
        "every page image is drawn"
    );
}

// ---------------------------------------------------------------------------
// QF-6400: the AI model switch on the worker, against a mocked provider.

/// A local stand-in for the provider's Messages API: every `POST` is
/// recorded and answered with the staging placeholder's answer for the role
/// the request's output schema names (`ocr_pipeline::mock::reply`), so the
/// real adapter, engine and pipeline run unchanged and no real call is made.
struct MockProvider {
    base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl MockProvider {
    async fn start() -> MockProvider {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let seen = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 16 * 1024];
                    let (head_end, length) = loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (end + 4, length);
                        }
                    };
                    while buffer.len() < head_end + length {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                    }
                    let body: Value = serde_json::from_slice(&buffer[head_end..head_end + length])
                        .unwrap_or(Value::Null);
                    seen.lock().unwrap().push(body.clone());
                    let answer = MockProvider::answer(&body);
                    let reply = json!({
                        "id": "msg_qf6400", "type": "message", "role": "assistant", "model": body["model"],
                        "content": [{ "type": "text", "text": answer.to_string() }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 120, "output_tokens": 30 },
                        "input_tokens": 120
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        MockProvider { base_url, requests }
    }

    /// The placeholder's answer for the role the request's schema names.
    fn answer(body: &Value) -> Value {
        let schema = &body["output_config"]["format"]["schema"]["properties"];
        let has = |key: &str| schema.get(key).is_some();
        let role = if has("regions") {
            ocr_models::Role::Transcribe
        } else if has("lines") {
            ocr_models::Role::Reread
        } else if has("rows") {
            ocr_models::Role::TableStructure
        } else if has("rotation") {
            ocr_models::Role::LayoutHint
        } else if has("image") {
            return json!({ "image": true });
        } else {
            return json!({});
        };
        let text: Vec<String> = body["messages"][0]["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut request = ocr_models::ModelRequest::new(role, "", "");
        for part in text {
            request = request.text(part);
        }
        ocr_pipeline::mock::reply(&request)
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// A registry entry for the test, waiting for its test call (first in line).
async fn registry_model(env: &Env, provider_model: &str, page_budget_micro_usd: Option<i32>) -> String {
    let id = format!("aimodel_{}", unique("t"));
    sqlx::query(
        r#"INSERT INTO "OcrAiModel" (id, provider, "providerModel", "displayName", enabled, "thinkingOff", "thinkingOffMaxEffort",
             "maxOutputTokens", "maxImageLongEdge", "contextTokens", "priceTiers", "batchPercent", "pageBudgetMicroUsd", "probeStatus",
             "probeRequestedAt", "createdBy", "updatedBy", "createdAt", "updatedAt")
           VALUES ($1, 'anthropic', $2, 'Test model', true, 'between_tools', 'high', 128000, 1568, 1000000,
             '[{"upToPromptTokens": null, "input": 2000000, "output": 10000000, "cacheRead": 100000, "cacheWrite": 2500000}]'::jsonb,
             50, $3, 'pending', TIMESTAMP '2000-01-01', 'test', 'test', now(), now())"#,
    )
    .bind(&id)
    .bind(provider_model)
    .bind(page_budget_micro_usd)
    .execute(&env.pool)
    .await
    .unwrap();
    id
}

async fn pin(env: &Env, job: &str, model: &str) {
    sqlx::query(r#"UPDATE "OcrJob" SET "aiModel" = $2 WHERE id = $1"#)
        .bind(job)
        .bind(model)
        .execute(&env.pool)
        .await
        .unwrap();
}

/// QF-6400 end to end on a mocked provider: the worker tests a new registry
/// model with one tiny call through the real adapter (its own id, thinking
/// off its own way), registers it once it passed, and runs a job pinned to
/// it on it for every call, whatever the switch says; a job pinned to a
/// model the registry does not have waits like an outage and is never
/// charged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_on_the_registry_model_it_was_admitted_on_through_the_provider_adapter() {
    let Some(env) = Env::new().await else { return };
    let _sweeping = WHOLE_DATABASE_SWEEP.lock().await;
    // An earlier run's leftovers would be first in line for the test call.
    sqlx::query(r#"DELETE FROM "OcrAiModel" WHERE "createdBy" = 'test' AND id NOT IN (SELECT "modelId" FROM "OcrAiModelSwitch" WHERE "modelId" IS NOT NULL)"#)
        .execute(&env.pool)
        .await
        .unwrap();
    let provider = MockProvider::start().await;
    let provider_model = unique("qf6400-model-");
    let key = format!("anthropic/{provider_model}");
    // The seeded budget's headroom at this model's prices ($0.40 a page): on the
    // worker's $0.02 default one reading call's worst case would not fit.
    let id = registry_model(&env, &provider_model, Some(400_000)).await;
    let config = ocr_models::presets::ProviderConfig::new(ocr_models::secrets::Secret::new(
        "sk-ant-test-0000000000000000000",
    ))
    .with_base_url(&provider.base_url)
    .unwrap();
    let engine = Arc::new(PipelineEngine::with_provider(config, None).unwrap());
    assert!(engine.uses_registry());
    assert!(
        !engine.has_model(&key),
        "nothing is registered before the registry is read"
    );
    let worker = env.worker("worker-qf6400", engine.clone(), env.ocr.clone());

    // The test call: one tiny request on the model's own id and thinking control.
    assert!(worker.probe_models().await);
    let probe = provider.requests();
    assert_eq!(probe.len(), 1, "{probe:?}");
    assert_eq!(probe[0]["model"], provider_model.as_str());
    assert_eq!(probe[0]["thinking"], json!({ "type": "between_tools" }));
    assert_eq!(probe[0]["max_tokens"], 64);
    assert_eq!(probe[0]["output_config"]["effort"], "low");
    assert_eq!(probe[0]["messages"][0]["content"][0]["type"], "image");
    let (status, detail): (String, Option<String>) =
        sqlx::query_as(r#"SELECT "probeStatus", "probeDetail" FROM "OcrAiModel" WHERE id = $1"#)
            .bind(&id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(status, "passed", "{detail:?}");
    assert!(
        engine.has_model(&key),
        "a passed model is registered at once"
    );

    // A job pinned to it runs every call on it; the switch (on the seeded model) does not move it.
    let job = env.submit("photo.png", &inked_png(), json!({}), None).await;
    pin(&env, &job, &key).await;
    let done = env.run_job(&worker, &job, now(), 30).await;
    assert_eq!(done.status, JobStatus::Completed, "{done:?}");
    let calls = provider.requests();
    assert!(calls.len() > 1, "the page was read through the provider");
    for call in &calls[1..] {
        assert_eq!(call["model"], provider_model.as_str());
        if call.get("thinking") == Some(&json!({ "type": "disabled" })) {
            panic!("a thinking-off step used `disabled` on a between_tools model: {call}");
        }
    }
    let keys: Vec<String> =
        sqlx::query_scalar(r#"SELECT DISTINCT "modelKey" FROM "OcrModelCall" WHERE "jobId" = $1"#)
            .bind(&job)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(keys, vec![key.clone()], "cost records name the job's model");

    // The same prices on the worker's default budget: one reading call's worst case does not
    // fit, so the page stops at the budget before any call and is not charged.
    sqlx::query(r#"UPDATE "OcrAiModel" SET "pageBudgetMicroUsd" = NULL, "updatedAt" = now() WHERE id = $1"#)
        .bind(&id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert!(worker.reload_models(true).await || engine.has_model(&key));
    let capped = env.submit("photo.png", &inked_png_lines(7), json!({}), None).await;
    pin(&env, &capped, &key).await;
    let stopped = env.run_job(&worker, &capped, now(), 30).await;
    assert_eq!(stopped.error_code.as_deref(), Some("cost_limit_reached"), "{stopped:?}");
    assert_eq!(stopped.pages_charged, 0);

    // A model the registry does not have never comes back by waiting (QF-9310): the page fails at
    // once (the task is done, the page final), nothing is called and nothing is charged.
    let lost = env
        .submit("photo.png", &inked_png_lines(5), json!({}), None)
        .await;
    pin(&env, &lost, "anthropic/not-in-the-registry").await;
    let before = provider.requests().len();
    worker.tick_job(&lost, now()).await; // intake
    let report = worker.tick_job(&lost, now()).await;
    assert_eq!(
        report.outcomes,
        [("page:1".to_owned(), TaskOutcome::Completed)]
    );
    assert_eq!(provider.requests().len(), before, "no call was made");
    assert_eq!(env.job(&lost).await.pages_charged, 0);

    sqlx::query(r#"DELETE FROM "OcrAiModel" WHERE id = $1"#)
        .bind(&id)
        .execute(&env.pool)
        .await
        .unwrap();
}
