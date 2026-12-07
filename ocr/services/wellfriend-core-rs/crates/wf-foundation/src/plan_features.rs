//! QF-9271: plan features. One list (`shared/plan-features.json`, compiled
//! in), one tier resolution and one refusal for every feature a plan tier
//! unlocks.
//!
//! * Tiers: `FREE` < `D1` < `D2` < `D3`. A live Team seat counts as `D3`
//!   inside its own organisation; an organisation with the Team features
//!   (`team_plan::TEAM_FEATURES_SQL`) has every feature marked `team`.
//! * [`effective_developer_tier`] is the highest of the personal developer
//!   tier (`plan::read_timed_plan_access_tx`'s `highest_developer_plan`:
//!   purchased tier, timed admin grant, custom plan), the employee D3 benefit
//!   and, when an organisation is given, the Team seat uplift there. It uses
//!   the highest source, as support levels do (QF-2195), so a lower timed
//!   grant never hides a purchased tier.
//! * [`organisation_feature_tier`] answers for organisation-scoped features:
//!   the organisation primary owner's effective tier in that organisation,
//!   plus whether the organisation has the live Team features.
//! * Gates apply when something is created or published. Envelopes already
//!   sent, workflows already published or running and every read stay open.
//! * A refusal answers `PLAN_FEATURE_REQUIRED` (403) with
//!   `details: { feature, requiredTier, currentTier, billingHref }` and the
//!   feature's own sentence as `suggestedAction`.
//! * The analytics history window caps the start of a report's range at
//!   read time ([`cap_analytics_from`]); nothing is deleted.
//!
//! The decision logic is pure and unit-tested here; the database glue below
//! only gathers the plain values it combines.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use chrono::NaiveDateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

use crate::errors::ApiError;
use crate::plan::PlanError;

const FEATURES_JSON: &str = include_str!("../../../../../shared/plan-features.json");

/// The registry code of every plan-feature refusal (403).
pub const PLAN_FEATURE_REQUIRED: &str = "PLAN_FEATURE_REQUIRED";

/// The window used when the plan of a report's reader cannot be resolved: the
/// longest one, so a passing database error never hides a paying account's
/// history (a read never fails because of the plan lookup).
pub const FALLBACK_ANALYTICS_WINDOW_DAYS: i64 = 365;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalogue {
    tiers: Vec<String>,
    tier_labels: BTreeMap<String, String>,
    billing_href: String,
    analytics_window_days: BTreeMap<String, i64>,
    features: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    label: String,
    min_tier: Option<String>,
    #[serde(default)]
    team: bool,
    live: bool,
    #[serde(default)]
    upgrade_message: Option<String>,
}

fn catalogue() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        serde_json::from_str(FEATURES_JSON).expect("shared/plan-features.json must parse")
    })
}

/// The tier order the list states (`FREE`, `D1`, `D2`, `D3`).
pub fn tier_order() -> &'static [String] {
    &catalogue().tiers
}

/// A developer plan tier, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    Free,
    D1,
    D2,
    D3,
}

impl Tier {
    /// An unknown or empty value is `FREE` (as `plan::developer_plan_rank`).
    pub fn parse(value: &str) -> Self {
        match crate::plan::developer_plan_rank(value) {
            3 => Self::D3,
            2 => Self::D2,
            1 => Self::D1,
            _ => Self::Free,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "FREE",
            Self::D1 => "D1",
            Self::D2 => "D2",
            Self::D3 => "D3",
        }
    }

    /// The customer name of the tier ("Developer D2").
    pub fn label(self) -> &'static str {
        catalogue()
            .tier_labels
            .get(self.as_str())
            .map(String::as_str)
            .unwrap_or(self.as_str())
    }
}

/// A gated plan feature of this release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    AdvancedEsignature,
    OrganisationSeal,
    WorkflowBranching,
    /// QF-9272: hiding the Wellfriend mark on the share and signing pages.
    WellfriendMarkRemoval,
    /// QF-9272: the signed-in account's own activity export.
    PersonalAuditExport,
}

