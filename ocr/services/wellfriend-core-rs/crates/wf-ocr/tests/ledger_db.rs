//! The page ledger against PostgreSQL (architecture §3, plan §10):
//!
//! - random reserve / commit / release / refund / expire / credit / debit
//!   sequences run through the database ledger and the in-memory reference
//!   model side by side: every outcome agrees, every bucket and reservation
//!   agrees after every step, and `reconcile` (counters = ledger sums,
//!   used ≤ total, single settlement, exact refunds) finds nothing;
//! - concurrent reservations never overspend, and concurrent commits of one
//!   page charge it once;
//! - the ledger is append-only, and the free grant is once per person.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL` (a disposable database with
//! the Prisma schema; the OCR migration is applied here for its CHECKs and
//! trigger).

mod common;

use std::collections::BTreeMap;

use chrono::NaiveDateTime;
use wf_ocr::ledger::db::{self, Credit};
use wf_ocr::ledger::model::Book;
use wf_ocr::ledger::model::ops::{Op, generate};
use wf_ocr::ledger::{Applied, BucketChannel, Channel, EntryType, LedgerError, Source, keys};

fn start() -> NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2031, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
}

/// The comparable shape of an outcome.
fn outcome<T>(result: &Result<Applied<T>, LedgerError>) -> String {
    match result {
        Ok(Applied::Applied(_)) => "applied".into(),
        Ok(Applied::Replayed(_)) => "replayed".into(),
        Err(LedgerError::Insufficient { needed, available }) => {
            format!("insufficient {needed} {available}")
        }
        Err(LedgerError::AlreadySettled(kind)) => format!("settled {kind:?}"),
        Err(LedgerError::PageOutOfRange(page)) => format!("range {page}"),
        Err(LedgerError::ReservationClosed) => "closed".into(),
        Err(LedgerError::Restricted) => "restricted".into(),
        Err(LedgerError::NotFound) => "not found".into(),
        Err(LedgerError::Invalid(why)) => format!("invalid {why}"),
        Err(LedgerError::Database(error)) => panic!("database error: {error}"),
    }
}

/// (source, sourceRef) → (total, used, reserved, expired, channel).
type Buckets = BTreeMap<(Source, String), (i64, i64, i64, bool, BucketChannel)>;

async fn compare(pool: &sqlx::PgPool, user: &str, book: &Book, context: &str) {
    let rows = db::buckets(pool, user).await.unwrap();
    let database: Buckets = rows
        .iter()
        .map(|row| {
            (
                (row.view.source, row.source_ref.clone()),
                (
                    row.view.total,
                    row.view.used,
                    row.view.reserved,
                    row.view.expired,
                    row.view.channel,
                ),
            )
        })
        .collect();
    let model: Buckets = book
        .refs
        .iter()
        .map(|(key, id)| {
            let bucket = book.bucket(id).unwrap();
            (
                key.clone(),
                (
                    bucket.total,
                    bucket.used,
                    bucket.reserved,
                    bucket.expired,
                    bucket.channel,
                ),
            )
        })
        .collect();
    assert_eq!(database, model, "{context}: buckets differ");
    for reservation in book.reservations.values() {
        let row = db::reservation_for_job(pool, &format!("{user}:{}", reservation.job_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.pages, row.committed, row.released, row.open),
            (
                reservation.pages,
                reservation.committed,
                reservation.released,
                !reservation.closed
            ),
            "{context}: reservation {} differs",
            reservation.job_id
        );
    }
}

