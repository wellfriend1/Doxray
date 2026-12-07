//! The ledger in PostgreSQL. Every operation is one transaction that first
//! locks the person's `OcrPageAccount` row (`FOR UPDATE`), so two operations on
//! one balance never interleave (architecture §3.5, §19.5 "two jobs started at
//! the same moment"). Lock order everywhere: job row (when the caller holds
//! one) → account → reservation → buckets.
//!
//! Each `*_tx` function runs inside a caller's transaction; the plain
//! functions open and commit their own.

use std::collections::HashMap;

use chrono::NaiveDateTime;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};
use wf_foundation::ids::row_id;

use super::{
    Allocation, Applied, BucketChannel, BucketView, Channel, EntryType, FREE_API_PAGES,
    FREE_BROWSER_PAGES, LedgerError, Source, commit_bucket, keys, plan_repayment, plan_reservation,
    release_bucket,
};

type Result<T> = std::result::Result<T, LedgerError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub user_id: String,
    pub overflow: bool,
    pub restricted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationRow {
    pub id: String,
    pub account_id: String,
    pub user_id: String,
    pub job_id: String,
    pub channel: Channel,
    pub pages: i64,
    pub committed: i64,
    pub released: i64,
    pub split: Vec<Allocation>,
    pub open: bool,
    pub expires_at: NaiveDateTime,
}

/// A bucket with the fields `/usage` shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketRow {
    pub view: BucketView,
    pub source_ref: String,
}

fn int(value: i64) -> Result<i32> {
    i32::try_from(value).map_err(|_| LedgerError::Invalid("page count out of range"))
}

/// Creates the account on first use and locks it for this transaction.
pub async fn lock_account(
    conn: &mut PgConnection,
    user_id: &str,
    now: NaiveDateTime,
) -> Result<Account> {
    sqlx::query(
        r#"INSERT INTO "OcrPageAccount" (id, "userId", overflow, restricted, "createdAt", "updatedAt")
           VALUES ($1, $2, true, false, $3, $3) ON CONFLICT ("userId") DO NOTHING"#,
    )
    .bind(row_id())
    .bind(user_id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let row = sqlx::query(r#"SELECT id, "userId", overflow, restricted FROM "OcrPageAccount" WHERE "userId" = $1 FOR UPDATE"#)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(Account {
        id: row.get("id"),
        user_id: row.get("userId"),
        overflow: row.get("overflow"),
        restricted: row.get("restricted"),
    })
}

pub async fn account(pool: &PgPool, user_id: &str) -> Result<Option<Account>> {
    let row = sqlx::query(
        r#"SELECT id, "userId", overflow, restricted FROM "OcrPageAccount" WHERE "userId" = $1"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| Account {
        id: row.get("id"),
        user_id: row.get("userId"),
        overflow: row.get("overflow"),
        restricted: row.get("restricted"),
    }))
}

/// [`account`] and the database's clock ([`crate::queue::DB_NOW`]) in one
/// statement: what the API compares bucket expiries with, the clock the
/// expiry sweeper and every reservation use, never the API server's.
pub async fn account_at(pool: &PgPool, user_id: &str) -> Result<(Option<Account>, NaiveDateTime)> {
    let row = sqlx::query(&format!(
        r#"SELECT a.id, a."userId", a.overflow, a.restricted, {} AS "asOf"
           FROM (SELECT 1) one LEFT JOIN "OcrPageAccount" a ON a."userId" = $1"#,
        crate::queue::DB_NOW
    ))
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    let account = row.get::<Option<String>, _>("id").map(|id| Account {
        id,
        user_id: row.get("userId"),
        overflow: row.get("overflow"),
        restricted: row.get("restricted"),
    });
    Ok((account, row.get("asOf")))
}

pub async fn set_overflow(
    pool: &PgPool,
    user_id: &str,
    overflow: bool,
    now: NaiveDateTime,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let account = lock_account(&mut tx, user_id, now).await?;
    sqlx::query(r#"UPDATE "OcrPageAccount" SET overflow = $2, "updatedAt" = $3 WHERE id = $1"#)
        .bind(&account.id)
        .bind(overflow)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

const BUCKET_COLUMNS: &str = r#"id, channel, source, "sourceRef", "pagesTotal", "pagesUsed", "pagesReserved", "expiresAt", "expiredAt", "createdAt""#;

fn bucket_row(row: &sqlx::postgres::PgRow) -> Result<BucketRow> {
    let channel: String = row.get("channel");
    let source: String = row.get("source");
    let expired_at: Option<NaiveDateTime> = row.get("expiredAt");
    Ok(BucketRow {
        view: BucketView {
            id: row.get("id"),
            channel: BucketChannel::parse(&channel)
                .ok_or(LedgerError::Invalid("unknown bucket channel"))?,
            source: Source::parse(&source).ok_or(LedgerError::Invalid("unknown bucket source"))?,
            total: i64::from(row.get::<i32, _>("pagesTotal")),
            used: i64::from(row.get::<i32, _>("pagesUsed")),
            reserved: i64::from(row.get::<i32, _>("pagesReserved")),
            expires_at: row.get("expiresAt"),
            expired: expired_at.is_some(),
            created_at: row.get("createdAt"),
        },
        source_ref: row.get("sourceRef"),
    })
}

/// The account's buckets, locked for this transaction (after [`lock_account`]).
pub async fn locked_buckets(conn: &mut PgConnection, account_id: &str) -> Result<Vec<BucketView>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {BUCKET_COLUMNS} FROM "OcrPageBucket" WHERE "accountId" = $1 ORDER BY "createdAt", id FOR UPDATE"#
    ))
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| bucket_row(row).map(|bucket| bucket.view))
        .collect()
}

/// Every bucket of a person, oldest first.
pub async fn buckets(pool: &PgPool, user_id: &str) -> Result<Vec<BucketRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {BUCKET_COLUMNS} FROM "OcrPageBucket" WHERE "userId" = $1 ORDER BY "createdAt", id"#
    ))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    rows.iter().map(bucket_row).collect()
}

