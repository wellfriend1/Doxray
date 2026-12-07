//! One free grant per real person (architecture §16), on a signed-in visit.
//!
//! | Signal | Source | Rule |
//! |---|---|---|
//! | Verified e-mail | the session | no grant without one; one grant per address (`emailHash`) |
//! | Disposable domain | the owner's list (`WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE`) | no grant for an address at a listed domain or a subdomain of one; no list, no check |
//! | Google account | the person's Google sign-in account, read only (§2.3's identity seam) | one grant per Google subject (`googleSubHash`) |
//! | Phone number | none yet: sign-in has no verified phone | one grant per verified number (`phoneHash`) once a source exists |
//! | Device fingerprint | not built | needs a browser signal and a privacy decision (owner) |
//!
//! Every signal is stored as a SHA-256 hash and is unique in `OcrFreeGrant`,
//! which outlives the account, so deleting and re-creating an account with
//! the same address or Google account grants nothing again. A Google account
//! linked after the grant is recorded on the next request.
//!
//! The Google subject is the one read OCR makes outside its own tables: the
//! identity provider's account row (`account`, `providerId = 'google'`),
//! never written (`tests/isolation.rs` allows exactly this read). It is part
//! of the visit's one statement, evaluated only while the grant has no
//! Google account recorded, so a granted person costs one statement per
//! request whether or not they have a Google account.

use chrono::NaiveDateTime;
use sqlx::PgPool;

use crate::config::OcrConfig;
use crate::ledger::LedgerError;
use crate::ledger::db::{self as ledger, GrantSignals};

/// What a visit did about the free grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visit {
    /// Pages granted now.
    Granted,
    /// This account already has its grant.
    AlreadyGranted,
    /// No grant: the address is unverified, at a disposable domain, or an
    /// identity signal already holds a grant.
    Refused,
}

/// The free grant on a signed-in visit: grants once per person, or records
/// a Google account linked since the grant.
pub async fn on_visit(
    pool: &PgPool,
    config: &OcrConfig,
    user_id: &str,
    email: &str,
    email_verified: bool,
    now: NaiveDateTime,
) -> Result<Visit, LedgerError> {
    if !email_verified || email.trim().is_empty() {
        return Ok(Visit::Refused);
    }
    // Every common case is one statement: granted with the Google account
    // recorded; granted without one, where the same statement reads the
    // person's Google sign-in account (only then: it is the one signal a
    // grant can still gain), so a Google account linked since the grant is
    // seen on the very next request; or refused for this address within the
    // last [`REFUSAL_RECHECK_MINUTES`] (a refused person's every request
    // would otherwise rerun the whole check, four queries).
    let address = ledger::email_hash(email);
    // The refusal's time is set and compared on the database's clock, so
    // API servers whose clocks disagree reuse it for the same 15 minutes.
    let (existing, refused, google): (Option<bool>, bool, Option<String>) = sqlx::query_as(&format!(
        r#"WITH grant_row AS (SELECT "googleSubHash" IS NOT NULL AS google FROM "OcrFreeGrant" WHERE "userId" = $1)
           SELECT (SELECT google FROM grant_row),
                  EXISTS (SELECT 1 FROM "OcrPageAccount" WHERE "userId" = $1
                          AND "freeGrantRefusedFor" = $2 AND "freeGrantRefusedAt" > {} - make_interval(mins => $3)),
                  CASE WHEN (SELECT google FROM grant_row) IS NOT TRUE THEN
                    (SELECT "accountId" FROM "account" WHERE "userId" = $1 AND "providerId" = 'google'
                     ORDER BY "createdAt", id LIMIT 1)
                  END"#,
        crate::queue::DB_NOW
    ))
    .bind(user_id)
    .bind(&address)
    .bind(REFUSAL_RECHECK_MINUTES as i32)
    .fetch_one(pool)
    .await?;
    if existing == Some(true) {
        return Ok(Visit::AlreadyGranted);
    }
    if existing.is_none() && refused {
        return Ok(Visit::Refused);
    }
    let signals = GrantSignals {
        google_subject: google,
        phone: None,
    };
    if existing.is_some() {
        // Granted without a Google account: a write only once one is linked.
        if signals.google_subject.is_some() {
            ledger::record_grant_signals(pool, user_id, &signals).await?;
        }
        return Ok(Visit::AlreadyGranted);
    }
    if config
        .disposable_domains
        .as_ref()
        .is_some_and(|list| list.blocks(email))
    {
        tracing::info!(target: "ocr_free_grant", "no free grant: disposable e-mail domain");
        remember_refusal(pool, user_id, &address, now).await?;
        return Ok(Visit::Refused);
    }
    if ledger::grant_free_with(pool, user_id, email, true, &signals, now).await? {
        return Ok(Visit::Granted);
    }
    // A concurrent request of this person's may have granted it meanwhile.
    let mine: Option<bool> =
        sqlx::query_scalar(r#"SELECT true FROM "OcrFreeGrant" WHERE "userId" = $1"#)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    if mine.is_some() {
        return Ok(Visit::AlreadyGranted);
    }
    tracing::info!(target: "ocr_free_grant", "no free grant: the e-mail, Google account or phone already holds one");
    remember_refusal(pool, user_id, &address, now).await?;
    Ok(Visit::Refused)
}

/// How long a refusal is reused for the same address before the check runs
/// again (a new address is checked at once; a changed disposable-domain list
/// counts after this long).
pub const REFUSAL_RECHECK_MINUTES: i64 = 15;

/// Remembers a refusal on the person's page account, for this address.
async fn remember_refusal(
    pool: &PgPool,
    user_id: &str,
    address: &str,
    now: NaiveDateTime,
) -> Result<(), LedgerError> {
    sqlx::query(&format!(
        r#"INSERT INTO "OcrPageAccount" (id, "userId", overflow, restricted, "freeGrantRefusedAt", "freeGrantRefusedFor", "createdAt", "updatedAt")
           VALUES ($1, $2, true, false, {}, $4, $3, $3)
           ON CONFLICT ("userId") DO UPDATE SET "freeGrantRefusedAt" = EXCLUDED."freeGrantRefusedAt",
             "freeGrantRefusedFor" = EXCLUDED."freeGrantRefusedFor""#,
        crate::queue::DB_NOW
    ))
    .bind(wf_foundation::ids::row_id())
    .bind(user_id)
    .bind(now)
    .bind(address)
    .execute(pool)
    .await?;
    Ok(())
}