async fn commit_entry(pool: &sqlx::PgPool, reservation: &str, page: i64) -> Option<String> {
    sqlx::query_scalar(r#"SELECT id FROM "OcrLedgerEntry" WHERE "idempotencyKey" = $1"#)
        .bind(keys::settle(reservation, page))
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn random_sequences_agree_with_the_reference_model_and_reconcile() {
    let Some(pool) = common::pool().await else {
        return;
    };
    let seeds: u64 = std::env::var("WF_OCR_LEDGER_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    for seed in 0..seeds {
        let user = common::unique("ledger_");
        let mut book = Book::new(start());
        let ops = generate(seed, 140);
        for (step, op) in ops.iter().enumerate() {
            book.now += chrono::Duration::seconds(1);
            let now = book.now;
            let context = format!("seed {seed} step {step} {op:?}");
            let job = |name: &str| format!("{user}:{name}");
            match op {
                Op::Credit {
                    source,
                    channel,
                    source_ref,
                    pages,
                    expires_in_hours,
                    kind,
                } => {
                    let expires = expires_in_hours.map(|h| now + chrono::Duration::hours(h));
                    let key = format!("credit:{step}");
                    let model =
                        book.credit(*source, *channel, source_ref, *pages, expires, *kind, &key);
                    let db_key = format!("{user}:{key}");
                    let credit = Credit {
                        source: *source,
                        channel: *channel,
                        source_ref,
                        pages: *pages,
                        expires_at: expires,
                        kind: *kind,
                        key: &db_key,
                        reason: None,
                    };
                    let database = db::credit(&pool, &user, &credit, now).await;
                    assert_eq!(outcome(&model), outcome(&database), "{context}");
                }
                Op::Debit {
                    bucket_index,
                    pages,
                } => {
                    let Some(bucket) = book.buckets.get(*bucket_index).cloned() else {
                        continue;
                    };
                    let source_ref = book
                        .refs
                        .iter()
                        .find(|(_, id)| **id == bucket.id)
                        .map(|((_, r), _)| r.clone())
                        .unwrap();
                    let db_bucket = db::buckets(&pool, &user)
                        .await
                        .unwrap()
                        .into_iter()
                        .find(|row| {
                            row.view.source == bucket.source && row.source_ref == source_ref
                        })
                        .unwrap()
                        .view
                        .id;
                    let model = book.debit(&bucket.id, *pages, &format!("debit:{step}"));
                    let database = db::debit(
                        &pool,
                        &user,
                        &db_bucket,
                        *pages,
                        &format!("{user}:debit:{step}"),
                        "test adjustment",
                        now,
                    )
                    .await;
                    assert_eq!(outcome(&model), outcome(&database), "{context}");
                }
                Op::Reserve {
                    job: name,
                    channel,
                    pages,
                } => {
                    let model = book.reserve(name, *channel, *pages);
                    let database = db::reserve(
                        &pool,
                        &user,
                        &job(name),
                        *channel,
                        *pages,
                        now + chrono::Duration::hours(6),
                        now,
                    )
                    .await;
                    assert_eq!(outcome(&model), outcome(&database), "{context}");
                }
                Op::Commit { job: name, page_no } | Op::Release { job: name, page_no } => {
                    let (Some(model_id), Some(row)) = (
                        book.reservation_for(name).map(|r| r.id.clone()),
                        db::reservation_for_job(&pool, &job(name)).await.unwrap(),
                    ) else {
                        continue;
                    };
                    let (model, database) = if matches!(op, Op::Commit { .. }) {
                        (
                            book.commit(&model_id, *page_no),
                            db::commit_page(&pool, &row.id, *page_no, now).await,
                        )
                    } else {
                        (
                            book.release(&model_id, *page_no),
                            db::release_page(&pool, &row.id, *page_no, "test", now).await,
                        )
                    };
                    assert_eq!(outcome(&model), outcome(&database), "{context}");
                }
                Op::ReleaseRest { job: name } => {
                    let (Some(model_id), Some(row)) = (
                        book.reservation_for(name).map(|r| r.id.clone()),
                        db::reservation_for_job(&pool, &job(name)).await.unwrap(),
                    ) else {
                        continue;
                    };
                    let model = book.release_rest(&model_id).unwrap();
                    let database = db::release_rest(&pool, &row.id, "test", now).await.unwrap();
                    assert_eq!(model, database, "{context}");
                }
                Op::Refund { job: name, page_no } => {
                    let (Some(model_id), Some(row)) = (
                        book.reservation_for(name).map(|r| r.id.clone()),
                        db::reservation_for_job(&pool, &job(name)).await.unwrap(),
                    ) else {
                        continue;
                    };
                    let model_entry = book
                        .entry_by_key(&keys::settle(&model_id, *page_no))
                        .map(|e| e.id.clone());
                    let db_entry = commit_entry(&pool, &row.id, *page_no).await;
                    assert_eq!(model_entry.is_some(), db_entry.is_some(), "{context}");
                    if let (Some(model_entry), Some(db_entry)) = (model_entry, db_entry) {
                        let model = book.refund(&model_entry);
                        let database = db::refund(&pool, &db_entry, "test refund", now).await;
                        assert_eq!(outcome(&model), outcome(&database), "{context}");
                    }
                }
                Op::Tick { hours } => book.now += chrono::Duration::hours(*hours),
                Op::ExpireDue => {
                    let model = book.expire_due();
                    let database = db::expire_due_for_user(&pool, &user, now).await.unwrap();
                    assert_eq!(model, database, "{context}");
                }
                Op::Overflow(on) => {
                    book.overflow = *on;
                    db::set_overflow(&pool, &user, *on, now).await.unwrap();
                }
            }
            compare(&pool, &user, &book, &context).await;
            assert!(
                book.violations().is_empty(),
                "{context}: {:?}",
                book.violations()
            );
            if step % 20 == 19 {
                assert_eq!(
                    db::reconcile(&pool, &user).await.unwrap(),
                    Vec::<String>::new(),
                    "{context}"
                );
            }
        }
        assert_eq!(
            db::reconcile(&pool, &user).await.unwrap(),
            Vec::<String>::new(),
            "seed {seed}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reservations_never_overspend_and_a_page_is_charged_once() {
    let Some(pool) = common::pool().await else {
        return;
    };
    let user = common::unique("race_");
    let now = wf_foundation::time::now();
    let key = format!("{user}:grant");
    let credit = Credit {
        source: Source::FreeApi,
        channel: BucketChannel::Api,
        source_ref: "free",
        pages: 100,
        expires_at: None,
        kind: EntryType::Grant,
        key: &key,
        reason: None,
    };
    db::credit(&pool, &user, &credit, now).await.unwrap();
    let mut tasks = Vec::new();
    for index in 0..20 {
        let (pool, user) = (pool.clone(), user.clone());
        tasks.push(tokio::spawn(async move {
            db::reserve(
                &pool,
                &user,
                &format!("{user}:job{index}"),
                Channel::Api,
                10,
                now + chrono::Duration::hours(6),
                now,
            )
            .await
        }));
    }
    let mut granted = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(Applied::Applied(_)) => granted += 1,
            Err(LedgerError::Insufficient { .. }) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(granted, 10, "exactly the pages there were");
    let bucket = db::buckets(&pool, &user).await.unwrap().remove(0).view;
    assert_eq!((bucket.total, bucket.used, bucket.reserved), (100, 0, 100));

    // Whichever ten won, take one of them.
    let job: String = sqlx::query_scalar(
        r#"SELECT "jobId" FROM "OcrReservation" WHERE "userId" = $1 ORDER BY "jobId" LIMIT 1"#,
    )
    .bind(&user)
    .fetch_one(&pool)
    .await
    .unwrap();
    let reservation = db::reservation_for_job(&pool, &job).await.unwrap().unwrap();
    let mut commits = Vec::new();
    for _ in 0..10 {
        let (pool, id) = (pool.clone(), reservation.id.clone());
        commits.push(tokio::spawn(async move {
            db::commit_page(&pool, &id, 1, now).await
        }));
    }
    let mut applied = 0;
    for task in commits {
        if task.await.unwrap().unwrap().applied() {
            applied += 1;
        }
    }
    assert_eq!(
        applied, 1,
        "one charge for one page, however many retries race"
    );
    let bucket = db::buckets(&pool, &user).await.unwrap().remove(0).view;
    assert_eq!((bucket.used, bucket.reserved), (1, 99));
    assert_eq!(
        db::reconcile(&pool, &user).await.unwrap(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn the_ledger_is_append_only() {
    let Some(pool) = common::pool().await else {
        return;
    };
    let user = common::unique("append_");
    let key = format!("{user}:grant");
    let credit = Credit {
        source: Source::Topup,
        channel: BucketChannel::Both,
        source_ref: "t1",
        pages: 5,
        expires_at: None,
        kind: EntryType::Topup,
        key: &key,
        reason: None,
    };
    db::credit(&pool, &user, &credit, wf_foundation::time::now())
        .await
        .unwrap();
    let id: String =
        sqlx::query_scalar(r#"SELECT id FROM "OcrLedgerEntry" WHERE "idempotencyKey" = $1"#)
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        sqlx::query(r#"UPDATE "OcrLedgerEntry" SET pages = 50 WHERE id = $1"#)
            .bind(&id)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query(r#"DELETE FROM "OcrLedgerEntry" WHERE id = $1"#)
            .bind(&id)
            .execute(&pool)
            .await
            .is_err()
    );
    // Account deletion may pseudonymise the owner; nothing else changes.
    sqlx::query(r#"UPDATE "OcrLedgerEntry" SET "userId" = 'deleted-user' WHERE id = $1"#)
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    // The bucket CHECK refuses an impossible balance even from raw SQL.
    assert!(
        sqlx::query(r#"UPDATE "OcrPageBucket" SET "pagesUsed" = 6 WHERE "userId" = $1"#)
            .bind(&user)
            .execute(&pool)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn free_pages_are_granted_once_per_person() {
    let Some(pool) = common::pool().await else {
        return;
    };
    let now = wf_foundation::time::now();
    let (first, second, unverified) = (
        common::unique("grant_"),
        common::unique("grant_"),
        common::unique("grant_"),
    );
    let email = format!("{first}@Example.test");
    assert!(
        !db::grant_free(
            &pool,
            &unverified,
            &format!("{unverified}@example.test"),
            false,
            now
        )
        .await
        .unwrap(),
        "verified e-mail only"
    );
    assert!(
        db::grant_free(&pool, &first, &email, true, now)
            .await
            .unwrap()
    );
    assert!(
        !db::grant_free(&pool, &first, &email, true, now)
            .await
            .unwrap(),
        "never twice for one account"
    );
    assert!(
        !db::grant_free(&pool, &second, &email.to_uppercase(), true, now)
            .await
            .unwrap(),
        "never twice for one address"
    );
    let buckets = db::buckets(&pool, &first).await.unwrap();
    let totals: Vec<(Source, BucketChannel, i64)> = buckets
        .iter()
        .map(|b| (b.view.source, b.view.channel, b.view.total))
        .collect();
    assert_eq!(
        totals,
        [
            (Source::FreeApi, BucketChannel::Api, 1_000),
            (Source::FreeBrowser, BucketChannel::Browser, 2_000)
        ]
    );
    assert!(db::buckets(&pool, &second).await.unwrap().is_empty());
    // An API job cannot spend browser pages, and the other way round.
    assert!(matches!(
        db::reserve(
            &pool,
            &first,
            &format!("{first}:big"),
            Channel::Api,
            1_001,
            now + chrono::Duration::hours(1),
            now
        )
        .await,
        Err(LedgerError::Insufficient {
            needed: 1_001,
            available: 1_000
        })
    ));
}