impl Feature {
    pub const ALL: [Feature; 5] = [
        Feature::AdvancedEsignature,
        Feature::OrganisationSeal,
        Feature::WorkflowBranching,
        Feature::WellfriendMarkRemoval,
        Feature::PersonalAuditExport,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::AdvancedEsignature => "advanced_esignature",
            Self::OrganisationSeal => "organisation_seal",
            Self::WorkflowBranching => "workflow_branching",
            Self::WellfriendMarkRemoval => "branding_removal",
            Self::PersonalAuditExport => "personal_audit_export",
        }
    }

    fn entry(self) -> &'static Entry {
        catalogue()
            .features
            .iter()
            .find(|entry| entry.id == self.id())
            .expect("every gated feature is listed in shared/plan-features.json")
    }

    pub fn label(self) -> &'static str {
        &self.entry().label
    }

    /// The lowest tier that includes the feature.
    pub fn min_tier(self) -> Tier {
        Tier::parse(self.entry().min_tier.as_deref().unwrap_or("D3"))
    }

    /// Whether an organisation with the Team features has it.
    pub fn team_included(self) -> bool {
        self.entry().team
    }

    pub fn live(self) -> bool {
        self.entry().live
    }
}

/// Whether `tier` (or the Team features of the organisation acted in) has the feature.
pub fn feature_allowed(feature: Feature, tier: Tier, team_features: bool) -> bool {
    tier >= feature.min_tier() || team_features && feature.team_included()
}

/// The pure half of [`effective_developer_tier`]: the highest of the personal
/// tier (`highest_developer_plan`), the employee benefit (only `"D3"` counts)
/// and a live Team seat in the organisation acted in (D3 there).
pub fn combine_effective_tier(personal: &str, employee_benefit: Option<&str>, seat_in_organisation: bool) -> Tier {
    let mut tier = Tier::parse(personal);
    if employee_benefit.is_some_and(|benefit| benefit.eq_ignore_ascii_case("D3")) {
        tier = tier.max(Tier::D3);
    }
    if seat_in_organisation {
        tier = tier.max(Tier::parse(crate::team_plan::TEAM_SEAT_TIER));
    }
    tier
}

/// A resolved tier for one account in one context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveTier {
    pub tier: Tier,
    /// The account holds a live Team seat in the organisation asked about.
    pub seat: bool,
}

/// An organisation's tier for organisation-scoped features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrganisationTier {
    /// The primary owner's effective tier inside the organisation.
    pub tier: Tier,
    /// The organisation has the live Team features (or a custom plan).
    pub team_features: bool,
}

/// A plan-feature refusal: what was asked for, what it needs, what the account has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub feature: Feature,
    pub required: Tier,
    pub current: Tier,
}

impl Refusal {
    /// `None` when `tier` (or the Team features) has the feature.
    pub fn check(feature: Feature, tier: Tier, team_features: bool) -> Option<Self> {
        (!feature_allowed(feature, tier, team_features)).then(|| Self {
            feature,
            required: feature.min_tier(),
            current: tier,
        })
    }

    /// The feature's own positive sentence, pointing to Billing.
    pub fn message(&self) -> String {
        let entry = self.feature.entry();
        entry
            .upgrade_message
            .as_deref()
            .unwrap_or("{tier} and above include this. Choose a plan in Billing.")
            .replace("{tier}", self.required.label())
    }

    pub fn details(&self) -> Value {
        json!({
            "feature": self.feature.id(),
            "requiredTier": self.required.as_str(),
            "currentTier": self.current.as_str(),
            "billingHref": catalogue().billing_href,
        })
    }

    /// The registry refusal (`PLAN_FEATURE_REQUIRED`, 403) of an `ApiError` route.
    pub fn api_error(&self, reference_id: impl Into<String>) -> ApiError {
        self.apply(ApiError::new(PLAN_FEATURE_REQUIRED, reference_id))
    }

    /// Adds the sentence and details to an `ApiError` built by the route.
    pub fn apply(&self, error: ApiError) -> ApiError {
        error
            .suggested_action(self.message())
            .extra("details", self.details())
    }
}

