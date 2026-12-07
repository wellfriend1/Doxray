//! Admin custom plans (docs/platform/organisations-design.md §8, slice 3,
//! QF-2246, QF-2258).
//!
//! A custom plan is a record with its own limits: credits and request units
//! per period, rate limits per minute and per hour, concurrency, an API key
//! cap, a member limit, a linked-owner cap, a support level, and a price and
//! interval. It is attached to one customer or to one organisation
//! (`CustomPlanAssignment`, one active row per subject), from a start and
//! optionally until an end.
//!
//! **Which plan applies.** `wellfriend_custom_plan_limits(user)` (owner SQL
//! function, migration `20261028000400`) returns the plan attached to the
//! user, else the plan attached to the active shared organisation the user is
//! the primary owner of: that owner's balance is the organisation's pool, so
//! the organisation's plan sets the pool's allowance and rates. Rust reads it
//! here; tools-go reads the same function (`internal/customplan`).
//!
//! **Tier.** A custom plan names a base tier (D1–D3). It is a plan source
//! like a timed grant: the effective developer tier is the highest of every
//! source, so features keyed on the tier follow the base tier, while every
//! numeric limit comes from the custom plan.
//!
//! **Ending.** An assignment past its `endsAt` stops applying at once (the
//! function filters by time); the organisation sweep marks it ended and
//! e-mails the customer once.

use chrono::NaiveDateTime;
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::{PgConnection, Row};

/// The limits of the custom plan that applies to a user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPlanLimits {
    pub custom_plan_id: String,
    pub public_id: String,
    pub name: String,
    /// `user` or `organisation`.
    pub attached_to: String,
    pub organisation_id: Option<String>,
    pub base_tier: String,
    pub credits_per_period: i64,
    pub request_units_per_period: i64,
    pub rate_limit_per_minute: i64,
    pub rate_limit_per_hour: i64,
    pub concurrency: i64,
    pub api_key_cap: i64,
    pub member_limit: i64,
    pub linked_owner_cap: i64,
    /// `low`, `normal`, `high` or `urgent`.
    pub support_level: String,
    #[serde(serialize_with = "iso_opt")]
    pub ends_at: Option<NaiveDateTime>,
}

fn iso_opt<S: serde::Serializer>(
    value: &Option<NaiveDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(at) => serializer.serialize_str(&crate::time::iso(*at)),
        None => serializer.serialize_none(),
    }
}

fn limits_from(row: &sqlx::postgres::PgRow) -> CustomPlanLimits {
    let int = |key: &str| i64::from(row.get::<i32, _>(key));
    CustomPlanLimits {
        custom_plan_id: row.get("custom_plan_id"),
        public_id: row.get("public_id"),
        name: row.get("name"),
        attached_to: row.get("attached_to"),
        organisation_id: row.get("organisation_id"),
        base_tier: row.get("base_tier"),
        credits_per_period: int("credits_per_period"),
        request_units_per_period: int("request_units_per_period"),
        rate_limit_per_minute: int("rate_limit_per_minute"),
        rate_limit_per_hour: int("rate_limit_per_hour"),
        concurrency: int("concurrency"),
        api_key_cap: int("api_key_cap"),
        member_limit: int("member_limit"),
        linked_owner_cap: int("linked_owner_cap"),
        support_level: row.get("support_level"),
        ends_at: row.get("ends_at"),
    }
}

const LIMIT_COLUMNS: &str = r#"p.id AS custom_plan_id, p."publicId" AS public_id, p.name,
       p."baseTier" AS base_tier, p."creditsPerPeriod" AS credits_per_period,
       p."requestUnitsPerPeriod" AS request_units_per_period, p."rateLimitPerMinute" AS rate_limit_per_minute,
       p."rateLimitPerHour" AS rate_limit_per_hour, p.concurrency, p."apiKeyCap" AS api_key_cap,
       p."memberLimit" AS member_limit, p."linkedOwnerCap" AS linked_owner_cap,
       p."supportLevel" AS support_level, a."endsAt" AS ends_at"#;