/// An entry already written under `key`: (id, type, bucket).
async fn entry_by_key(
    conn: &mut PgConnection,
    key: &str,
) -> Result<Option<(String, EntryType, String)>> {
    let row = sqlx::query(
        r#"SELECT id, type, "bucketId" FROM "OcrLedgerEntry" WHERE "idempotencyKey" = $1"#,
    )
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| {
        let kind: String = row.get("type");
        Ok((
            row.get("id"),
            EntryType::parse(&kind).ok_or(LedgerError::Invalid("unknown entry type"))?,
            row.get("bucketId"),
        ))
    })
    .transpose()
}

/// One appended entry; `job`, `page` and `reverses` are optional references.
struct NewEntry<'a> {
    bucket: &'a str,
    kind: EntryType,
    pages: i64,
    reservation: Option<&'a str>,
    job: Option<&'a str>,
    page_no: Option<i64>,
    reverses: Option<&'a str>,
    reason: Option<&'a str>,
    key: &'a str,
}

impl<'a> NewEntry<'a> {
    fn new(bucket: &'a str, kind: EntryType, pages: i64, key: &'a str) -> Self {
        NewEntry {
            bucket,
            kind,
            pages,
            reservation: None,
            job: None,
            page_no: None,
            reverses: None,
            reason: None,
            key,
        }
    }
}

/// Appends the entry and applies its effect to the bucket's counters, in the
/// caller's transaction (the database CHECK refuses an impossible result).
/// The entry is stamped on the database's clock ([`crate::queue::DB_NOW`]):
/// `/usage` counts entries by the database's day and month, whichever
/// worker or API server appended them.
async fn append(
    conn: &mut PgConnection,
    account: &Account,
    entry: NewEntry<'_>,
    now: NaiveDateTime,
) -> Result<String> {
    let id = row_id();
    sqlx::query(&format!(
        r#"INSERT INTO "OcrLedgerEntry" (id, "accountId", "userId", "bucketId", type, pages, "reservationId", "jobId", "pageNo",
             "reversesId", reason, "idempotencyKey", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, {})"#,
        crate::queue::DB_NOW
    ))
    .bind(&id)
    .bind(&account.id)
    .bind(&account.user_id)
    .bind(entry.bucket)
    .bind(entry.kind.as_str())
    .bind(int(entry.pages)?)
    .bind(entry.reservation)
    .bind(entry.job)
    .bind(entry.page_no.map(int).transpose()?)
    .bind(entry.reverses)
    .bind(entry.reason)
    .bind(entry.key)
    .execute(&mut *conn)
    .await?;
    let (total, used, reserved) = entry.kind.effect(entry.pages);
    // A REVERSAL also counts what it took: the CHECK lets a bucket be
    // over-spent by at most that (invariant 1's exception).
    let reversed = if entry.kind == EntryType::Reversal {
        -entry.pages
    } else {
        0
    };
    sqlx::query(
        r#"UPDATE "OcrPageBucket" SET "pagesTotal" = "pagesTotal" + $2, "pagesUsed" = "pagesUsed" + $3,
             "pagesReserved" = "pagesReserved" + $4, "pagesReversed" = "pagesReversed" + $6, "updatedAt" = $5 WHERE id = $1"#,
    )
    .bind(entry.bucket)
    .bind(int(total)?)
    .bind(int(used)?)
    .bind(int(reserved)?)
    .bind(now)
    .bind(int(reversed)?)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

/// Pages that came back to an expired bucket expire with it.
async fn expire_returned(
    conn: &mut PgConnection,
    account: &Account,
    bucket: &str,
    pages: i64,
    after_entry: &str,
    now: NaiveDateTime,
) -> Result<()> {
    let expired: Option<NaiveDateTime> =
        sqlx::query_scalar(r#"SELECT "expiredAt" FROM "OcrPageBucket" WHERE id = $1"#)
            .bind(bucket)
            .fetch_one(&mut *conn)
            .await?;
    if expired.is_some() {
        let key = keys::expire_after(after_entry);
        append(
            conn,
            account,
            NewEntry::new(bucket, EntryType::Expire, -pages, &key),
            now,
        )
        .await?;
    }
    Ok(())
}

/// A credit: GRANT, TOPUP, TOPUP_BONUS or a positive ADJUST.
#[derive(Clone, Debug)]
pub struct Credit<'a> {
    pub source: Source,
    pub channel: BucketChannel,
    pub source_ref: &'a str,
    pub pages: i64,
    pub expires_at: Option<NaiveDateTime>,
    pub kind: EntryType,
    pub key: &'a str,
    pub reason: Option<&'a str>,
}

/// Adds pages to the bucket of `(source, source_ref)`, creating it on first
/// use. Idempotent by `key`. Returns the bucket id.
pub async fn credit_tx(
    conn: &mut PgConnection,
    user_id: &str,
    credit: &Credit<'_>,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    if !credit.kind.is_credit() || credit.pages <= 0 {
        return Err(LedgerError::Invalid(
            "a credit adds a positive number of pages",
        ));
    }
    if credit.kind == EntryType::Adjust
        && credit.reason.is_none_or(|reason| reason.trim().is_empty())
    {
        return Err(LedgerError::Invalid("an adjustment needs a reason"));
    }
    let account = lock_account(conn, user_id, now).await?;
    if let Some((_, _, bucket)) = entry_by_key(conn, credit.key).await? {
        return Ok(Applied::Replayed(bucket));
    }
    sqlx::query(
        r#"INSERT INTO "OcrPageBucket" (id, "accountId", "userId", channel, source, "sourceRef", "pagesTotal", "pagesUsed",
             "pagesReserved", "expiresAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, 0, 0, 0, $7, $8, $8)
           ON CONFLICT ("accountId", source, "sourceRef") DO NOTHING"#,
    )
    .bind(row_id())
    .bind(&account.id)
    .bind(user_id)
    .bind(credit.channel.as_str())
    .bind(credit.source.as_str())
    .bind(credit.source_ref)
    .bind(credit.expires_at)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let row = sqlx::query(
        r#"SELECT id, "expiredAt" FROM "OcrPageBucket" WHERE "accountId" = $1 AND source = $2 AND "sourceRef" = $3 FOR UPDATE"#,
    )
    .bind(&account.id)
    .bind(credit.source.as_str())
    .bind(credit.source_ref)
    .fetch_one(&mut *conn)
    .await?;
    let bucket: String = row.get("id");
    if row.get::<Option<NaiveDateTime>, _>("expiredAt").is_some() {
        return Err(LedgerError::Invalid("the bucket has expired"));
    }
    let mut entry = NewEntry::new(&bucket, credit.kind, credit.pages, credit.key);
    entry.reason = credit.reason;
    append(conn, &account, entry, now).await?;
    Ok(Applied::Applied(bucket))
}

