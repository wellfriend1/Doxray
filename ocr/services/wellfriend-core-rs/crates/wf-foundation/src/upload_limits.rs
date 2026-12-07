//! The one server-side per-file upload limiter (QF-2461), shared by the
//! Developer API (`wf-platform-server`: `/api/v2/documents` and
//! `/api/v2/uploads`) and the website tool upload admission (`wf-documents`).
//!
//! The values come from `shared/limits/tool-limits.json`, compiled in:
//!
//! - `upload.technicalCeilingBytes`: what the infrastructure carries end to
//!   end (2 GiB: chunked upload, assembly, storage, ingestion, processing);
//! - `plans.tierMaxFileBytes`: the public limit of each plan tier (FREE
//!   100 MiB, D1 and D2 100 MiB, D3 200 MiB); an unknown tier is FREE;
//! - `plans.internalMaxFileBytes`: the most an `UploadLimitOverride` row can
//!   grant one account. Those rows are written only by operators (the runtime
//!   database roles may read them, never write them) and every change is
//!   recorded in `AuditLog` by a trigger.
//!
//! - `plans.freeUploadBytesPerSecond`: the upload throughput of one FREE
//!   organisation across all its concurrent parts (13 MB/s, QF-2477); every
//!   other tier and every override uploads at full speed
//!   ([`UploadLimit::throughput_cap`]).
//!
//! All sizes are bytes; 1 MiB = 1,048,576 bytes.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

const LIMITS_JSON: &str = include_str!("../../../../../shared/limits/tool-limits.json");

pub const MIB: i64 = 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Upload {
    technical_ceiling_bytes: i64,
    chunked_threshold_bytes: i64,
    chunk_bytes: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plans {
    free_max_file_bytes: i64,
    internal_max_file_bytes: i64,
    free_upload_bytes_per_second: i64,
    tier_max_file_bytes: BTreeMap<String, i64>,
}

#[derive(Debug, Deserialize)]
struct Limits {
    upload: Upload,
    plans: Plans,
}

fn limits() -> &'static Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    LIMITS.get_or_init(|| {
        serde_json::from_str(LIMITS_JSON).expect("shared/limits/tool-limits.json is valid")
    })
}

/// The largest file the infrastructure accepts (2 GiB).
pub fn technical_ceiling_bytes() -> i64 {
    limits().upload.technical_ceiling_bytes
}

/// The most an admin override can grant (the technical ceiling).
pub fn internal_max_file_bytes() -> i64 {
    limits()
        .plans
        .internal_max_file_bytes
        .min(technical_ceiling_bytes())
}

/// Files above this travel through a chunked upload (50 MiB).
pub fn chunked_threshold_bytes() -> i64 {
    limits().upload.chunked_threshold_bytes
}

/// The part size of a chunked upload (8 MiB).
pub fn chunk_bytes() -> i64 {
    limits().upload.chunk_bytes
}

/// The tier as the limits table names it: trimmed and upper-cased.
pub fn normalize_tier(tier: &str) -> String {
    tier.trim().to_uppercase()
}

/// The public per-file limit of a plan tier; an unknown, empty or anonymous
/// tier gets the Free limit.
pub fn plan_max_file_bytes(tier: &str) -> i64 {
    let plans = &limits().plans;
    plans
        .tier_max_file_bytes
        .get(&normalize_tier(tier))
        .copied()
        .unwrap_or(plans.free_max_file_bytes)
        .min(technical_ceiling_bytes())
}

/// Where an effective limit comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    Plan,
    /// An operator's `UploadLimitOverride` (internal and test accounts).
    Override,
}

impl LimitSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Override => "override",
        }
    }
}

/// The resolved per-file limit of one caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadLimit {
    /// The normalized plan tier the limit was read for.
    pub tier: String,
    pub limit_bytes: i64,
    pub source: LimitSource,
}

impl UploadLimit {
    /// The limit in MiB, for callers that still speak megabytes.
    pub fn limit_mb(&self) -> f64 {
        self.limit_bytes as f64 / MIB as f64
    }

    pub fn allows(&self, size_bytes: i64) -> bool {
        size_bytes <= self.limit_bytes
    }
}

/// The upload throughput cap of a FREE organisation in bytes per second
/// (13 MB/s; 1 MB = 1,000,000 bytes), QF-2477.
pub fn free_upload_bytes_per_second() -> i64 {
    limits().plans.free_upload_bytes_per_second
}

