//! The AI model registry and the AI model switch (QF-6400). Model ids and the
//! model OCR runs on are data edited from the private Admin (Wellfriend OCR,
//! AI models: `wf-admin` `ai_models`), never fixed in code.
//!
//! - **Registry** (`OcrAiModel`): each model with its provider model id,
//!   display name, enabled flag, provider prices (micro-USD per million
//!   tokens: the cost records and the per-page AI budget; the customer's
//!   credits never depend on the model), limits and how it turns thinking
//!   off. Entries are never deleted, only disabled, so a job pinned to a
//!   retired model still finishes.
//! - **Test call** (`probeStatus`): a new entry, or one whose wire settings
//!   changed, is `pending` until an OCR worker makes one tiny real call
//!   through its own adapter and key ([`lease_probe`], [`finish_probe`]).
//!   Only a `passed` model is registered by the workers or can be switched to.
//! - **Switch** (`OcrAiModelSwitch`, feature `ocr`): the active model, or
//!   none (Off). Admission reads it in the job's own transaction
//!   ([`admit_ocr`]): Off refuses the job before anything is stored or
//!   charged; otherwise the job is pinned to the model (`OcrJob.aiModel`),
//!   so a running job finishes on the model it started with when the switch
//!   moves. The workers read the registry every [`RELOAD_SECONDS`]
//!   ([`load`]); a job pinned to a model a worker has not registered yet
//!   makes it read again at once.
//!
//! Nothing here is shown to customers: the refusal says OCR is switched
//! off, never which model or provider it runs on.

use chrono::NaiveDateTime;
use ocr_core::OcrErrorCode;
pub use ocr_core::routing::{Effort, ModelKey, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};

use crate::error::{ApiCode, OcrApiError};

/// The feature key of OCR's switch.
pub const FEATURE_OCR: &str = "ocr";
/// How often a worker reads the registry and the switch again.
pub const RELOAD_SECONDS: u64 = 30;
pub const PROVIDER_ANTHROPIC: &str = "anthropic";
pub const PROVIDER_OPENROUTER: &str = "openrouter";
/// How long a worker holds a test call before another may take it.
pub const PROBE_LEASE_SECONDS: i64 = 120;
/// What a customer reads when OCR is switched off.
pub const OFF_MESSAGE: &str = "OCR is switched off at the moment, so no job was started and nothing was charged. Please try again later.";

/// How a model turns thinking off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingOff {
    /// `{"type":"disabled"}`.
    Disabled,
    /// `{"type":"between_tools"}` (the model refuses `disabled`).
    BetweenTools,
    /// Thinking is always on: thinking-off steps run with adaptive thinking.
    Never,
}

impl ThinkingOff {
    pub fn as_str(self) -> &'static str {
        match self {
            ThinkingOff::Disabled => "disabled",
            ThinkingOff::BetweenTools => "between_tools",
            ThinkingOff::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "disabled" => Some(ThinkingOff::Disabled),
            "between_tools" => Some(ThinkingOff::BetweenTools),
            "never" => Some(ThinkingOff::Never),
            _ => None,
        }
    }
}

pub fn parse_effort(value: &str) -> Option<Effort> {
    match value {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    }
}

/// The one test call's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    Pending,
    Testing,
    Passed,
    Failed,
}

impl ProbeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProbeStatus::Pending => "pending",
            ProbeStatus::Testing => "testing",
            ProbeStatus::Passed => "passed",
            ProbeStatus::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> ProbeStatus {
        match value {
            "testing" => ProbeStatus::Testing,
            "passed" => ProbeStatus::Passed,
            "failed" => ProbeStatus::Failed,
            _ => ProbeStatus::Pending,
        }
    }
}

/// One price band, micro-USD per million tokens. The band applies to the
/// whole call when its prompt (all input tokens) is at most
/// `up_to_prompt_tokens` (`None`: no upper bound; the last band).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriceTier {
    pub up_to_prompt_tokens: Option<u64>,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Checks a model's price bands: one to four, ascending limits, only the