pub async fn credit(
    pool: &PgPool,
    user_id: &str,
    credit: &Credit<'_>,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let mut tx = pool.begin().await?;
    let result = credit_tx(&mut tx, user_id, credit, now).await?;
    tx.commit().await?;
    Ok(result)
}

/// A negative ADJUST (admin action with a reason): never below what the
/// bucket has used or holds.
pub async fn debit(
    pool: &PgPool,
    user_id: &str,
    bucket: &str,
    pages: i64,
    key: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    if pages <= 0 || reason.trim().is_empty() {
        return Err(LedgerError::Invalid(
            "a debit removes a positive number of pages and needs a reason",
        ));
    }
    let mut tx = pool.begin().await?;
    let account = lock_account(&mut tx, user_id, now).await?;
    if let Some((id, _, _)) = entry_by_key(&mut tx, key).await? {
        return Ok(Applied::Replayed(id));
    }
    let buckets = locked_buckets(&mut tx, &account.id).await?;
    let target = buckets
        .iter()
        .find(|b| b.id == bucket)
        .ok_or(LedgerError::NotFound)?;
    if target.available() < pages {
        return Err(LedgerError::Insufficient {
            needed: pages,
            available: target.available(),
        });
    }
    let mut entry = NewEntry::new(bucket, EntryType::Adjust, -pages, key);
    entry.reason = Some(reason);
    let id = append(&mut tx, &account, entry, now).await?;
    tx.commit().await?;
    Ok(Applied::Applied(id))
}

/// REVERSAL (architecture §3.7): a refund or chargeback takes `pages` back
/// from the paid bucket (a top-up, or a plan period) of `(source,
/// source_ref)`, even pages it has already used, in the caller's transaction after [`lock_account`]. The bucket may
/// then be in deficit; [`repay_deficits_tx`] repays what it can and the caller
/// restricts the account while a deficit remains. Idempotent by `key`.
#[allow(clippy::too_many_arguments)]
pub async fn reverse_tx(
    conn: &mut PgConnection,
    account: &Account,
    source: Source,
    source_ref: &str,
    pages: i64,
    key: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    if pages <= 0 || !source.reversible() || reason.trim().is_empty() {
        return Err(LedgerError::Invalid(
            "a reversal takes back a positive number of paid pages, with a reason",
        ));
    }
    if let Some((id, _, _)) = entry_by_key(conn, key).await? {
        return Ok(Applied::Replayed(id));
    }
    let row = sqlx::query(
        r#"SELECT id, "pagesTotal" FROM "OcrPageBucket" WHERE "accountId" = $1 AND source = $2 AND "sourceRef" = $3 FOR UPDATE"#,
    )
    .bind(&account.id)
    .bind(source.as_str())
    .bind(source_ref)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(LedgerError::NotFound)?;
    let bucket: String = row.get("id");
    if i64::from(row.get::<i32, _>("pagesTotal")) < pages {
        return Err(LedgerError::Invalid(
            "a reversal takes back at most what the bucket holds",
        ));
    }
    let mut entry = NewEntry::new(&bucket, EntryType::Reversal, -pages, key);
    entry.reason = Some(reason);
    let id = append(conn, account, entry, now).await?;
    Ok(Applied::Applied(id))
}

/// Repays deficits of paid buckets from available top-up pages
/// ([`super::plan_repayment`]), as a pair of ADJUST entries per move keyed by
/// the entry that triggered it. Returns the pages moved and whether a deficit
/// remains, in the caller's transaction after [`lock_account`].
pub async fn repay_deficits_tx(
    conn: &mut PgConnection,
    account: &Account,
    trigger: &str,
    now: NaiveDateTime,
) -> Result<(i64, bool)> {
    let buckets = locked_buckets(conn, &account.id).await?;
    let mut moved = 0;
    for repayment in plan_repayment(&buckets, now) {
        let out = keys::repay(trigger, &repayment.from, &repayment.to, "out");
        if entry_by_key(conn, &out).await?.is_some() {
            continue;
        }
        let mut debit = NewEntry::new(&repayment.from, EntryType::Adjust, -repayment.pages, &out);
        debit.reason = Some("top-up pages repay a reversed top-up");
        append(conn, account, debit, now).await?;
        let into = keys::repay(trigger, &repayment.from, &repayment.to, "in");
        let mut credit = NewEntry::new(&repayment.to, EntryType::Adjust, repayment.pages, &into);
        credit.reason = Some("deficit repaid from top-up pages");
        append(conn, account, credit, now).await?;
        moved += repayment.pages;
    }
    let remaining: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrPageBucket" WHERE "accountId" = $1 AND source IN ('topup','topup_bonus','plan')
             AND "pagesUsed" + "pagesReserved" > "pagesTotal")"#,
    )
    .bind(&account.id)
    .fetch_one(&mut *conn)
    .await?;
    Ok((moved, remaining))
}