impl UploadLimit {
    /// The upload throughput cap that applies, in bytes per second: only a
    /// FREE (or unknown) tier on its plan limit is capped. D1, D2, D3,
    /// Team/organisation plans, paid website plans and every operator
    /// override upload at full speed (`None`).
    pub fn throughput_cap(&self) -> Option<i64> {
        let paid = matches!(
            normalize_tier(&self.tier).as_str(),
            "PLUS" | "PRO" | "D1" | "D2" | "D3" | "CUSTOMER" | "TEAM"
        );
        (self.source == LimitSource::Plan && !paid).then(free_upload_bytes_per_second)
    }
}

/// The effective limit: an override replaces the plan limit (bounded by the
/// internal maximum); without one, the plan tier's public limit applies.
pub fn effective(tier: &str, override_bytes: Option<i64>) -> UploadLimit {
    match override_bytes.filter(|bytes| *bytes > 0) {
        Some(bytes) => UploadLimit {
            tier: normalize_tier(tier),
            limit_bytes: bytes.min(internal_max_file_bytes()),
            source: LimitSource::Override,
        },
        None => UploadLimit {
            tier: normalize_tier(tier),
            limit_bytes: plan_max_file_bytes(tier),
            source: LimitSource::Plan,
        },
    }
}

/// The active override of one account: not revoked and not expired.
pub async fn override_bytes<'e, E>(executor: E, user_id: &str) -> Result<Option<i64>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    if user_id.is_empty() {
        return Ok(None);
    }
    sqlx::query_scalar(
        r#"SELECT "limitBytes" FROM "UploadLimitOverride" WHERE "userId" = $1 AND "revokedAt" IS NULL AND ("expiresAt" IS NULL OR "expiresAt" > NOW()) LIMIT 1"#,
    )
    .bind(user_id)
    .fetch_optional(executor)
    .await
}

/// [`effective`] with the account's override read from the database.
pub async fn resolve<'e, E>(
    executor: E,
    user_id: &str,
    tier: &str,
) -> Result<UploadLimit, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    Ok(effective(tier, override_bytes(executor, user_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_tier_limits_are_the_owner_table_in_mib() {
        assert_eq!(plan_max_file_bytes("FREE"), 100 * MIB);
        assert_eq!(crate::studio_guest::max_upload_bytes(), 100 * MIB, "QF-5913: a guest gets the FREE limit");
        assert_eq!(plan_max_file_bytes("d1"), 100 * MIB);
        assert_eq!(plan_max_file_bytes(" D2 "), 100 * MIB);
        assert_eq!(plan_max_file_bytes("D3"), 200 * MIB);
        for unknown in ["", "ANONYMOUS", "invented"] {
            assert_eq!(plan_max_file_bytes(unknown), 100 * MIB, "{unknown}");
        }
        assert_eq!(technical_ceiling_bytes(), 2048 * MIB);
        assert_eq!(internal_max_file_bytes(), 2048 * MIB);
        assert_eq!(chunked_threshold_bytes(), 50 * MIB);
        assert_eq!(chunk_bytes(), 8 * MIB);
    }

    #[test]
    fn an_override_replaces_the_plan_limit_up_to_the_ceiling() {
        let plan = effective("FREE", None);
        assert_eq!(plan.source, LimitSource::Plan);
        assert!(plan.allows(100 * MIB) && !plan.allows(100 * MIB + 1));
        let internal = effective("D3", Some(2048 * MIB));
        assert_eq!(internal.source, LimitSource::Override);
        assert!(internal.allows(2048 * MIB) && !internal.allows(2048 * MIB + 1));
        assert_eq!(effective("D1", Some(i64::MAX)).limit_bytes, 2048 * MIB);
        assert_eq!(effective("D1", Some(0)).source, LimitSource::Plan);
        // An override may also lower one account's limit.
        assert_eq!(effective("D3", Some(10 * MIB)).limit_bytes, 10 * MIB);
    }

    #[test]
    fn only_free_accounts_on_their_plan_limit_are_throughput_capped() {
        assert_eq!(free_upload_bytes_per_second(), 13_000_000);
        for free in ["FREE", "free", "", "ANONYMOUS", "invented"] {
            assert_eq!(
                effective(free, None).throughput_cap(),
                Some(13_000_000),
                "{free}"
            );
            assert_eq!(
                effective(free, Some(2048 * MIB)).throughput_cap(),
                None,
                "{free}"
            );
        }
        for paid in ["D1", "D2", "D3", "PLUS", "PRO", "CUSTOMER", "team"] {
            assert_eq!(effective(paid, None).throughput_cap(), None, "{paid}");
        }
    }
}