// ---- workflows ------------------------------------------------------------------

/// The plan feature a workflow graph needs to be published, from its node
/// kinds (any casing): branch, parallel and approval steps need
/// [`Feature::WorkflowBranching`]. Saving a draft never asks.
pub fn graph_needs_plan_feature<'a>(kinds: impl IntoIterator<Item = &'a str>) -> Option<Feature> {
    kinds
        .into_iter()
        .any(|kind| {
            let kind = kind.trim();
            ["branch", "parallel", "approval"]
                .iter()
                .any(|gated| kind.eq_ignore_ascii_case(gated))
        })
        .then_some(Feature::WorkflowBranching)
}

/// [`graph_needs_plan_feature`] for a stored JSON graph (`nodes[].type`).
pub fn graph_value_needs_plan_feature(graph: &Value) -> Option<Feature> {
    let nodes = graph.get("nodes").and_then(Value::as_array)?;
    graph_needs_plan_feature(
        nodes
            .iter()
            .filter_map(|node| node.get("type").and_then(Value::as_str)),
    )
}

// ---- analytics history window --------------------------------------------------------

/// Days of analytics history a tier (or Team) can see.
pub fn analytics_window_days(tier: Tier, team: bool) -> i64 {
    let days = &catalogue().analytics_window_days;
    let own = days.get(tier.as_str()).copied().unwrap_or(FALLBACK_ANALYTICS_WINDOW_DAYS);
    if team {
        own.max(days.get("TEAM").copied().unwrap_or(own))
    } else {
        own
    }
}

/// The longest window any plan has.
pub fn longest_analytics_window_days() -> i64 {
    catalogue()
        .analytics_window_days
        .values()
        .copied()
        .max()
        .unwrap_or(FALLBACK_ANALYTICS_WINDOW_DAYS)
}

/// The start a report reads from: the requested `from`, moved forward to the
/// first moment of the window (`now - days`) when it is earlier or missing.
/// `capped` says the window narrowed the request.
pub fn cap_analytics_from(from: Option<NaiveDateTime>, now: NaiveDateTime, days: i64) -> (NaiveDateTime, bool) {
    let earliest = now - chrono::Duration::days(days.max(1));
    match from {
        Some(from) if from >= earliest => (from, false),
        _ => (earliest, true),
    }
}

/// A report's history window, for the response (`window`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalyticsWindow {
    pub days: i64,
    pub earliest: NaiveDateTime,
    pub capped: bool,
}

impl AnalyticsWindow {
    pub fn apply(days: i64, from: Option<NaiveDateTime>, now: NaiveDateTime) -> (NaiveDateTime, Self) {
        let (from, capped) = cap_analytics_from(from, now, days);
        (
            from,
            Self {
                days,
                earliest: now - chrono::Duration::days(days.max(1)),
                capped,
            },
        )
    }

    pub fn view(&self) -> Value {
        json!({
            "windowDays": self.days,
            "longestWindowDays": longest_analytics_window_days(),
            "earliest": crate::time::iso(self.earliest),
            "capped": self.capped,
        })
    }
}

// ---- database glue ---------------------------------------------------------------------

/// The active employment benefit an employee selected (`"D3"` grants the
/// D3 developer tier), or `None` outside an active, activated employment.
pub async fn active_employment_benefit(
    conn: &mut PgConnection,
    user_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT s."selectedBenefit" FROM "EmploymentBenefitSelection" s JOIN "EmployeeProfile" p ON p.id = s."employeeProfileId"
           WHERE p."userId" = $1 AND p.status = 'active' AND p."workspaceActivatedAt" IS NOT NULL
             AND s.status = 'active' AND s."suspendedAt" IS NULL AND s."revokedAt" IS NULL
           ORDER BY s."acceptedAt" DESC LIMIT 1"#,
    )
    .bind(user_id)
    .fetch_optional(conn)
    .await
}