/// last unbounded, every price above zero (a typo of $0 would hide cost).
pub fn check_price_tiers(tiers: &[PriceTier]) -> Result<(), String> {
    if tiers.is_empty() || tiers.len() > 4 {
        return Err("Give one to four price bands.".into());
    }
    let mut last = 0u64;
    for (index, tier) in tiers.iter().enumerate() {
        let final_band = index + 1 == tiers.len();
        match (tier.up_to_prompt_tokens, final_band) {
            (None, true) => {}
            (None, false) => return Err("Only the last price band can be unbounded.".into()),
            (Some(_), true) => return Err("The last price band must be unbounded.".into()),
            (Some(limit), false) => {
                if limit <= last {
                    return Err("Price band limits must increase.".into());
                }
                last = limit;
            }
        }
        if [tier.input, tier.output, tier.cache_read, tier.cache_write]
            .iter()
            .any(|price| *price == 0 || *price > 1_000_000_000)
        {
            return Err(
                "Every price must be above $0 and at most $1,000 per million tokens.".into(),
            );
        }
    }
    Ok(())
}

/// A registry entry.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AiModel {
    pub id: String,
    pub provider: String,
    pub provider_model: String,
    pub display_name: String,
    pub enabled: bool,
    pub thinking_off: ThinkingOff,
    pub thinking_off_max_effort: Effort,
    pub max_output_tokens: u32,
    pub max_image_long_edge: u32,
    pub context_tokens: u64,
    pub price_tiers: Vec<PriceTier>,
    pub batch_percent: u32,
    /// The AI budget of one page on this model (micro-USD); `None`: the
    /// worker's default (`WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD`).
    pub page_budget_micro_usd: Option<u64>,
    pub probe_status: ProbeStatus,
    pub probe_detail: Option<String>,
    pub probe_requested_at: NaiveDateTime,
    pub probed_at: Option<NaiveDateTime>,
    pub created_by: String,
    pub updated_by: String,
    pub created_at: NaiveDateTime,
    pub updated_at: NaiveDateTime,
}

impl AiModel {
    /// The engine's model key, `provider/model`: what a job is pinned to.
    pub fn key(&self) -> String {
        model_key(&self.provider, &self.provider_model)
    }

    /// Whether the workers register it: its test call passed.
    pub fn tested(&self) -> bool {
        self.probe_status == ProbeStatus::Passed
    }

    /// Whether a feature can be switched to it.
    pub fn selectable(&self) -> bool {
        self.enabled && self.tested()
    }
}

pub fn model_key(provider: &str, provider_model: &str) -> String {
    format!("{provider}/{provider_model}")
}

/// A provider model id: lower-case letters, digits, `.`, `_` and `-`, 1-128
/// characters, starting with a letter or digit (the database checks it too).
pub fn provider_model_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// Bare model IDs use Anthropic. OpenRouter IDs include their publisher.
pub fn provider_for_model(value: &str) -> Option<&'static str> {
    match value.split_once('/') {
        Some((publisher, model))
            if value.len() <= 128 && provider_model_ok(publisher) && provider_model_ok(model) =>
        {
            Some(PROVIDER_OPENROUTER)
        }
        None if provider_model_ok(value) => Some(PROVIDER_ANTHROPIC),
        _ => None,
    }
}

const MODEL_COLUMNS: &str = r#"id, provider, "providerModel", "displayName", enabled, "thinkingOff", "thinkingOffMaxEffort",
    "maxOutputTokens", "maxImageLongEdge", "contextTokens", "priceTiers", "batchPercent", "pageBudgetMicroUsd", "probeStatus", "probeDetail",
    "probeRequestedAt", "probedAt", "createdBy", "updatedBy", "createdAt", "updatedAt""#;