/// The custom plan that applies to the user now, if any:
/// `wellfriend_custom_plan_limits(user)` (migrations `20261028000400` and
/// `20261029000100`), the one definition tools-go reads too. A Team
/// organisation's balance account gets its seat or pool limits from it.
pub async fn for_user(
    conn: &mut PgConnection,
    user_id: &str,
) -> Result<Option<CustomPlanLimits>, sqlx::Error> {
    Ok(sqlx::query(
        r#"SELECT custom_plan_id, public_id, name, attached_to, organisation_id, base_tier,
                  credits_per_period, request_units_per_period, rate_limit_per_minute, rate_limit_per_hour,
                  concurrency, api_key_cap, member_limit, linked_owner_cap, support_level, ends_at
           FROM wellfriend_custom_plan_limits($1)"#,
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(limits_from))
}

/// The custom plan attached to an organisation now (its member limit and
/// linked-owner cap), if any.
pub async fn for_organisation(
    conn: &mut PgConnection,
    organisation_id: &str,
    at: NaiveDateTime,
) -> Result<Option<CustomPlanLimits>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {LIMIT_COLUMNS}, 'organisation'::text AS attached_to, a."organisationId" AS organisation_id
           FROM "CustomPlanAssignment" a JOIN "CustomPlan" p ON p.id = a."customPlanId"
           WHERE a."organisationId" = $1 AND a.status = 'active' AND a."startsAt" <= $2
             AND (a."endsAt" IS NULL OR a."endsAt" > $2)
           LIMIT 1"#
    ))
    .bind(organisation_id)
    .bind(at)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(limits_from))
}

// ---- Attach and detach -----------------------------------------------------------------

/// Who a custom plan is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject<'a> {
    /// A customer's own account (`User.id`).
    User(&'a str),
    /// A shared organisation (`Organisation.id`).
    Organisation(&'a str),
}

/// One attachment to write.
pub struct Attachment<'a> {
    /// `CustomPlan.id`.
    pub custom_plan_id: &'a str,
    pub subject: Subject<'a>,
    pub starts_at: NaiveDateTime,
    pub ends_at: Option<NaiveDateTime>,
    /// `admin` or `quote`.
    pub source: &'a str,
    pub quote_id: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub created_by_id: Option<&'a str>,
}

fn subject_column(subject: Subject<'_>) -> (&'static str, &str) {
    match subject {
        Subject::User(id) => ("userId", id),
        Subject::Organisation(id) => ("organisationId", id),
    }
}

/// Attaches a custom plan inside the caller's transaction: the subject's
/// current attachment (if any) is detached, the new one written, and an
/// organisation's `customPlanId` and plan kind follow (`custom`, unless it
/// is a Team organisation, whose live seats still set its limits). Returns
/// `(assignment id, assignment public id)`.
pub async fn attach_tx(
    conn: &mut PgConnection,
    attachment: &Attachment<'_>,
) -> Result<(String, String), sqlx::Error> {
    let at = crate::time::now();
    let (column, id) = subject_column(attachment.subject);
    sqlx::query(&format!(
        r#"UPDATE "CustomPlanAssignment" SET status = 'detached', "endedAt" = $2, "updatedAt" = $2
           WHERE "{column}" = $1 AND status = 'active'"#
    ))
    .bind(id)
    .bind(at)
    .execute(&mut *conn)
    .await?;
    let (row, public) = (crate::ids::row_id(), crate::ids::public_id("cpa"));
    sqlx::query(
        r#"INSERT INTO "CustomPlanAssignment" (id, "publicId", "customPlanId", "userId", "organisationId", status, source,
             "quoteId", "startsAt", "endsAt", reason, "createdById", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, 'active', $6, $7, $8, $9, $10, $11, $12, $12)"#,
    )
    .bind(&row)
    .bind(&public)
    .bind(attachment.custom_plan_id)
    .bind(matches!(attachment.subject, Subject::User(_)).then_some(id))
    .bind(matches!(attachment.subject, Subject::Organisation(_)).then_some(id))
    .bind(attachment.source)
    .bind(attachment.quote_id)
    .bind(attachment.starts_at)
    .bind(attachment.ends_at)
    .bind(attachment.reason)
    .bind(attachment.created_by_id)
    .bind(at)
    .execute(&mut *conn)
    .await?;
    if let Subject::Organisation(organisation_id) = attachment.subject {
        sqlx::query(
            r#"UPDATE "Organisation" SET "customPlanId" = $2,
                 "planKind" = CASE WHEN "planKind" = 'team' THEN 'team' ELSE 'custom' END, "updatedAt" = $3
               WHERE id = $1"#,
        )
        .bind(organisation_id)
        .bind(attachment.custom_plan_id)
        .bind(at)
        .execute(&mut *conn)
        .await?;
    }
    Ok((row, public))
}

