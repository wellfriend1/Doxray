//! Plan admission read on every authenticated request:
//! `readTimedPlanAccess` (`src/lib/timed-plan-grants.ts`) and the expiry
//! synchronisation `getCurrentUser` performs (`src/lib/subscriptions/lifecycle.ts`).
//!
//! These are ports of the existing rules, not new billing behaviour.

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::cache::Cache;
use crate::time::{add_days, commercial_period_end, iso};

pub const TIMED_PLAN_GRANT_PREFIX: &str = "timed_plan_";
pub const SUBSCRIPTION_GRACE_PERIOD_DAYS: i64 = 3;

/// QF-4105: the configured grace period (`owner.console.billingGrace`, the
/// billing settings), else [`SUBSCRIPTION_GRACE_PERIOD_DAYS`].
pub async fn grace_days(pool: &PgPool) -> i64 {
    sqlx::query_scalar::<_, Value>(r#"SELECT value FROM "BackendConfigSetting" WHERE key = 'owner.console.billingGrace'"#)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.get("graceDays").and_then(Value::as_i64))
        .filter(|days| (0..=30).contains(days))
        .unwrap_or(SUBSCRIPTION_GRACE_PERIOD_DAYS)
}
const EXPIRING_ORIGINS: [&str; 3] = ["dodo", "cashfree", "razorpay"];

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("The account no longer exists.")]
    MissingAccount,
    #[error("The timed plan grant requires reconciliation before access can be resolved.")]
    GrantReconciliation,
    #[error("The purchased plan requires reconciliation before access can be resolved.")]
    PurchaseReconciliation,
    #[error("Unsupported retained subscription interval.")]
    Interval,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub fn is_paid_customer_plan(value: Option<&str>) -> bool {
    matches!(value, Some("PLUS" | "PRO"))
}

/// `timedPlanCustomerLevel`.
pub fn timed_plan_customer_level(tier: &str) -> &'static str {
    match tier {
        "FREE" => "FREE",
        "D1" => "PLUS",
        _ => "PRO",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanAccess {
    pub customer_plan: String,
    pub developer_plan: String,
    /// The highest developer tier any current source grants: the purchased
    /// tier, an active timed admin grant, or the account's own tier
    /// (`developer_plan` keeps the grant-first precedence quotas use).
    /// Support priority (QF-2195) reads this one.
    pub highest_developer_plan: String,
    /// The custom plan attached to the user, or to the organisation they are
    /// the primary owner of (QF-2246). Its base tier is a plan source; its
    /// numbers replace the tier's limits wherever a limit is read.
    pub custom_plan: Option<crate::custom_plan::CustomPlanLimits>,
}

/// Where the effective developer tier comes from, highest first when two
/// sources grant the same tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanSource {
    CustomPlan,
    TimedGrant,
    Purchased,
    Account,
}

impl PlanSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CustomPlan => "custom_plan",
            Self::TimedGrant => "timed_grant",
            Self::Purchased => "purchased",
            Self::Account => "account",
        }
    }
}

/// The customer plan rank (`FREE` < `PLUS` < `PRO`).
fn customer_plan_rank(plan: &str) -> u8 {
    match plan {
        "PRO" => 2,
        "PLUS" => 1,
        _ => 0,
    }
}

/// Raises `access` by the custom plan source: its base tier (with that
/// tier's consumer level), only when it is higher, so a D3 account stays D3.
/// A Team seat is not a personal plan source (Team v2, QF-2287): its D3
/// allowance is a balance account of its organisation, spent only there
/// (`org_billing`).
pub fn apply_extra_sources(access: &mut PlanAccess) {
    let mut raise = |tier: &str| {
        if developer_plan_rank(tier) > developer_plan_rank(&access.developer_plan) {
            access.developer_plan = tier.to_owned();
        }
        if developer_plan_rank(tier) > developer_plan_rank(&access.highest_developer_plan) {
            access.highest_developer_plan = tier.to_owned();
        }
        let level = timed_plan_customer_level(tier);
        if customer_plan_rank(level) > customer_plan_rank(&access.customer_plan) {
            access.customer_plan = level.to_owned();
        }
    };
    if let Some(custom) = access.custom_plan.clone() {
        raise(&custom.base_tier);
    }
}