fn model_row(row: &sqlx::postgres::PgRow) -> AiModel {
    let tiers: Value = row.get("priceTiers");
    AiModel {
        id: row.get("id"),
        provider: row.get("provider"),
        provider_model: row.get("providerModel"),
        display_name: row.get("displayName"),
        enabled: row.get("enabled"),
        thinking_off: ThinkingOff::parse(row.get::<String, _>("thinkingOff").as_str())
            .unwrap_or(ThinkingOff::Never),
        thinking_off_max_effort: parse_effort(
            row.get::<String, _>("thinkingOffMaxEffort").as_str(),
        )
        .unwrap_or(Effort::Low),
        max_output_tokens: u32::try_from(row.get::<i32, _>("maxOutputTokens")).unwrap_or(1024),
        max_image_long_edge: u32::try_from(row.get::<i32, _>("maxImageLongEdge")).unwrap_or(1568),
        context_tokens: u64::try_from(row.get::<i32, _>("contextTokens")).unwrap_or(8192),
        price_tiers: serde_json::from_value(tiers).unwrap_or_default(),
        batch_percent: u32::try_from(row.get::<i32, _>("batchPercent")).unwrap_or(100),
        page_budget_micro_usd: row
            .get::<Option<i32>, _>("pageBudgetMicroUsd")
            .and_then(|v| u64::try_from(v).ok()),
        probe_status: ProbeStatus::parse(row.get::<String, _>("probeStatus").as_str()),
        probe_detail: row.get("probeDetail"),
        probe_requested_at: row.get("probeRequestedAt"),
        probed_at: row.get("probedAt"),
        created_by: row.get("createdBy"),
        updated_by: row.get("updatedBy"),
        created_at: row.get("createdAt"),
        updated_at: row.get("updatedAt"),
    }
}

/// A feature's switch.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Switch {
    pub feature: String,
    /// `None`: the feature is off.
    pub model_id: Option<String>,
    pub revision: i32,
    pub updated_by: String,
    pub reason: Option<String>,
    pub updated_at: NaiveDateTime,
}

/// The registry and OCR's switch, as one read.
#[derive(Clone, Debug, PartialEq)]
pub struct Registry {
    pub models: Vec<AiModel>,
    /// `None` when the switch row is missing (a database without the seed).
    pub ocr: Option<Switch>,
}

impl Registry {
    /// What a worker compares to see a change: every entry's id, update time
    /// and test state, and the switch's revision.
    pub fn revision(&self) -> String {
        let mut parts: Vec<String> = self
            .models
            .iter()
            .map(|m| {
                format!(
                    "{}|{}|{}",
                    m.id,
                    wf_foundation::time::iso(m.updated_at),
                    m.probe_status.as_str()
                )
            })
            .collect();
        parts.sort_unstable();
        parts.push(format!(
            "ocr:{}",
            self.ocr
                .as_ref()
                .map(|s| format!("{}:{}", s.revision, s.model_id.as_deref().unwrap_or("off")))
                .unwrap_or_else(|| "none".into())
        ));
        ocr_core::sha256_hex(parts.join("\n").as_bytes())[..16].to_owned()
    }

    pub fn model(&self, id: &str) -> Option<&AiModel> {
        self.models.iter().find(|m| m.id == id)
    }

    pub fn by_key(&self, key: &str) -> Option<&AiModel> {
        self.models.iter().find(|m| m.key() == key)
    }

    /// The model OCR runs new jobs on; `None`: Off (or no switch row).
    pub fn active_ocr(&self) -> Option<&AiModel> {
        self.ocr
            .as_ref()
            .and_then(|s| s.model_id.as_deref())
            .and_then(|id| self.model(id))
    }

    /// Whether OCR is switched off (a switch row with no model).
    pub fn ocr_off(&self) -> bool {
        self.ocr.as_ref().is_some_and(|s| s.model_id.is_none())
    }
}

pub async fn models(conn: &mut PgConnection) -> Result<Vec<AiModel>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        r#"SELECT {MODEL_COLUMNS} FROM "OcrAiModel" ORDER BY "createdAt", id"#
    ))
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.iter().map(model_row).collect())
}

pub async fn model_by_id(
    conn: &mut PgConnection,
    id: &str,
) -> Result<Option<AiModel>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT {MODEL_COLUMNS} FROM "OcrAiModel" WHERE id = $1"#
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.as_ref().map(model_row))
}

pub async fn switch(conn: &mut PgConnection, feature: &str) -> Result<Option<Switch>, sqlx::Error> {
    let row = sqlx::query(
        r#"SELECT feature, "modelId", revision, "updatedBy", reason, "updatedAt" FROM "OcrAiModelSwitch" WHERE feature = $1"#,
    )
    .bind(feature)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|row| Switch {
        feature: row.get("feature"),
        model_id: row.get("modelId"),
        revision: row.get("revision"),
        updated_by: row.get("updatedBy"),
        reason: row.get("reason"),
        updated_at: row.get("updatedAt"),
    }))
}