/// Detaches the subject's custom plan inside the caller's transaction
/// (`detached` by an admin, `ended` by the sweep). An organisation's plan
/// kind returns to `standard` (a Team organisation stays `team`). Returns the
/// detached `CustomPlan.id`, if one was attached.
pub async fn detach_tx(
    conn: &mut PgConnection,
    subject: Subject<'_>,
    status: &str,
) -> Result<Option<String>, sqlx::Error> {
    let at = crate::time::now();
    let (column, id) = subject_column(subject);
    let plan: Option<String> = sqlx::query_scalar(&format!(
        r#"UPDATE "CustomPlanAssignment" SET status = $2, "endedAt" = $3, "updatedAt" = $3
           WHERE "{column}" = $1 AND status = 'active' RETURNING "customPlanId""#
    ))
    .bind(id)
    .bind(status)
    .bind(at)
    .fetch_optional(&mut *conn)
    .await?;
    if let Subject::Organisation(organisation_id) = subject {
        sqlx::query(
            r#"UPDATE "Organisation" SET "customPlanId" = NULL,
                 "planKind" = CASE WHEN "planKind" = 'custom' THEN 'standard' ELSE "planKind" END, "updatedAt" = $2
               WHERE id = $1"#,
        )
        .bind(organisation_id)
        .bind(at)
        .execute(&mut *conn)
        .await?;
    }
    Ok(plan)
}

// ---- Input ---------------------------------------------------------------------------

/// The support levels a custom plan may name (`wf-support` priority keys).
pub const SUPPORT_LEVELS: [&str; 4] = ["low", "normal", "high", "urgent"];
/// The base tiers a custom plan may name.
pub const BASE_TIERS: [&str; 3] = ["D1", "D2", "D3"];
/// Currencies a custom plan or quote may be priced in.
pub const CURRENCIES: [&str; 2] = ["INR", "USD"];

/// A validated custom plan definition (Admin create and edit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPlanInput {
    pub name: String,
    pub description: String,
    pub base_tier: String,
    pub credits_per_period: i64,
    pub request_units_per_period: i64,
    pub rate_limit_per_minute: i64,
    pub rate_limit_per_hour: i64,
    pub concurrency: i64,
    pub api_key_cap: i64,
    pub member_limit: i64,
    pub linked_owner_cap: i64,
    pub support_level: String,
    pub currency: String,
    pub price_minor: i64,
    pub interval: String,
}

/// Why a definition was refused: the field and the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputError {
    pub field: &'static str,
    pub message: &'static str,
}

fn whole(
    body: &Map<String, Value>,
    field: &'static str,
    min: i64,
    max: i64,
) -> Result<i64, InputError> {
    body.get(field)
        .and_then(Value::as_i64)
        .filter(|value| (min..=max).contains(value))
        .ok_or(InputError {
            field,
            message: "must be a whole number in range",
        })
}

fn one_of(
    body: &Map<String, Value>,
    field: &'static str,
    allowed: &[&str],
) -> Result<String, InputError> {
    body.get(field)
        .and_then(Value::as_str)
        .filter(|value| allowed.contains(value))
        .map(str::to_owned)
        .ok_or(InputError {
            field,
            message: "must be one of the listed values",
        })
}