impl PlanAccess {
    /// Where the effective developer tier comes from.
    pub fn source(&self) -> PlanSource {
        let tier = developer_plan_rank(&self.developer_plan);
        if self
            .custom_plan
            .as_ref()
            .is_some_and(|plan| developer_plan_rank(&plan.base_tier) == tier)
        {
            PlanSource::CustomPlan
        } else {
            PlanSource::Account
        }
    }
}

/// The order of the developer tiers; an unknown value ranks as `FREE`.
pub fn developer_plan_rank(plan: &str) -> u8 {
    match plan.to_ascii_uppercase().as_str() {
        "D1" => 1,
        "D2" => 2,
        "D3" => 3,
        _ => 0,
    }
}

/// The highest of the given developer tiers (upper-cased), `FREE` for none.
pub fn highest_developer_plan<'a>(plans: impl IntoIterator<Item = &'a str>) -> String {
    plans
        .into_iter()
        .map(str::to_ascii_uppercase)
        .filter(|plan| developer_plan_rank(plan) > 0)
        .max_by_key(|plan| developer_plan_rank(plan))
        .unwrap_or_else(|| "FREE".to_owned())
}

#[derive(Debug, Clone)]
struct BaseAccess {
    plan: String,
    developer_plan: Option<String>,
    developer_tier: String,
    plan_expires_at: Option<NaiveDateTime>,
    subscription_plan: Option<String>,
    subscription_origin: Option<String>,
}

/// `shouldExpirePaidDeveloperTier`.
fn should_expire_paid_developer_tier(
    origin: Option<&str>,
    developer_tier: &str,
    latest_paid_developer_order_at: Option<NaiveDateTime>,
    latest_manual_override_at: Option<NaiveDateTime>,
) -> bool {
    let tier = developer_tier.to_uppercase();
    let Some(paid_at) = latest_paid_developer_order_at else {
        return false;
    };
    if !origin.is_some_and(|origin| EXPIRING_ORIGINS.contains(&origin))
        || !matches!(tier.as_str(), "D1" | "D2" | "D3")
    {
        return false;
    }
    latest_manual_override_at.is_none_or(|manual| manual <= paid_at)
}

/// `paidDeveloperTierExpiresWithCurrentPeriod`.
pub async fn paid_developer_tier_expires_with_current_period(
    db: &mut sqlx::PgConnection,
    user_id: &str,
    origin: Option<&str>,
    developer_plan: Option<&str>,
    developer_tier: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let tier = developer_plan
        .or(developer_tier)
        .unwrap_or("FREE")
        .to_uppercase();
    if !origin.is_some_and(|origin| EXPIRING_ORIGINS.contains(&origin))
        || !matches!(tier.as_str(), "D1" | "D2" | "D3")
    {
        return Ok(false);
    }
    let order = sqlx::query(
        r#"SELECT o."paidAt", o."createdAt" FROM "PaymentOrder" o
           WHERE o."userId" = $1 AND o.status = 'paid'
             AND EXISTS (SELECT 1 FROM "PaymentOrderItem" i WHERE i."orderId" = o.id AND i."itemType" = 'developer_tier')
           ORDER BY o."paidAt" DESC, o."createdAt" DESC LIMIT 1"#,
    )
    .bind(user_id)
    .fetch_optional(&mut *db)
    .await?;
    let manual = sqlx::query(
        r#"SELECT "createdAt" FROM "UserSubscriptionHistory"
           WHERE "userId" = $1 AND reason LIKE 'manual\_developer\_override:%'
           ORDER BY "createdAt" DESC LIMIT 1"#,
    )
    .bind(user_id)
    .fetch_optional(&mut *db)
    .await?;
    let paid_at = order.map(|row| {
        row.get::<Option<NaiveDateTime>, _>("paidAt")
            .unwrap_or_else(|| row.get::<NaiveDateTime, _>("createdAt"))
    });
    let manual_at = manual.map(|row| row.get::<NaiveDateTime, _>("createdAt"));
    Ok(should_expire_paid_developer_tier(
        origin, &tier, paid_at, manual_at,
    ))
}