/// The registry and OCR's switch.
pub async fn load(pool: &PgPool) -> Result<Registry, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let models = models(&mut conn).await?;
    let ocr = switch(&mut conn, FEATURE_OCR).await?;
    Ok(Registry { models, ocr })
}

/// The refusal a new OCR job gets while OCR is switched off: the engine's
/// `engine_unavailable` code (503) with a plain message, and
/// `reason: "ocr_switched_off"` for clients that want to tell it apart.
pub fn off_error() -> OcrApiError {
    OcrApiError::new(ApiCode::Engine(OcrErrorCode::EngineUnavailable))
        .message(OFF_MESSAGE)
        .with("reason", "ocr_switched_off")
}

/// Admission (QF-6400): the model a new OCR job is pinned to, read in the
/// job's own transaction. `Err(off_error())` while OCR is switched off;
/// `Ok(None)` on a database without the switch row (the workers then run
/// the job on the active model when it starts).
pub async fn admit_ocr(conn: &mut PgConnection) -> Result<Option<String>, OcrApiError> {
    let row = sqlx::query(
        r#"SELECT s."modelId", m.provider, m."providerModel"
           FROM "OcrAiModelSwitch" s LEFT JOIN "OcrAiModel" m ON m.id = s."modelId"
           WHERE s.feature = $1"#,
    )
    .bind(FEATURE_OCR)
    .fetch_optional(&mut *conn)
    .await
    .map_err(OcrApiError::from)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let model_id: Option<String> = row.get("modelId");
    if model_id.is_none() {
        return Err(off_error());
    }
    let provider: Option<String> = row.get("provider");
    let provider_model: Option<String> = row.get("providerModel");
    Ok(provider
        .zip(provider_model)
        .map(|(provider, model)| model_key(&provider, &model)))
}

/// [`admit_ocr`] without a transaction of the caller's: the early check a
/// request runs before its body is read.
pub async fn check_ocr_on(pool: &PgPool) -> Result<(), OcrApiError> {
    let mut conn = pool.acquire().await.map_err(OcrApiError::from)?;
    admit_ocr(&mut conn).await.map(|_| ())
}

/// Takes the oldest model waiting for its test call (or one whose holder
/// let its lease lapse) for `worker_id`. `None`: nothing to test.
pub async fn lease_probe(pool: &PgPool, worker_id: &str) -> Result<Option<AiModel>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"UPDATE "OcrAiModel" SET "probeStatus" = 'testing', "probeLeasedBy" = $1,
             "probeLeasedUntil" = {now} + make_interval(secs => $2)
           WHERE id = (
             SELECT id FROM "OcrAiModel"
             WHERE "probeStatus" = 'pending' OR ("probeStatus" = 'testing' AND "probeLeasedUntil" < {now})
             ORDER BY "probeRequestedAt", id LIMIT 1 FOR UPDATE SKIP LOCKED)
           RETURNING {MODEL_COLUMNS}"#,
        now = crate::queue::DB_NOW
    ))
    .bind(worker_id)
    .bind(PROBE_LEASE_SECONDS as f64)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(model_row))
}