/// The account's effective developer tier, acting in `organisation_id` when
/// given (a live seat there counts as D3). See the module documentation.
pub async fn effective_developer_tier(
    conn: &mut PgConnection,
    user_id: &str,
    organisation_id: Option<&str>,
) -> Result<EffectiveTier, PlanError> {
    let access = crate::plan::read_timed_plan_access_tx(&mut *conn, user_id, crate::time::now()).await?;
    let benefit = active_employment_benefit(&mut *conn, user_id).await?;
    let seat = crate::team_plan::seat_in_organisation(&mut *conn, organisation_id, user_id)
        .await?
        .is_some();
    Ok(EffectiveTier {
        tier: combine_effective_tier(&access.highest_developer_plan, benefit.as_deref(), seat),
        seat,
    })
}

/// [`effective_developer_tier`] on a pool connection.
pub async fn effective_developer_tier_pool(
    pool: &PgPool,
    user_id: &str,
    organisation_id: Option<&str>,
) -> Result<EffectiveTier, PlanError> {
    let mut conn = pool.acquire().await?;
    effective_developer_tier(&mut conn, user_id, organisation_id).await
}

/// The tier of an organisation for organisation-scoped features: its primary
/// owner's effective tier inside it, and whether its Team features are live.
pub async fn organisation_feature_tier(
    conn: &mut PgConnection,
    organisation_id: &str,
) -> Result<OrganisationTier, PlanError> {
    let owner: Option<Option<String>> =
        sqlx::query_scalar(r#"SELECT "ownerUserId" FROM "Organisation" WHERE id = $1"#)
            .bind(organisation_id)
            .fetch_optional(&mut *conn)
            .await?;
    let tier = match owner.flatten() {
        Some(owner) => match effective_developer_tier(&mut *conn, &owner, Some(organisation_id)).await {
            Ok(effective) => effective.tier,
            Err(PlanError::MissingAccount) => Tier::Free,
            Err(error) => return Err(error),
        },
        None => Tier::Free,
    };
    let team_features = crate::team_plan::team_features_live(&mut *conn, organisation_id).await?;
    Ok(OrganisationTier { tier, team_features })
}

/// The refusal for an account-scoped feature used by `user_id` acting in
/// `organisation_id`, or `None` when the plan has it. A Team plan counts
/// through its seats: a live seat in the organisation is D3 there.
pub async fn feature_refusal(
    pool: &PgPool,
    user_id: &str,
    organisation_id: Option<&str>,
    feature: Feature,
) -> Result<Option<Refusal>, PlanError> {
    let effective = effective_developer_tier_pool(pool, user_id, organisation_id).await?;
    Ok(Refusal::check(feature, effective.tier, false))
}

/// The refusal for an organisation-scoped feature (the primary owner's tier
/// or the Team features), or `None` when the organisation has it.
pub async fn organisation_feature_refusal(
    pool: &PgPool,
    organisation_id: &str,
    feature: Feature,
) -> Result<Option<Refusal>, PlanError> {
    let mut conn = pool.acquire().await?;
    let organisation = organisation_feature_tier(&mut conn, organisation_id).await?;
    Ok(Refusal::check(feature, organisation.tier, organisation.team_features))
}

/// Days of analytics history `user_id` sees for data of `organisation_id`:
/// the higher of the reader's own effective tier there and the organisation's
/// (its primary owner's tier or its Team features), so nobody sees less than
/// the organisation pays for. A lookup failure answers
/// [`FALLBACK_ANALYTICS_WINDOW_DAYS`] and is logged; a read never fails on it.
pub async fn analytics_window_days_for(pool: &PgPool, user_id: &str, organisation_id: Option<&str>) -> i64 {
    let resolved: Result<i64, PlanError> = async {
        let mut conn = pool.acquire().await?;
        let reader = effective_developer_tier(&mut conn, user_id, organisation_id).await?;
        let mut days = analytics_window_days(reader.tier, reader.seat);
        if let Some(id) = organisation_id.filter(|id| !id.is_empty()) {
            let organisation = organisation_feature_tier(&mut conn, id).await?;
            days = days.max(analytics_window_days(organisation.tier, organisation.team_features));
        }
        Ok(days)
    }
    .await;
    resolved.unwrap_or_else(|error| {
        tracing::warn!(event = "analytics_window_fallback", error = %error, "analytics_window_fallback");
        FALLBACK_ANALYTICS_WINDOW_DAYS
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(day: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
    }

    #[test]
    fn plan_features_json_lists_the_tiers_in_order() {
        assert_eq!(tier_order(), ["FREE", "D1", "D2", "D3"]);
        assert!(Tier::Free < Tier::D1 && Tier::D1 < Tier::D2 && Tier::D2 < Tier::D3);
        assert_eq!(Tier::parse("d2"), Tier::D2);
        assert_eq!(Tier::parse(""), Tier::Free);
        assert_eq!(Tier::parse("PRO"), Tier::Free);
        assert_eq!(Tier::D2.label(), "Developer D2");
        for tier in [Tier::Free, Tier::D1, Tier::D2, Tier::D3] {
            assert_eq!(Tier::parse(tier.as_str()), tier);
        }
    }

    #[test]
    fn plan_features_min_tiers_match_the_product_decision() {
        assert_eq!(Feature::AdvancedEsignature.min_tier(), Tier::D2);
        assert_eq!(Feature::OrganisationSeal.min_tier(), Tier::D3);
        assert_eq!(Feature::WorkflowBranching.min_tier(), Tier::D2);
        assert_eq!(Feature::WellfriendMarkRemoval.min_tier(), Tier::D1);
        assert_eq!(Feature::PersonalAuditExport.min_tier(), Tier::D2);
        for feature in Feature::ALL {
            assert!(feature.live(), "{} is live", feature.id());
        }
        for feature in [Feature::AdvancedEsignature, Feature::OrganisationSeal, Feature::WorkflowBranching, Feature::WellfriendMarkRemoval] {
            assert!(feature.team_included(), "{} is part of Team", feature.id());
        }
        // The personal export is gated in the personal context: a Team seat does not grant it.
        assert!(!Feature::PersonalAuditExport.team_included());
        assert!(!feature_allowed(Feature::PersonalAuditExport, Tier::D1, true));
        assert!(feature_allowed(Feature::PersonalAuditExport, Tier::D2, false));
        assert!(!feature_allowed(Feature::WellfriendMarkRemoval, Tier::Free, false));
        assert!(feature_allowed(Feature::WellfriendMarkRemoval, Tier::D1, false));
        assert!(!feature_allowed(Feature::AdvancedEsignature, Tier::D1, false));
        assert!(feature_allowed(Feature::AdvancedEsignature, Tier::D2, false));
        assert!(feature_allowed(Feature::AdvancedEsignature, Tier::Free, true));
        assert!(!feature_allowed(Feature::OrganisationSeal, Tier::D2, false));
        assert!(feature_allowed(Feature::OrganisationSeal, Tier::D3, false));
        assert!(feature_allowed(Feature::OrganisationSeal, Tier::Free, true));
    }

    #[test]
    fn plan_features_refusal_is_positive_and_structured() {
        let refusal = Refusal::check(Feature::AdvancedEsignature, Tier::D1, false).unwrap();
        assert_eq!(
            refusal.message(),
            "Advanced e-signatures are part of Developer D2 and above. Choose a plan in Billing."
        );
        assert_eq!(refusal.details()["feature"], "advanced_esignature");
        assert_eq!(refusal.details()["requiredTier"], "D2");
        assert_eq!(refusal.details()["currentTier"], "D1");
        assert_eq!(refusal.details()["billingHref"], "/dashboard/billing/subscription");
        assert!(Refusal::check(Feature::AdvancedEsignature, Tier::D3, false).is_none());
        for feature in Feature::ALL {
            let message = Refusal { feature, required: feature.min_tier(), current: Tier::Free }.message();
            assert!(message.contains("Billing") && !message.contains("{tier}"), "{message}");
            assert!(!message.to_lowercase().contains("owner"), "{message}");
            assert!(message.encode_utf16().count() <= 280);
        }
        let error = refusal.api_error("ref-1");
        assert_eq!(error.http_status(), 403, "PLAN_FEATURE_REQUIRED is registered as 403");
        assert_eq!(error.body()["code"], PLAN_FEATURE_REQUIRED);
        assert_eq!(error.body()["details"]["requiredTier"], "D2");
    }

    #[test]
    fn plan_features_effective_tier_takes_the_highest_source() {
        assert_eq!(combine_effective_tier("FREE", None, false), Tier::Free);
        assert_eq!(combine_effective_tier("D1", None, false), Tier::D1);
        assert_eq!(combine_effective_tier("D1", Some("D3"), false), Tier::D3);
        assert_eq!(combine_effective_tier("FREE", Some("PRO"), false), Tier::Free);
        assert_eq!(combine_effective_tier("FREE", None, true), Tier::D3, "a seat is D3 in its organisation");
        assert_eq!(combine_effective_tier("D2", Some("d3"), true), Tier::D3);
        assert_eq!(combine_effective_tier("D3", None, false), Tier::D3, "never lowered");
        assert_eq!(combine_effective_tier("unknown", None, false), Tier::Free);
    }

    #[test]
    fn plan_features_graph_detection() {
        assert_eq!(graph_needs_plan_feature(["ACTION", "COMPLETION"]), None);
        assert_eq!(graph_needs_plan_feature(["ACTION", "WAIT", "COMPLETION"]), None);
        assert_eq!(graph_needs_plan_feature(["ACTION", "BRANCH"]), Some(Feature::WorkflowBranching));
        assert_eq!(graph_needs_plan_feature(["APPROVAL"]), Some(Feature::WorkflowBranching));
        assert_eq!(graph_needs_plan_feature(["action", "parallel", "join"]), Some(Feature::WorkflowBranching));
        assert_eq!(graph_needs_plan_feature(["branch"]), Some(Feature::WorkflowBranching));
        assert_eq!(graph_needs_plan_feature(["approval"]), Some(Feature::WorkflowBranching));
        assert_eq!(graph_needs_plan_feature(Vec::<&str>::new()), None);
        let graph = json!({ "nodes": [{ "id": "a", "type": "ACTION" }, { "id": "b", "type": "APPROVAL" }] });
        assert_eq!(graph_value_needs_plan_feature(&graph), Some(Feature::WorkflowBranching));
        let linear = json!({ "nodes": [{ "id": "a", "type": "action" }, { "id": "b", "type": "completion" }] });
        assert_eq!(graph_value_needs_plan_feature(&linear), None);
        assert_eq!(graph_value_needs_plan_feature(&json!({})), None);
    }

    #[test]
    fn plan_features_analytics_window_cap() {
        assert_eq!(analytics_window_days(Tier::Free, false), 90);
        assert_eq!(analytics_window_days(Tier::D1, false), 365);
        assert_eq!(analytics_window_days(Tier::D3, false), 365);
        assert_eq!(analytics_window_days(Tier::Free, true), 365, "Team sees 365 days");
        assert_eq!(longest_analytics_window_days(), 365);
        let now = at(31);
        let earliest = now - chrono::Duration::days(90);
        // No start asked: the window's first moment.
        assert_eq!(cap_analytics_from(None, now, 90), (earliest, true));
        // A start before the window moves forward.
        assert_eq!(cap_analytics_from(Some(earliest - chrono::Duration::days(1)), now, 90), (earliest, true));
        // A start inside the window stays.
        assert_eq!(cap_analytics_from(Some(at(1)), now, 90), (at(1), false));
        assert_eq!(cap_analytics_from(Some(earliest), now, 90), (earliest, false));
        let (from, window) = AnalyticsWindow::apply(365, None, now);
        assert_eq!(from, now - chrono::Duration::days(365));
        assert!(window.capped);
        assert_eq!(window.view()["windowDays"], 365);
        assert_eq!(window.view()["longestWindowDays"], 365);
    }
}