/// Sets the account's `restricted` flag (new jobs answer `402
/// account_restricted` while it is set), in the caller's transaction.
pub async fn set_restricted_tx(
    conn: &mut PgConnection,
    account: &Account,
    restricted: bool,
    now: NaiveDateTime,
) -> Result<()> {
    sqlx::query(
        r#"UPDATE "OcrPageAccount" SET restricted = $2, "updatedAt" = $3 WHERE id = $1 AND restricted <> $2"#,
    )
    .bind(&account.id)
    .bind(restricted)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// QF-4617 (WF-190): the mailbox an address delivers to, as the free grant's
/// "one person" identity: trimmed and lowercased, a `+tag` dropped for every
/// domain, and for Gmail the dots dropped and `googlemail.com` read as
/// `gmail.com`. `a.b+1@googlemail.com` and `ab@gmail.com` are one mailbox.
pub fn canonical_mailbox(email: &str) -> String {
    let normalized = wf_foundation::identity::normalize_email(email);
    let Some((local, domain)) = normalized.rsplit_once('@') else {
        return normalized;
    };
    let domain = if domain == "googlemail.com" { "gmail.com" } else { domain };
    let local = local.split('+').next().unwrap_or(local);
    let local = if domain == "gmail.com" { local.replace('.', "") } else { local.to_owned() };
    if local.is_empty() {
        return normalized;
    }
    format!("{local}@{domain}")
}

/// The SHA-256 of the canonical mailbox, the free grant's identity.
pub fn email_hash(email: &str) -> String {
    hex::encode(Sha256::digest(canonical_mailbox(email).as_bytes()))
}

/// The identity hash grants recorded before QF-4617 (the address only
/// trimmed and lowercased); still checked so an old grant counts.
pub fn legacy_email_hash(email: &str) -> String {
    hex::encode(Sha256::digest(
        wf_foundation::identity::normalize_email(email).as_bytes(),
    ))
}

/// The SHA-256 of a Google account's subject (`sub`), the free grant's
/// Google identity signal.
pub fn google_subject_hash(subject: &str) -> String {
    hex::encode(Sha256::digest(
        format!("google:{}", subject.trim()).as_bytes(),
    ))
}

/// The SHA-256 of a verified phone number, digits only (E.164 without the
/// `+`), the free grant's phone identity signal.
pub fn phone_hash(phone: &str) -> String {
    let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
    hex::encode(Sha256::digest(format!("phone:{digits}").as_bytes()))
}

/// The free grant's identity signals besides the verified e-mail
/// (architecture §16). Each one that is present may hold one grant only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrantSignals {
    /// The Google account's subject, from the person's sign-in account.
    pub google_subject: Option<String>,
    /// A verified phone number. Nothing supplies one yet: Wellfriend's
    /// sign-in has no verified phone.
    pub phone: Option<String>,
}

/// The once-per-person free grant: 1,000 API pages and 2,000 browser pages,
/// only for a verified address, and never twice for one account or one
/// address. Returns whether pages were granted now.
pub async fn grant_free(
    pool: &PgPool,
    user_id: &str,
    email: &str,
    email_verified: bool,
    now: NaiveDateTime,
) -> Result<bool> {
    grant_free_with(
        pool,
        user_id,
        email,
        email_verified,
        &GrantSignals::default(),
        now,
    )
    .await
}

/// [`grant_free`] with the other identity signals: no grant when the Google
/// account or the phone already holds one (`OcrFreeGrant` is unique on each,
/// so this holds under concurrency too).
pub async fn grant_free_with(
    pool: &PgPool,
    user_id: &str,
    email: &str,
    email_verified: bool,
    signals: &GrantSignals,
    now: NaiveDateTime,
) -> Result<bool> {
    if !email_verified || email.trim().is_empty() {
        return Ok(false);
    }
    let google = signals
        .google_subject
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(google_subject_hash);
    let phone = signals
        .phone
        .as_deref()
        .filter(|p| p.chars().any(|c| c.is_ascii_digit()))
        .map(phone_hash);
    let mut tx = pool.begin().await?;
    // QF-4617: a grant recorded under the old hash of this mailbox, or of the
    // canonical form itself, already used the person's grant.
    let legacy_taken: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrFreeGrant" WHERE "emailHash" IN ($1, $2) AND "userId" <> $3)"#,
    )
    .bind(legacy_email_hash(email))
    .bind(hex::encode(Sha256::digest(canonical_mailbox(email).as_bytes())))
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    if legacy_taken {
        tx.commit().await?;
        return Ok(false);
    }
    let granted = sqlx::query(
        r#"INSERT INTO "OcrFreeGrant" (id, "userId", "emailHash", "googleSubHash", "phoneHash", "apiPages", "browserPages", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING"#,
    )
    .bind(row_id())
    .bind(user_id)
    .bind(email_hash(email))
    .bind(&google)
    .bind(&phone)
    .bind(int(FREE_API_PAGES)?)
    .bind(int(FREE_BROWSER_PAGES)?)
    .bind(now)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if granted {
        for (source, channel, pages) in [
            (Source::FreeApi, BucketChannel::Api, FREE_API_PAGES),
            (
                Source::FreeBrowser,
                BucketChannel::Browser,
                FREE_BROWSER_PAGES,
            ),
        ] {
            let key = keys::free_grant(source.as_str(), user_id);
            let credit = Credit {
                source,
                channel,
                source_ref: "free",
                pages,
                expires_at: None,
                kind: EntryType::Grant,
                key: &key,
                reason: None,
            };
            credit_tx(&mut tx, user_id, &credit, now).await?;
        }
    }
    tx.commit().await?;
    Ok(granted)
}