/// Records a test call's outcome, unless the entry changed (or was asked
/// to be tested again) while it ran: then the result is dropped and the
/// entry waits for a new call. `detail` is kept to 500 characters and never
/// holds a key. Returns whether it was recorded.
pub async fn finish_probe(
    pool: &PgPool,
    model: &AiModel,
    worker_id: &str,
    passed: bool,
    detail: &str,
) -> Result<bool, sqlx::Error> {
    let detail: String = detail.chars().take(500).collect();
    let done = sqlx::query(&format!(
        r#"UPDATE "OcrAiModel" SET "probeStatus" = $1, "probeDetail" = $2, "probedAt" = {now},
             "probeLeasedBy" = NULL, "probeLeasedUntil" = NULL
           WHERE id = $3 AND "probeStatus" = 'testing' AND "probeLeasedBy" = $4 AND "updatedAt" = $5"#,
        now = crate::queue::DB_NOW
    ))
    .bind(if passed { "passed" } else { "failed" })
    .bind(detail)
    .bind(&model.id)
    .bind(worker_id)
    .bind(model.updated_at)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// What the Admin page and the audit log say about an entry (no secrets;
/// the provider model id is internal and shown to the owner only).
pub fn model_json(model: &AiModel) -> Value {
    json!({
        "id": model.id,
        "key": model.key(),
        "provider": model.provider,
        "providerModel": model.provider_model,
        "displayName": model.display_name,
        "enabled": model.enabled,
        "thinkingOff": model.thinking_off.as_str(),
        "thinkingOffMaxEffort": model.thinking_off_max_effort.as_str(),
        "maxOutputTokens": model.max_output_tokens,
        "maxImageLongEdge": model.max_image_long_edge,
        "contextTokens": model.context_tokens,
        "priceTiers": model.price_tiers,
        "batchPercent": model.batch_percent,
        "pageBudgetMicroUsd": model.page_budget_micro_usd,
        "probeStatus": model.probe_status.as_str(),
        "probeDetail": model.probe_detail,
        "probeRequestedAt": wf_foundation::time::iso(model.probe_requested_at),
        "probedAt": model.probed_at.map(wf_foundation::time::iso),
        "selectable": model.selectable(),
        "updatedBy": model.updated_by,
        "updatedAt": wf_foundation::time::iso(model.updated_at),
    })
}

/// The route editor's model picker: every tested model, as the engine
/// registers it (`ocr_core::routing::EngineModel`).
pub fn engine_models(registry: &Registry) -> Vec<ocr_core::routing::EngineModel> {
    registry
        .models
        .iter()
        .filter(|m| m.tested())
        .map(|m| ocr_core::routing::EngineModel {
            key: m.key(),
            engine: m.provider.clone(),
            max_output_tokens: m.max_output_tokens,
            max_image_long_edge: m.max_image_long_edge,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn selects_the_provider_from_the_model_id() {
        assert_eq!(provider_for_model("claude-haiku"), Some(PROVIDER_ANTHROPIC));
        assert_eq!(
            provider_for_model("inclusionai/lingsante-3.1-air-vl"),
            Some(PROVIDER_OPENROUTER)
        );
        for invalid in [
            "/model",
            "publisher/",
            "publisher/model/extra",
            "Publisher/model",
        ] {
            assert_eq!(provider_for_model(invalid), None);
        }
    }

    use super::*;

    fn tier(limit: Option<u64>, price: u64) -> PriceTier {
        PriceTier {
            up_to_prompt_tokens: limit,
            input: price,
            output: price * 5,
            cache_read: price / 10 + 1,
            cache_write: price + price / 4,
        }
    }

    #[test]
    fn price_bands_ascend_and_only_the_last_is_unbounded() {
        assert!(check_price_tiers(&[tier(None, 100_000)]).is_ok());
        assert!(check_price_tiers(&[tier(Some(100_000), 100_000), tier(None, 500_000)]).is_ok());
        assert!(check_price_tiers(&[]).is_err());
        assert!(
            check_price_tiers(&[tier(Some(1), 1)]).is_err(),
            "last bounded"
        );
        assert!(check_price_tiers(&[tier(None, 1), tier(None, 1)]).is_err());
        assert!(check_price_tiers(&[tier(Some(5), 1), tier(Some(5), 1), tier(None, 1)]).is_err());
        let mut free = tier(None, 100_000);
        free.output = 0;
        assert!(check_price_tiers(&[free]).is_err(), "a $0 price hides cost");
        // The stored shape round-trips and refuses unknown fields.
        let json = serde_json::to_value([tier(None, 2_000_000)]).unwrap();
        assert_eq!(json[0]["upToPromptTokens"], Value::Null);
        assert_eq!(
            serde_json::from_value::<Vec<PriceTier>>(json)
                .unwrap()
                .len(),
            1
        );
        assert!(serde_json::from_value::<Vec<PriceTier>>(json!([{ "input": 1 }])).is_err());
    }

    /// QF-9313: the registration Admin makes for Claude Haiku 5.5 (thinking off by `disabled`, effort high, 128,000
    /// output tokens, a 1,000,000-token context, 1568 px image edge, two price bands) is inside every bound the
    /// registry and the database check (`OcrAiModel_values_check`) enforce, so it is accepted as written.
    #[test]
    fn the_haiku_5_5_registration_is_accepted_as_written() {
        assert_eq!(provider_for_model("claude-haiku-5-5"), Some(PROVIDER_ANTHROPIC));
        assert!(provider_model_ok("claude-haiku-5-5"));
        assert_eq!(model_key(PROVIDER_ANTHROPIC, "claude-haiku-5-5"), "anthropic/claude-haiku-5-5");
        assert_eq!(ThinkingOff::parse("disabled"), Some(ThinkingOff::Disabled));
        assert_eq!(parse_effort("high"), Some(Effort::High));
        assert!((1_024..=1_000_000).contains(&128_000u32), "max output tokens");
        assert!((256..=8_192).contains(&1_568u32), "image long edge");
        assert!((8_192..=100_000_000).contains(&1_000_000u64), "context tokens");
        assert!(i32::try_from(1_000_000u64).is_ok(), "the context column is an integer");
        let band = |limit: Option<u64>, input: u64, output: u64| PriceTier {
            up_to_prompt_tokens: limit,
            input,
            output,
            cache_read: input / 10,
            cache_write: input + input / 4,
        };
        assert!(check_price_tiers(&[band(Some(200_000), 100_000, 500_000), band(None, 500_000, 2_500_000)]).is_ok());
    }

    #[test]
    fn provider_model_ids_are_plain_lower_case_names() {
        assert!(provider_model_ok("claude-sonnet-5-5"));
        assert!(provider_model_ok("model.v2_beta"));
        for bad in ["", "Claude", "-x", "a b", "a/b", &"x".repeat(129)] {
            assert!(!provider_model_ok(bad), "{bad}");
        }
        assert_eq!(model_key("anthropic", "m-1"), "anthropic/m-1");
    }

    #[test]
    fn the_off_refusal_is_plain_names_no_model_and_charges_nothing() {
        let error = off_error();
        assert_eq!(error.code.as_str(), "engine_unavailable");
        assert_eq!(error.code.status().as_u16(), 503);
        assert!(error.message.contains("switched off"));
        assert!(error.message.contains("nothing was charged"));
        for word in ["claude", "anthropic", "sonnet", "haiku", "model", "AI"] {
            assert!(!error.message.contains(word), "{word}");
        }
    }

    #[test]
    fn the_revision_moves_with_any_entry_or_the_switch() {
        let at = chrono::DateTime::from_timestamp(0, 0).unwrap().naive_utc();
        let model = AiModel {
            id: "aimodel_a".into(),
            provider: PROVIDER_ANTHROPIC.into(),
            provider_model: "m".into(),
            display_name: "M".into(),
            enabled: true,
            thinking_off: ThinkingOff::Disabled,
            thinking_off_max_effort: Effort::High,
            max_output_tokens: 128_000,
            max_image_long_edge: 1568,
            context_tokens: 1_000_000,
            price_tiers: vec![tier(None, 1)],
            batch_percent: 50,
            page_budget_micro_usd: None,
            probe_status: ProbeStatus::Passed,
            probe_detail: None,
            probe_requested_at: at,
            probed_at: Some(at),
            created_by: "o".into(),
            updated_by: "o".into(),
            created_at: at,
            updated_at: at,
        };
        let on = Registry {
            models: vec![model.clone()],
            ocr: Some(Switch {
                feature: FEATURE_OCR.into(),
                model_id: Some("aimodel_a".into()),
                revision: 1,
                updated_by: "o".into(),
                reason: None,
                updated_at: at,
            }),
        };
        assert_eq!(
            on.active_ocr().map(AiModel::key).as_deref(),
            Some("anthropic/m")
        );
        assert!(!on.ocr_off());
        let mut off = on.clone();
        off.ocr.as_mut().unwrap().model_id = None;
        off.ocr.as_mut().unwrap().revision = 2;
        assert!(off.ocr_off() && off.active_ocr().is_none());
        assert_ne!(on.revision(), off.revision());
        let mut failed = on.clone();
        failed.models[0].probe_status = ProbeStatus::Failed;
        assert_ne!(on.revision(), failed.revision());
        assert!(!failed.models[0].selectable());
        assert_eq!(engine_models(&failed).len(), 0);
        assert_eq!(engine_models(&on)[0].key, "anthropic/m");
    }
}