fn is_uuid_v4_family(value: &str) -> bool {
    // zod v4 `uuid()`: versions 1-8, RFC 9562 variant, or the nil/max values.
    if value == "00000000-0000-0000-0000-000000000000"
        || value.eq_ignore_ascii_case("ffffffff-ffff-ffff-ffff-ffffffffffff")
    {
        return true;
    }
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 5
        || [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .any(|(len, part)| part.len() != *len)
    {
        return false;
    }
    if !parts
        .iter()
        .all(|part| part.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return false;
    }
    matches!(parts[2].as_bytes()[0], b'1'..=b'8')
        && matches!(
            parts[3].as_bytes()[0].to_ascii_lowercase(),
            b'8' | b'9' | b'a' | b'b'
        )
}

/// `TimedPlanGrantId` (`timed_plan_` and a lower-case UUID).
pub fn is_timed_plan_grant_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix(TIMED_PLAN_GRANT_PREFIX) else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(len, part)| part.len() == *len)
        && parts
            .iter()
            .all(|part| part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// zod `z.string().datetime()` (UTC `Z`, optional fraction, no offset).
fn is_zod_datetime(value: &str) -> bool {
    let Some(body) = value.strip_suffix('Z') else {
        return false;
    };
    let (main, fraction) = match body.split_once('.') {
        Some((main, fraction)) => (main, Some(fraction)),
        None => (body, None),
    };
    if fraction.is_some_and(|f| f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    NaiveDateTime::parse_from_str(main, "%Y-%m-%dT%H:%M:%S").is_ok()
}

/// The `UserPlanOverride` columns a timed plan grant proof binds.
#[derive(Debug, Clone)]
pub struct GrantRow {
    pub id: String,
    pub user_id: String,
    pub plan: String,
    pub created_by_id: Option<String>,
    pub reason: String,
    pub starts_at: NaiveDateTime,
    pub ends_at: Option<NaiveDateTime>,
}

const PROOF_KEYS: [&str; 8] = [
    "schema",
    "overrideId",
    "requestId",
    "userId",
    "createdById",
    "tier",
    "startsAt",
    "endsAt",
];

/// `readTimedPlanGrantProof(tx, row)`: the row's `UserSubscriptionHistory`
/// proof, validated (`validateTimedPlanGrantProof`) and returned as
/// `TimedPlanGrantProof.parse` returns it (schema key order). The one proof
/// reader of admission and of the Customer 360 grant revocation.
pub async fn read_timed_plan_grant_proof(
    conn: &mut sqlx::PgConnection,
    row: &GrantRow,
) -> Result<Value, PlanError> {
    let history = sqlx::query(
        r#"SELECT "userId", "adminId", "toPlan", reason, metadata FROM "UserSubscriptionHistory" WHERE id = $1"#,
    )
    .bind(&row.id)
    .fetch_optional(&mut *conn)
    .await?
    .map(|h| {
        (
            h.get("userId"),
            h.get("adminId"),
            h.get("toPlan"),
            h.get("reason"),
            h.get("metadata"),
        )
    });
    let metadata: Option<Value> = history.as_ref().and_then(|h: &GrantHistory| h.4.clone());
    validate_grant_proof(row, history)?;
    let proof = metadata.unwrap_or_default();
    let mut ordered = serde_json::Map::new();
    for key in PROOF_KEYS {
        ordered.insert(key.to_owned(), proof[key].clone());
    }
    Ok(Value::Object(ordered))
}

/// `validateTimedPlanGrantProof`; returns the proved tier.
type GrantHistory = (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<Value>,
);

fn validate_grant_proof(
    row: &GrantRow,
    history: Option<GrantHistory>,
) -> Result<String, PlanError> {
    let fail = || PlanError::GrantReconciliation;
    let (history_user, history_admin, to_plan, history_reason, metadata) =
        history.ok_or_else(fail)?;
    let proof = metadata
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(fail)?;
    if proof.len() != PROOF_KEYS.len() || !PROOF_KEYS.iter().all(|key| proof.contains_key(*key)) {
        return Err(fail());
    }
    let text = |key: &str| proof.get(key).and_then(Value::as_str).ok_or_else(fail);
    let (schema, override_id, request_id, user_id, created_by_id, tier, starts_at, ends_at) = (
        text("schema")?,
        text("overrideId")?,
        text("requestId")?,
        text("userId")?,
        text("createdById")?,
        text("tier")?,
        text("startsAt")?,
        text("endsAt")?,
    );
    let valid_shape = schema == "timed-plan-grant/v1"
        && is_timed_plan_grant_id(override_id)
        && is_uuid_v4_family(request_id)
        && !user_id.is_empty()
        && !created_by_id.is_empty()
        && matches!(tier, "FREE" | "D1" | "D2" | "D3")
        && is_zod_datetime(starts_at)
        && is_zod_datetime(ends_at);
    let binds = override_id == row.id
        && user_id == row.user_id
        && Some(created_by_id) == row.created_by_id.as_deref()
        && history_user == row.user_id
        && history_admin.as_deref() == row.created_by_id.as_deref()
        && to_plan == tier
        && history_reason.as_deref() == Some(format!("timed_plan_grant: {}", row.reason).as_str())
        && row.plan == timed_plan_customer_level(tier)
        && starts_at == iso(row.starts_at)
        && row.ends_at.map(iso).as_deref() == Some(ends_at)
        && row.id == format!("{TIMED_PLAN_GRANT_PREFIX}{request_id}");
    if valid_shape && binds {
        Ok(tier.to_owned())
    } else {
        Err(fail())
    }
}

/// `commercialInterval(snapshot)` as months.
fn commercial_interval_months(snapshot: Option<&Value>) -> Result<u32, PlanError> {
    let value = snapshot
        .and_then(Value::as_object)
        .and_then(|object| object.get("billingInterval"));
    match value {
        None => Ok(1),
        Some(Value::String(text)) if text == "month" => Ok(1),
        Some(Value::String(text)) if text == "year" => Ok(12),
        Some(_) => Err(PlanError::Interval),
    }
}

/// `readTimedPlanAccess(prisma, userId, at)`.
pub async fn read_timed_plan_access(
    pool: &PgPool,
    user_id: &str,
    at: NaiveDateTime,
) -> Result<PlanAccess, PlanError> {
    let mut conn = pool.acquire().await?;
    read_timed_plan_access_tx(&mut conn, user_id, at).await
}

/// `readTimedPlanAccess(tx, userId, at)`: the same reads on the caller's
/// connection, so an admission inside a transaction sees its snapshot.
pub async fn read_timed_plan_access_tx(
    conn: &mut sqlx::PgConnection,
    user_id: &str,
    at: NaiveDateTime,
) -> Result<PlanAccess, PlanError> {
    let base = sqlx::query(
        r#"SELECT plan::text AS plan, "developerPlan", "developerTier", "planExpiresAt",
                  "subscriptionPlan"::text AS "subscriptionPlan", "subscriptionOrigin"
           FROM "User" WHERE id = $1"#,
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(PlanError::MissingAccount)?;
    let base = BaseAccess {
        plan: base.get("plan"),
        developer_plan: base.get("developerPlan"),
        developer_tier: base.get("developerTier"),
        plan_expires_at: base.get("planExpiresAt"),
        subscription_plan: base.get("subscriptionPlan"),
        subscription_origin: base.get("subscriptionOrigin"),
    };
    let grant_row = sqlx::query(
        r#"SELECT id, "userId", plan::text AS plan, "createdById", reason, "startsAt", "endsAt"
           FROM "UserPlanOverride"
           WHERE "userId" = $1 AND id LIKE 'timed\_plan\_%' AND active = true AND "revokedAt" IS NULL
             AND "startsAt" <= $2 AND "endsAt" > $2
           ORDER BY "startsAt" DESC, "createdAt" DESC, id DESC LIMIT 1"#,
    )
    .bind(user_id)
    .bind(at)
    .fetch_optional(&mut *conn)
    .await?;
    let grant_tier = match grant_row {
        None => None,
        Some(row) => {
            let row = GrantRow {
                id: row.get("id"),
                user_id: row.get("userId"),
                plan: row.get("plan"),
                created_by_id: row.get("createdById"),
                reason: row.get("reason"),
                starts_at: row.get("startsAt"),
                ends_at: row.get("endsAt"),
            };
            let history = sqlx::query(
                r#"SELECT "userId", "adminId", "toPlan", reason, metadata FROM "UserSubscriptionHistory" WHERE id = $1"#,
            )
            .bind(&row.id)
            .fetch_optional(&mut *conn)
            .await?
            .map(|h| (h.get("userId"), h.get("adminId"), h.get("toPlan"), h.get("reason"), h.get("metadata")));
            Some(validate_grant_proof(&row, history)?)
        }
    };
    let expired = base.plan_expires_at.is_some_and(|end| end <= at)
        && is_paid_customer_plan(
            base.subscription_plan
                .as_deref()
                .or(Some(base.plan.as_str())),
        );
    let underlying_customer = if expired {
        "FREE".to_owned()
    } else {
        base.plan.clone()
    };
    let underlying_developer = if expired
        && paid_developer_tier_expires_with_current_period(
            &mut *conn,
            user_id,
            base.subscription_origin.as_deref(),
            base.developer_plan.as_deref(),
            Some(base.developer_tier.as_str()),
        )
        .await?
    {
        "FREE".to_owned()
    } else {
        base.developer_plan
            .clone()
            .unwrap_or_else(|| base.developer_tier.clone())
    };
    let purchased = sqlx::query(
        r#"SELECT b.metadata, b."orderId", b."expiresAt", o.id AS "order_id", o."paidAt" AS "order_paid_at",
                  i.id AS "item_id", i."orderId" AS "item_order_id", i."itemType" AS "item_type",
                  i."entitlementPreview" AS "item_preview"
           FROM "BenefitGrantBucket" b
           JOIN "PaymentOrder" o ON o.id = b."orderId"
           LEFT JOIN "PaymentOrderItem" i ON i.id = b."orderItemId"
           WHERE b."userId" = $1 AND b."benefitType" = 'developer_tier' AND b.status = 'active'
             AND b."expiresAt" > $2 AND o.status = 'paid' AND o."paidAt" <= $2
             AND b.metadata #> '{schema}' = '"prefilled-plan-access/v1"'::jsonb
           ORDER BY b."createdAt" DESC, b.id DESC LIMIT 1"#,
    )
    .bind(user_id)
    .bind(at)
    .fetch_optional(&mut *conn)
    .await?;
    let mut purchased_tier = None;
    if let Some(row) = purchased {
        let fail = || PlanError::PurchaseReconciliation;
        let metadata: Value = row.get("metadata");
        let item_id: Option<String> = row.get("item_id");
        let preview: Option<Value> = row.get("item_preview");
        let preview_object = preview.as_ref().and_then(Value::as_object);
        let tier = match preview_object.and_then(|p| p.get("developerTier")) {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => "undefined".to_owned(),
        };
        let order_paid_at: Option<NaiveDateTime> = row.get("order_paid_at");
        let expires_at: Option<NaiveDateTime> = row.get("expiresAt");
        let item_order_id: Option<String> = row.get("item_order_id");
        let bucket_order_id: Option<String> = row.get("orderId");
        let item_type: Option<String> = row.get("item_type");
        let prefilled = preview_object
            .and_then(|p| p.get("prefilledPurchase"))
            .is_some_and(truthy);
        let meta = metadata.as_object();
        let valid = item_id.is_some()
            && item_order_id == bucket_order_id
            && item_type.as_deref() == Some("developer_tier")
            && prefilled
            && matches!(tier.as_str(), "D1" | "D2" | "D3")
            && meta
                .and_then(|m| m.get("developerTier"))
                .and_then(Value::as_str)
                == Some(tier.as_str())
            && meta
                .and_then(|m| m.get("startsAt"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                == order_paid_at.map(iso)
            && meta
                .and_then(|m| m.get("endsAt"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                == expires_at.map(iso)
            && match (order_paid_at, expires_at) {
                (Some(paid), Some(expires)) => {
                    commercial_period_end(paid, commercial_interval_months(preview.as_ref())?)
                        == expires
                }
                _ => false,
            };
        if !valid {
            return Err(fail());
        }
        purchased_tier = Some(tier);
    }
    let highest = highest_developer_plan(
        [
            grant_tier.as_deref(),
            purchased_tier.as_deref(),
            Some(underlying_developer.as_str()),
        ]
        .into_iter()
        .flatten(),
    );
    let custom_plan = crate::custom_plan::for_user(&mut *conn, user_id).await?;
    let mut access = PlanAccess {
        customer_plan: match &grant_tier {
            Some(tier) => timed_plan_customer_level(tier).to_owned(),
            None => underlying_customer,
        },
        developer_plan: grant_tier
            .or(purchased_tier)
            .unwrap_or(underlying_developer),
        highest_developer_plan: highest,
        custom_plan,
    };
    apply_extra_sources(&mut access);
    Ok(access)
}

/// JavaScript truthiness for a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `shouldSyncSubscriptionState`.
pub fn should_sync_subscription_state(
    plan: &str,
    plan_expires_at: Option<NaiveDateTime>,
    subscription_status: &str,
    grace_ends_at: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> bool {
    if plan_expires_at.is_some_and(|end| end <= now) && plan != "FREE" {
        return true;
    }
    subscription_status == "grace" && grace_ends_at.is_some_and(|end| end <= now)
}

/// `syncUserSubscriptionStateForAccess`. Each branch performs the same single
/// row update TypeScript performs, then clears the TypeScript profile cache.
pub async fn sync_subscription_state(
    pool: &PgPool,
    cache: &Cache,
    user_id: &str,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let Some(current) = sqlx::query(
        r#"SELECT plan::text AS plan, "developerPlan", "developerTier", "planExpiresAt", "subscriptionOrigin",
                  "subscriptionStatus", "subscriptionPlan"::text AS "subscriptionPlan", "subscriptionGraceStartedAt",
                  "subscriptionGraceEndsAt", "subscriptionEndedAt"
           FROM "User" WHERE id = $1"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    let plan: String = current.get("plan");
    let subscription_plan: Option<String> = current.get("subscriptionPlan");
    let Some(end_at) = current.get::<Option<NaiveDateTime>, _>("planExpiresAt") else {
        return Ok(());
    };
    if !is_paid_customer_plan(subscription_plan.as_deref().or(Some(plan.as_str()))) {
        return Ok(());
    }
    let status: String = current.get("subscriptionStatus");
    let origin: Option<String> = current.get("subscriptionOrigin");
    let developer_plan: Option<String> = current.get("developerPlan");
    let developer_tier: String = current.get("developerTier");
    let grace_started: Option<NaiveDateTime> = current.get("subscriptionGraceStartedAt");
    let grace_ends: Option<NaiveDateTime> = current.get("subscriptionGraceEndsAt");
    let ended: Option<NaiveDateTime> = current.get("subscriptionEndedAt");

    if end_at > now {
        if status == "active" || status == "cancelled" {
            return Ok(());
        }
        sqlx::query(
            r#"UPDATE "User" SET "subscriptionStatus" = 'active', "subscriptionGraceStartedAt" = NULL,
                 "subscriptionGraceEndsAt" = NULL, "subscriptionEndedAt" = NULL, "updatedAt" = $2 WHERE id = $1"#,
        )
        .bind(user_id)
        .bind(now)
        .execute(pool)
        .await?;
        cache.clear_user(user_id).await;
        return Ok(());
    }
    let expire_developer = paid_developer_tier_expires_with_current_period(
        &mut *pool.acquire().await?,
        user_id,
        origin.as_deref(),
        developer_plan.as_deref(),
        Some(&developer_tier),
    )
    .await?;
    let mut tx: Transaction<'_, Postgres> = pool.begin().await?;
    if status == "cancelled" {
        sqlx::query(
            r#"UPDATE "User" SET plan = 'FREE', "subscriptionStatus" = 'expired', "subscriptionGraceStartedAt" = NULL,
                 "subscriptionGraceEndsAt" = NULL, "subscriptionEndedAt" = $2, "updatedAt" = $3,
                 "developerPlan" = CASE WHEN $4 THEN 'FREE' ELSE "developerPlan" END,
                 "developerTier" = CASE WHEN $4 THEN 'FREE' ELSE "developerTier" END
               WHERE id = $1"#,
        )
        .bind(user_id)
        .bind(ended.unwrap_or(end_at))
        .bind(now)
        .bind(expire_developer)
        .execute(&mut *tx)
        .await?;
    } else {
        let grace_end =
            match grace_ends {
                Some(ends) => ends,
                None => add_days(end_at, grace_days(pool).await),
            };
        if grace_end > now {
            let retained_plan = subscription_plan
                .clone()
                .or_else(|| is_paid_customer_plan(Some(&plan)).then(|| plan.clone()));
            sqlx::query(
                r#"UPDATE "User" SET plan = 'FREE', "subscriptionStatus" = 'grace',
                     "subscriptionPlan" = $2::"Plan", "subscriptionGraceStartedAt" = $3, "subscriptionGraceEndsAt" = $4,
                     "subscriptionEndedAt" = $5, "updatedAt" = $6,
                     "developerPlan" = CASE WHEN $7 THEN 'FREE' ELSE "developerPlan" END,
                     "developerTier" = CASE WHEN $7 THEN 'FREE' ELSE "developerTier" END
                   WHERE id = $1"#,
            )
            .bind(user_id)
            .bind(retained_plan)
            .bind(grace_started.unwrap_or(end_at))
            .bind(grace_end)
            .bind(ended.unwrap_or(end_at))
            .bind(now)
            .bind(expire_developer)
            .execute(&mut *tx)
            .await?;
        } else {
            if status == "expired" && plan == "FREE" {
                tx.rollback().await?;
                return Ok(());
            }
            sqlx::query(
                r#"UPDATE "User" SET plan = 'FREE', "subscriptionStatus" = 'expired',
                     "subscriptionGraceStartedAt" = $2, "subscriptionGraceEndsAt" = $3, "subscriptionEndedAt" = $4,
                     "updatedAt" = $5,
                     "developerPlan" = CASE WHEN $6 THEN 'FREE' ELSE "developerPlan" END,
                     "developerTier" = CASE WHEN $6 THEN 'FREE' ELSE "developerTier" END
                   WHERE id = $1"#,
            )
            .bind(user_id)
            .bind(grace_started.unwrap_or(end_at))
            .bind(grace_end)
            .bind(ended.unwrap_or(end_at))
            .bind(now)
            .bind(expire_developer)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    cache.clear_user(user_id).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_validation_matches_zod_v4() {
        assert!(is_uuid_v4_family("123e4567-e89b-42d3-a456-426614174000"));
        assert!(!is_uuid_v4_family("12345678-1234-1234-1234-123456789012"));
        assert!(!is_uuid_v4_family("123e4567-e89b-92d3-a456-426614174000"));
    }

    #[test]
    fn grant_ids_are_lowercase() {
        assert!(is_timed_plan_grant_id(
            "timed_plan_123e4567-e89b-42d3-a456-426614174000"
        ));
        assert!(!is_timed_plan_grant_id(
            "timed_plan_123E4567-e89b-42d3-a456-426614174000"
        ));
    }

    #[test]
    fn datetime_validation() {
        assert!(is_zod_datetime("2026-01-01T00:00:00.000Z"));
        assert!(is_zod_datetime("2026-01-01T00:00:00Z"));
        assert!(!is_zod_datetime("2026-01-01T00:00:00+01:00"));
    }

    #[test]
    fn subscription_sync_triggers() {
        let now = crate::time::now();
        let past = Some(now - chrono::Duration::hours(1));
        assert!(should_sync_subscription_state(
            "PLUS", past, "active", None, now
        ));
        assert!(!should_sync_subscription_state(
            "FREE", past, "active", None, now
        ));
        assert!(should_sync_subscription_state(
            "FREE", None, "grace", past, now
        ));
    }

    fn access(developer: &str, customer: &str) -> PlanAccess {
        PlanAccess {
            customer_plan: customer.into(),
            developer_plan: developer.into(),
            highest_developer_plan: developer.into(),
            custom_plan: None,
        }
    }

    #[test]
    fn nothing_but_a_custom_plan_raises_the_personal_tier() {
        // Team v2 (QF-2287): a seat is not a personal plan source.
        let mut free = access("FREE", "FREE");
        apply_extra_sources(&mut free);
        assert_eq!(
            (free.developer_plan.as_str(), free.customer_plan.as_str()),
            ("FREE", "FREE")
        );
        assert_eq!(free.source(), PlanSource::Account);
    }

    #[test]
    fn a_custom_plan_raises_to_its_base_tier_only() {
        let custom = crate::custom_plan::CustomPlanLimits {
            custom_plan_id: "cp".into(),
            public_id: "cplan_x".into(),
            name: "Acme".into(),
            attached_to: "user".into(),
            organisation_id: None,
            base_tier: "D2".into(),
            credits_per_period: 1,
            request_units_per_period: 1,
            rate_limit_per_minute: 1,
            rate_limit_per_hour: 1,
            concurrency: 1,
            api_key_cap: 1,
            member_limit: 1,
            linked_owner_cap: 1,
            support_level: "high".into(),
            ends_at: None,
        };
        let mut low = access("D1", "PLUS");
        low.custom_plan = Some(custom.clone());
        apply_extra_sources(&mut low);
        assert_eq!(
            (low.developer_plan.as_str(), low.customer_plan.as_str()),
            ("D2", "PRO")
        );
        assert_eq!(low.source(), PlanSource::CustomPlan);
        let mut high = access("D3", "PRO");
        high.custom_plan = Some(custom);
        apply_extra_sources(&mut high);
        assert_eq!(high.developer_plan, "D3");
    }

    #[test]
    fn the_highest_developer_tier_wins() {
        assert_eq!(highest_developer_plan(["D1", "d3", "FREE"]), "D3");
        assert_eq!(highest_developer_plan(["FREE", "unknown"]), "FREE");
        assert_eq!(highest_developer_plan([]), "FREE");
        assert_eq!(highest_developer_plan(["D2", "D1"]), "D2");
        assert_eq!(developer_plan_rank("d2"), 2);
        assert_eq!(developer_plan_rank("PRO"), 0);
    }

    #[test]
    fn manual_override_after_payment_keeps_the_tier() {
        let paid = crate::time::now();
        assert!(should_expire_paid_developer_tier(
            Some("dodo"),
            "d2",
            Some(paid),
            None
        ));
        assert!(!should_expire_paid_developer_tier(
            Some("dodo"),
            "D2",
            Some(paid),
            Some(paid + chrono::Duration::seconds(1))
        ));
        assert!(!should_expire_paid_developer_tier(
            Some("manual"),
            "D2",
            Some(paid),
            None
        ));
    }
}