/// Records identity signals the person's grant did not have when it was made
/// (a Google account linked later), so a later account with the same Google
/// account or phone gets no second grant. A signal another grant already
/// holds is left out. Returns whether anything was recorded.
pub async fn record_grant_signals(
    pool: &PgPool,
    user_id: &str,
    signals: &GrantSignals,
) -> Result<bool> {
    let mut recorded = false;
    for (column, hash) in [
        (
            r#""googleSubHash""#,
            signals.google_subject.as_deref().map(google_subject_hash),
        ),
        (r#""phoneHash""#, signals.phone.as_deref().map(phone_hash)),
    ] {
        let Some(hash) = hash else { continue };
        let result = sqlx::query(&format!(
            r#"UPDATE "OcrFreeGrant" SET {column} = $2 WHERE "userId" = $1 AND {column} IS NULL
                 AND NOT EXISTS (SELECT 1 FROM "OcrFreeGrant" g WHERE g.{column} = $2)"#
        ))
        .bind(user_id)
        .bind(&hash)
        .execute(pool)
        .await;
        match result {
            Ok(done) => recorded |= done.rows_affected() == 1,
            // Another grant took the same signal at the same moment.
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(recorded)
}

const RESERVATION_COLUMNS: &str = r#"id, "accountId", "userId", "jobId", channel, pages, "pagesCommitted", "pagesReleased", split, status, "expiresAt""#;

fn reservation_row(row: &sqlx::postgres::PgRow) -> Result<ReservationRow> {
    let channel: String = row.get("channel");
    let split: serde_json::Value = row.get("split");
    let status: String = row.get("status");
    Ok(ReservationRow {
        id: row.get("id"),
        account_id: row.get("accountId"),
        user_id: row.get("userId"),
        job_id: row.get("jobId"),
        channel: Channel::parse(&channel)
            .ok_or(LedgerError::Invalid("unknown reservation channel"))?,
        pages: i64::from(row.get::<i32, _>("pages")),
        committed: i64::from(row.get::<i32, _>("pagesCommitted")),
        released: i64::from(row.get::<i32, _>("pagesReleased")),
        split: serde_json::from_value(split)
            .map_err(|_| LedgerError::Invalid("unreadable reservation split"))?,
        open: status == "OPEN",
        expires_at: row.get("expiresAt"),
    })
}

pub async fn reservation_for_job(pool: &PgPool, job_id: &str) -> Result<Option<ReservationRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {RESERVATION_COLUMNS} FROM "OcrReservation" WHERE "jobId" = $1"#
    ))
    .bind(job_id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(reservation_row).transpose()
}

/// Holds `pages` pages for `job_id`, drawn across buckets in spending order.
/// Nothing is held unless all of it fits (`Insufficient` carries what the
/// channel has). Idempotent per job.
#[allow(clippy::too_many_arguments)]
pub async fn reserve_tx(
    conn: &mut PgConnection,
    user_id: &str,
    job_id: &str,
    channel: Channel,
    pages: i64,
    expires_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Applied<ReservationRow>> {
    let account = lock_account(conn, user_id, now).await?;
    if let Some(row) = sqlx::query(&format!(
        r#"SELECT {RESERVATION_COLUMNS} FROM "OcrReservation" WHERE "jobId" = $1"#
    ))
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?
    {
        return Ok(Applied::Replayed(reservation_row(&row)?));
    }
    if account.restricted {
        return Err(LedgerError::Restricted);
    }
    let buckets = locked_buckets(conn, &account.id).await?;
    let plan =
        plan_reservation(&buckets, channel, account.overflow, pages, now).map_err(|short| {
            LedgerError::Insufficient {
                needed: short.needed,
                available: short.available,
            }
        })?;
    let id = row_id();
    sqlx::query(
        r#"INSERT INTO "OcrReservation" (id, "accountId", "userId", "jobId", channel, pages, "pagesCommitted", "pagesReleased",
             split, status, "expiresAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, 0, 0, $7, 'OPEN', $8, $9, $9)"#,
    )
    .bind(&id)
    .bind(&account.id)
    .bind(user_id)
    .bind(job_id)
    .bind(channel.as_str())
    .bind(int(pages)?)
    .bind(serde_json::to_value(&plan).map_err(|_| LedgerError::Invalid("unencodable split"))?)
    .bind(expires_at)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    for allocation in &plan {
        let key = keys::reserve(&id, &allocation.bucket_id);
        let mut entry = NewEntry::new(
            &allocation.bucket_id,
            EntryType::Reserve,
            allocation.pages,
            &key,
        );
        entry.reservation = Some(&id);
        entry.job = Some(job_id);
        append(conn, &account, entry, now).await?;
    }
    Ok(Applied::Applied(ReservationRow {
        id,
        account_id: account.id,
        user_id: user_id.to_owned(),
        job_id: job_id.to_owned(),
        channel,
        pages,
        committed: 0,
        released: 0,
        split: plan,
        open: true,
        expires_at,
    }))
}

pub async fn reserve(
    pool: &PgPool,
    user_id: &str,
    job_id: &str,
    channel: Channel,
    pages: i64,
    expires_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Applied<ReservationRow>> {
    let mut tx = pool.begin().await?;
    let result = reserve_tx(&mut tx, user_id, job_id, channel, pages, expires_at, now).await?;
    tx.commit().await?;
    Ok(result)
}

/// Locks the account that owns a reservation, then the reservation.
async fn lock_reservation(
    conn: &mut PgConnection,
    reservation_id: &str,
    now: NaiveDateTime,
) -> Result<(Account, ReservationRow)> {
    let user_id: String =
        sqlx::query_scalar(r#"SELECT "userId" FROM "OcrReservation" WHERE id = $1"#)
            .bind(reservation_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(LedgerError::NotFound)?;
    let account = lock_account(conn, &user_id, now).await?;
    let row = sqlx::query(&format!(
        r#"SELECT {RESERVATION_COLUMNS} FROM "OcrReservation" WHERE id = $1 FOR UPDATE"#
    ))
    .bind(reservation_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok((account, reservation_row(&row)?))
}

/// Open pages of a reservation per bucket (RESERVE − COMMIT − RELEASE).
async fn open_by_bucket(
    conn: &mut PgConnection,
    reservation_id: &str,
) -> Result<HashMap<String, i64>> {
    let rows = sqlx::query(
        r#"SELECT "bucketId",
                  COALESCE(SUM(CASE type WHEN 'RESERVE' THEN pages WHEN 'COMMIT' THEN -pages WHEN 'RELEASE' THEN -pages ELSE 0 END), 0)::bigint AS open
           FROM "OcrLedgerEntry" WHERE "reservationId" = $1 GROUP BY "bucketId""#,
    )
    .bind(reservation_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get("bucketId"), row.get::<i64, _>("open")))
        .collect())
}

/// Commits or releases one page of a reservation (`settle:{reservation}:{page}`):
/// a retry of the same settlement is a replay; the other settlement of a
/// settled page is refused.
async fn settle_tx(
    conn: &mut PgConnection,
    reservation_id: &str,
    page_no: i64,
    kind: EntryType,
    reason: Option<&str>,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let (account, reservation) = lock_reservation(conn, reservation_id, now).await?;
    let key = keys::settle(reservation_id, page_no);
    if let Some((id, settled, _)) = entry_by_key(conn, &key).await? {
        return if settled == kind {
            Ok(Applied::Replayed(id))
        } else {
            Err(LedgerError::AlreadySettled(settled))
        };
    }
    if !reservation.open {
        return Err(LedgerError::ReservationClosed);
    }
    if page_no < 1 || page_no > reservation.pages {
        return Err(LedgerError::PageOutOfRange(page_no));
    }
    let open = open_by_bucket(conn, reservation_id).await?;
    let split: Vec<String> = reservation
        .split
        .iter()
        .map(|allocation| allocation.bucket_id.clone())
        .collect();
    let lookup = |bucket: &str| open.get(bucket).copied().unwrap_or(0);
    let bucket = match kind {
        EntryType::Commit => commit_bucket(&split, &lookup),
        _ => release_bucket(&split, &lookup),
    }
    .cloned()
    .ok_or(LedgerError::Invalid("no open page left in the reservation"))?;
    let mut entry = NewEntry::new(&bucket, kind, 1, &key);
    entry.reservation = Some(reservation_id);
    entry.job = Some(&reservation.job_id);
    entry.page_no = Some(page_no);
    entry.reason = reason;
    let id = append(conn, &account, entry, now).await?;
    let column = if kind == EntryType::Commit {
        r#""pagesCommitted""#
    } else {
        r#""pagesReleased""#
    };
    sqlx::query(&format!(
        r#"UPDATE "OcrReservation" SET {column} = {column} + 1, "updatedAt" = $2 WHERE id = $1"#
    ))
    .bind(reservation_id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    if kind == EntryType::Release {
        expire_returned(conn, &account, &bucket, 1, &id, now).await?;
    }
    Ok(Applied::Applied(id))
}

/// A page succeeded: one reserved page becomes used. Returns the COMMIT entry.
pub async fn commit_page_tx(
    conn: &mut PgConnection,
    reservation_id: &str,
    page_no: i64,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    settle_tx(conn, reservation_id, page_no, EntryType::Commit, None, now).await
}

/// A page was blank, a duplicate, failed or canceled: its page goes back.
pub async fn release_page_tx(
    conn: &mut PgConnection,
    reservation_id: &str,
    page_no: i64,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    settle_tx(
        conn,
        reservation_id,
        page_no,
        EntryType::Release,
        Some(reason),
        now,
    )
    .await
}

pub async fn commit_page(
    pool: &PgPool,
    reservation_id: &str,
    page_no: i64,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let mut tx = pool.begin().await?;
    let result = commit_page_tx(&mut tx, reservation_id, page_no, now).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn release_page(
    pool: &PgPool,
    reservation_id: &str,
    page_no: i64,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let mut tx = pool.begin().await?;
    let result = release_page_tx(&mut tx, reservation_id, page_no, reason, now).await?;
    tx.commit().await?;
    Ok(result)
}

/// Releases every open page of a reservation and closes it (job finished,
/// canceled or stuck). Idempotent; returns the pages released now.
pub async fn release_rest_tx(
    conn: &mut PgConnection,
    reservation_id: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<i64> {
    let (account, reservation) = lock_reservation(conn, reservation_id, now).await?;
    if !reservation.open {
        return Ok(0);
    }
    let open = open_by_bucket(conn, reservation_id).await?;
    let mut released = 0;
    for allocation in &reservation.split {
        let pages = open.get(&allocation.bucket_id).copied().unwrap_or(0);
        if pages > 0 {
            let key = keys::release_rest(reservation_id, &allocation.bucket_id);
            let mut entry = NewEntry::new(&allocation.bucket_id, EntryType::Release, pages, &key);
            entry.reservation = Some(reservation_id);
            entry.job = Some(&reservation.job_id);
            entry.reason = Some(reason);
            let id = append(conn, &account, entry, now).await?;
            expire_returned(conn, &account, &allocation.bucket_id, pages, &id, now).await?;
            released += pages;
        }
    }
    sqlx::query(
        r#"UPDATE "OcrReservation" SET "pagesReleased" = "pagesReleased" + $2, status = 'CLOSED', "closedAt" = $3, "updatedAt" = $3
           WHERE id = $1"#,
    )
    .bind(reservation_id)
    .bind(int(released)?)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(released)
}

pub async fn release_rest(
    pool: &PgPool,
    reservation_id: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<i64> {
    let mut tx = pool.begin().await?;
    let released = release_rest_tx(&mut tx, reservation_id, reason, now).await?;
    tx.commit().await?;
    Ok(released)
}

/// Reverses one COMMIT exactly: its page returns to the bucket it was charged
/// to (and expires at once if that bucket has expired). Idempotent per commit.
pub async fn refund(
    pool: &PgPool,
    commit_entry_id: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let mut tx = pool.begin().await?;
    let applied = refund_tx(&mut tx, commit_entry_id, reason, now).await?;
    tx.commit().await?;
    Ok(applied)
}

/// [`refund`] in the caller's transaction (a failed job refunds its commits
/// in the same transaction that fails it, `crate::lifecycle::fail`).
pub async fn refund_tx(
    conn: &mut PgConnection,
    commit_entry_id: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<Applied<String>> {
    let tx = conn;
    let row = sqlx::query(r#"SELECT "userId", type, "bucketId", pages, "reservationId", "jobId", "pageNo" FROM "OcrLedgerEntry" WHERE id = $1"#)
        .bind(commit_entry_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(LedgerError::NotFound)?;
    if row.get::<String, _>("type") != EntryType::Commit.as_str() {
        return Err(LedgerError::Invalid("only a commit can be refunded"));
    }
    let user_id: String = row.get("userId");
    let account = lock_account(&mut *tx, &user_id, now).await?;
    let key = keys::refund(commit_entry_id);
    if let Some((id, _, _)) = entry_by_key(&mut *tx, &key).await? {
        return Ok(Applied::Replayed(id));
    }
    let bucket: String = row.get("bucketId");
    let pages = i64::from(row.get::<i32, _>("pages"));
    let reservation: Option<String> = row.get("reservationId");
    let job: Option<String> = row.get("jobId");
    let mut entry = NewEntry::new(&bucket, EntryType::Refund, pages, &key);
    entry.reservation = reservation.as_deref();
    entry.job = job.as_deref();
    entry.page_no = row.get::<Option<i32>, _>("pageNo").map(i64::from);
    entry.reverses = Some(commit_entry_id);
    entry.reason = Some(reason);
    let id = append(&mut *tx, &account, entry, now).await?;
    expire_returned(&mut *tx, &account, &bucket, pages, &id, now).await?;
    Ok(Applied::Applied(id))
}

/// The expiry sweeper: every bucket whose time has come loses its available
/// pages (EXPIRE). Pages it still holds for a job may be committed; if they
/// are released instead they expire then. Returns the buckets expired.
pub async fn expire_due(pool: &PgPool, now: NaiveDateTime, limit: i64) -> Result<usize> {
    let due: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT id, "userId" FROM "OcrPageBucket" WHERE "expiresAt" <= $1 AND "expiredAt" IS NULL ORDER BY "expiresAt" LIMIT $2"#,
    )
    .bind(now)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    expire_buckets(pool, due, now).await
}

/// [`expire_due`] for one person's buckets.
pub async fn expire_due_for_user(
    pool: &PgPool,
    user_id: &str,
    now: NaiveDateTime,
) -> Result<usize> {
    let due: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT id, "userId" FROM "OcrPageBucket" WHERE "userId" = $1 AND "expiresAt" <= $2 AND "expiredAt" IS NULL ORDER BY "expiresAt""#,
    )
    .bind(user_id)
    .bind(now)
    .fetch_all(pool)
    .await?;
    expire_buckets(pool, due, now).await
}

async fn expire_buckets(
    pool: &PgPool,
    due: Vec<(String, String)>,
    now: NaiveDateTime,
) -> Result<usize> {
    let mut expired = 0;
    for (bucket, user_id) in due {
        let mut tx = pool.begin().await?;
        let account = lock_account(&mut tx, &user_id, now).await?;
        let buckets = locked_buckets(&mut tx, &account.id).await?;
        let Some(view) = buckets.iter().find(|b| b.id == bucket && !b.expired) else {
            continue;
        };
        if view.available() > 0 {
            let key = keys::expire_bucket(&bucket);
            append(
                &mut tx,
                &account,
                NewEntry::new(&bucket, EntryType::Expire, -view.available(), &key),
                now,
            )
            .await?;
        }
        sqlx::query(
            r#"UPDATE "OcrPageBucket" SET "expiredAt" = $2, "updatedAt" = $2 WHERE id = $1"#,
        )
        .bind(&bucket)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        expired += 1;
    }
    Ok(expired)
}

/// The stuck-reservation sweeper (architecture §15.3): releases open
/// reservations whose job is already terminal or gone.
///
/// A reservation past its TTL whose job is still unfinished is left to the
/// stuck-job sweeper (`crate::sweepers::fail_stuck_jobs`), which fails the
/// job and releases it in the same transaction. Released here, the job would
/// keep running on a closed reservation: every page it read afterwards could
/// be neither charged nor released.
pub async fn release_stuck(pool: &PgPool, now: NaiveDateTime, limit: i64) -> Result<usize> {
    let stuck: Vec<String> = sqlx::query_scalar(
        r#"SELECT r.id FROM "OcrReservation" r LEFT JOIN "OcrJob" j ON j.id = r."jobId"
           WHERE r.status = 'OPEN'
             AND (j.id IS NULL OR j.status IN ('completed','partially_completed','failed','canceled'))
           ORDER BY r."expiresAt" LIMIT $1"#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    for id in &stuck {
        release_rest(pool, id, "stuck", now).await?;
    }
    Ok(stuck.len())
}

/// Architecture §3.4 invariant 4 for one person: every `TOPUP` and
/// `TOPUP_BONUS` entry belongs to a top-up bucket whose `OcrTopUp` (its
/// `sourceRef`) is this person's and was confirmed (`paid`, or later
/// refunded, disputed or charged back; never `pending` or `failed`). The
/// nightly reconciliation runs it beside [`reconcile`]; ledger tests that
/// credit top-up buckets without a purchase call only [`reconcile`].
pub async fn unconfirmed_top_up_entries(pool: &PgPool, user_id: &str) -> Result<Vec<String>> {
    let rows = sqlx::query(
        r#"SELECT e.id, e.type, b."sourceRef", t.status
           FROM "OcrLedgerEntry" e JOIN "OcrPageBucket" b ON b.id = e."bucketId"
           LEFT JOIN "OcrTopUp" t ON t.id = b."sourceRef" AND t."userId" = e."userId"
           WHERE e."userId" = $1 AND e.type IN ('TOPUP','TOPUP_BONUS')
             AND (b.source NOT IN ('topup','topup_bonus') OR t.id IS NULL OR t.status IN ('pending','failed'))
           ORDER BY e."createdAt", e.id"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let status: Option<String> = row.get("status");
            format!(
                "{} entry {} has no confirmed top-up {} ({})",
                row.get::<String, _>("type"),
                row.get::<String, _>("id"),
                row.get::<String, _>("sourceRef"),
                status.as_deref().unwrap_or("missing")
            )
        })
        .collect())
}

/// Every broken invariant for one person (module documentation, 1–6), from
/// the database: the nightly reconciliation and the tests use it.
pub async fn reconcile(pool: &PgPool, user_id: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let rows = sqlx::query(
        r#"SELECT b.id, b.source, b."pagesTotal", b."pagesUsed", b."pagesReserved", b."pagesReversed", b."expiredAt", a.restricted,
                  COALESCE(SUM(CASE WHEN e.type = 'REVERSAL' THEN -e.pages ELSE 0 END), 0)::bigint AS reversed,
                  COALESCE(SUM(CASE WHEN e.type IN ('GRANT','TOPUP','TOPUP_BONUS','ADJUST','EXPIRE','REVERSAL') THEN e.pages ELSE 0 END), 0)::bigint AS total,
                  COALESCE(SUM(CASE e.type WHEN 'COMMIT' THEN e.pages WHEN 'REFUND' THEN -e.pages ELSE 0 END), 0)::bigint AS used,
                  COALESCE(SUM(CASE e.type WHEN 'RESERVE' THEN e.pages WHEN 'COMMIT' THEN -e.pages WHEN 'RELEASE' THEN -e.pages ELSE 0 END), 0)::bigint AS reserved
           FROM "OcrPageBucket" b JOIN "OcrPageAccount" a ON a.id = b."accountId"
           LEFT JOIN "OcrLedgerEntry" e ON e."bucketId" = b.id
           WHERE b."userId" = $1 GROUP BY b.id, a.restricted"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    for row in &rows {
        let id: String = row.get("id");
        let counters = (
            i64::from(row.get::<i32, _>("pagesTotal")),
            i64::from(row.get::<i32, _>("pagesUsed")),
            i64::from(row.get::<i32, _>("pagesReserved")),
        );
        let ledger = (
            row.get::<i64, _>("total"),
            row.get::<i64, _>("used"),
            row.get::<i64, _>("reserved"),
        );
        if counters != ledger {
            out.push(format!(
                "bucket {id}: counters {counters:?} != ledger {ledger:?}"
            ));
        }
        let (total, used, reserved) = counters;
        let reversible =
            Source::parse(&row.get::<String, _>("source")).is_some_and(Source::reversible);
        let reversed = i64::from(row.get::<i32, _>("pagesReversed"));
        if reversed != row.get::<i64, _>("reversed") {
            out.push(format!(
                "bucket {id}: {reversed} pages reversed, the ledger says {}",
                row.get::<i64, _>("reversed")
            ));
        }
        if used < 0
            || reserved < 0
            || total < 0
            || used + reserved > total + reversed
            || (reversed > 0 && !reversible)
        {
            out.push(format!(
                "bucket {id}: used {used} reserved {reserved} total {total}"
            ));
        }
        if reversible && used + reserved > total && !row.get::<bool, _>("restricted") {
            out.push(format!(
                "bucket {id}: a deficit of {} on an unrestricted account",
                used + reserved - total
            ));
        }
        // An expired bucket has nothing left; one a reversal over-spent may
        // still owe its deficit (checked above).
        if row.get::<Option<NaiveDateTime>, _>("expiredAt").is_some()
            && (total - used - reserved > 0 || (total - used - reserved < 0 && !reversible))
        {
            out.push(format!(
                "bucket {id}: expired with {} available",
                total - used - reserved
            ));
        }
    }
    let rows = sqlx::query(
        r#"SELECT r.id, r.pages, r."pagesCommitted", r."pagesReleased", r.status,
                  COALESCE(SUM(CASE WHEN e.type = 'RESERVE' THEN e.pages ELSE 0 END), 0)::bigint AS reserved,
                  COALESCE(SUM(CASE WHEN e.type = 'COMMIT' THEN e.pages ELSE 0 END), 0)::bigint AS committed,
                  COALESCE(SUM(CASE WHEN e.type = 'RELEASE' THEN e.pages ELSE 0 END), 0)::bigint AS released
           FROM "OcrReservation" r LEFT JOIN "OcrLedgerEntry" e ON e."reservationId" = r.id
           WHERE r."userId" = $1 GROUP BY r.id"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    for row in &rows {
        let id: String = row.get("id");
        let pages = i64::from(row.get::<i32, _>("pages"));
        let committed = i64::from(row.get::<i32, _>("pagesCommitted"));
        let released = i64::from(row.get::<i32, _>("pagesReleased"));
        if (pages, committed, released)
            != (
                row.get::<i64, _>("reserved"),
                row.get::<i64, _>("committed"),
                row.get::<i64, _>("released"),
            )
        {
            out.push(format!(
                "reservation {id}: counters disagree with the ledger"
            ));
        }
        if committed + released > pages {
            out.push(format!("reservation {id}: settled more than it held"));
        }
        if row.get::<String, _>("status") == "CLOSED" && committed + released != pages {
            out.push(format!(
                "reservation {id}: closed with {} open pages",
                pages - committed - released
            ));
        }
    }
    let twice: Vec<String> = sqlx::query_scalar(
        r#"SELECT "reservationId" || ':' || "pageNo" FROM "OcrLedgerEntry"
           WHERE "userId" = $1 AND type IN ('COMMIT','RELEASE') AND "pageNo" IS NOT NULL
           GROUP BY "reservationId", "pageNo" HAVING COUNT(*) > 1"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    out.extend(
        twice
            .into_iter()
            .map(|page| format!("page {page} settled more than once")),
    );
    let bad_refunds: Vec<String> = sqlx::query_scalar(
        r#"SELECT f.id FROM "OcrLedgerEntry" f LEFT JOIN "OcrLedgerEntry" c ON c.id = f."reversesId"
           WHERE f."userId" = $1 AND f.type = 'REFUND'
             AND (c.id IS NULL OR c.type <> 'COMMIT' OR c."bucketId" <> f."bucketId" OR c.pages <> f.pages
                  OR (SELECT COUNT(*) FROM "OcrLedgerEntry" o WHERE o."reversesId" = c.id AND o.type = 'REFUND') > 1)"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    out.extend(
        bad_refunds
            .into_iter()
            .map(|id| format!("refund {id} does not mirror exactly one commit")),
    );
    Ok(out)
}

#[cfg(test)]
mod sec57_tests {
    use super::*;

    /// QF-4617 (WF-190): plus tags and Gmail dots name one mailbox.
    #[test]
    fn plus_tags_and_gmail_dots_are_one_mailbox() {
        let one = email_hash("ab@gmail.com");
        for variant in ["a.b@gmail.com", "AB+1@gmail.com", " a.b+ocr@googlemail.com ", "a.b.+x@GMAIL.COM"] {
            assert_eq!(email_hash(variant), one, "{variant}");
        }
        assert_eq!(email_hash("x+promo@outlook.com"), email_hash("x@outlook.com"));
        assert_ne!(email_hash("x.y@outlook.com"), email_hash("xy@outlook.com"), "dots matter outside Gmail");
        assert_ne!(email_hash("ab@gmail.com"), email_hash("ab@example.com"));
    }
}