/// Parses an Admin custom plan body. Every limit is required: a custom plan
/// never silently inherits a tier's number.
pub fn parse_input(body: &Map<String, Value>) -> Result<CustomPlanInput, InputError> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| (2..=80).contains(&value.chars().count()))
        .ok_or(InputError {
            field: "name",
            message: "must be 2 to 80 characters",
        })?;
    let description = body
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if description.chars().count() > 600 || description.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(InputError {
            field: "description",
            message: "must be at most 600 characters",
        });
    }
    let rate_limit_per_minute = whole(body, "rateLimitPerMinute", 1, 100_000)?;
    let rate_limit_per_hour = whole(body, "rateLimitPerHour", 1, 10_000_000)?;
    if rate_limit_per_hour < rate_limit_per_minute {
        return Err(InputError {
            field: "rateLimitPerHour",
            message: "must be at least the per-minute limit",
        });
    }
    Ok(CustomPlanInput {
        name,
        description,
        base_tier: one_of(body, "baseTier", &BASE_TIERS)?,
        credits_per_period: whole(body, "creditsPerPeriod", 0, 1_000_000_000)?,
        request_units_per_period: whole(body, "requestUnitsPerPeriod", 0, 1_000_000_000)?,
        rate_limit_per_minute,
        rate_limit_per_hour,
        concurrency: whole(body, "concurrency", 1, 1_000)?,
        api_key_cap: whole(body, "apiKeyCap", 0, 1_000)?,
        member_limit: whole(body, "memberLimit", 0, 10_000)?,
        linked_owner_cap: whole(body, "linkedOwnerCap", 1, 50)?,
        support_level: one_of(body, "supportLevel", &SUPPORT_LEVELS)?,
        currency: one_of(body, "currency", &CURRENCIES)?,
        price_minor: whole(body, "priceMinor", 0, 2_000_000_000)?,
        interval: one_of(body, "interval", &["month", "year"])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid() -> Map<String, Value> {
        json!({
            "name": "  Acme   enterprise ", "description": "Annual contract",
            "baseTier": "D3", "creditsPerPeriod": 20000, "requestUnitsPerPeriod": 50000,
            "rateLimitPerMinute": 60, "rateLimitPerHour": 3000, "concurrency": 12,
            "apiKeyCap": 25, "memberLimit": 80, "linkedOwnerCap": 8, "supportLevel": "urgent",
            "currency": "INR", "priceMinor": 9_900_000, "interval": "year"
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn a_complete_definition_parses() {
        let plan = parse_input(&valid()).unwrap();
        assert_eq!(plan.name, "Acme enterprise");
        assert_eq!(plan.request_units_per_period, 50_000);
        assert_eq!(plan.support_level, "urgent");
    }

    #[test]
    fn every_limit_is_required_and_bounded() {
        for field in [
            "creditsPerPeriod",
            "requestUnitsPerPeriod",
            "rateLimitPerMinute",
            "rateLimitPerHour",
            "concurrency",
            "apiKeyCap",
            "memberLimit",
            "linkedOwnerCap",
            "priceMinor",
        ] {
            let mut body = valid();
            body.remove(field);
            assert_eq!(parse_input(&body).unwrap_err().field, field);
            let mut body = valid();
            body.insert(field.into(), json!(-1));
            assert_eq!(parse_input(&body).unwrap_err().field, field);
        }
        let mut body = valid();
        body.insert("supportLevel".into(), json!("critical"));
        assert_eq!(parse_input(&body).unwrap_err().field, "supportLevel");
        let mut body = valid();
        body.insert("rateLimitPerHour".into(), json!(10));
        assert_eq!(parse_input(&body).unwrap_err().field, "rateLimitPerHour");
        let mut body = valid();
        body.insert("currency".into(), json!("EUR"));
        assert_eq!(parse_input(&body).unwrap_err().field, "currency");
    }
}
