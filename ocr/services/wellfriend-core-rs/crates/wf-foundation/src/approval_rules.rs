//! Release 6 (QF-8502): an organisation's approval rules for its shared
//! automations and agents (`Organisation."approvalRules"`).
//!
//! Every automation keeps its own approval policy (release 3,
//! `wf_automation::workflows::hub`). On a Team plan the organisation adds
//! workspace rules on top, which only ever ask for more:
//!
//! * `riskySteps`: every step that sends something outside the workspace or
//!   removes or changes something that already exists waits for approval,
//!   in every automation, whatever its own policy says ("Always allow" never
//!   skips it);
//! * `approverRole`: who approves when an automation names no one else —
//!   `ADMINS` (owners and admins) or `MEMBERS` (owners, admins and members).
//!   On a Team plan the agents' approvals go to the agent's owner and these
//!   people too;
//! * nobody approves a risky step or an agent action of a run they started
//!   themselves. This is always on while the Team features are.
//!
//! The rules apply only while the organisation has its Team features
//! ([`crate::team_plan::TEAM_FEATURES_SQL`]).

use serde_json::{Value, json};
use sqlx::Row;

pub const SCHEMA: &str = "wellfriend-team-approval-rules/v1";

/// The approver role's memberships.
pub fn roles_of(approver_role: &str) -> &'static [&'static str] {
    if approver_role == "MEMBERS" {
        &["owner", "admin", "member"]
    } else {
        &["owner", "admin"]
    }
}

/// The stored rules with every field present; anything unknown falls back
/// to the default (risky steps run as each automation's policy says,
/// admins approve).
pub fn rules_or_default(raw: &Value) -> Value {
    let role = match raw.get("approverRole").and_then(Value::as_str) {
        Some("MEMBERS") => "MEMBERS",
        _ => "ADMINS",
    };
    json!({
        "schemaVersion": SCHEMA,
        "riskySteps": raw.get("riskySteps").and_then(Value::as_bool).unwrap_or(false),
        "approverRole": role,
        "independentApprover": true,
    })
}

/// The rules a workspace admin saves, checked strictly: only the known keys,
/// a boolean and one of the two roles.
pub fn validate(raw: &Value) -> Result<Value, (&'static str, &'static str)> {
    let Some(object) = raw.as_object() else {
        return Err(("rules", "Send the approval rules as an object."));
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "riskySteps" | "approverRole" | "schemaVersion" | "independentApprover"
        ) {
            return Err(("rules", "Send only the approval rules."));
        }
    }
    if object
        .get("riskySteps")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(("riskySteps", "Choose on or off."));
    }
    if object
        .get("approverRole")
        .is_some_and(|value| !matches!(value.as_str(), Some("ADMINS" | "MEMBERS")))
    {
        return Err(("approverRole", "Choose who approves."));
    }
    Ok(rules_or_default(raw))
}

/// The organisation's rules (its row id) while it has its Team features,
/// else `None`.
pub async fn live_rules<'e, E>(
    executor: E,
    organisation_id: &str,
) -> Result<Option<Value>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    let row = sqlx::query(&format!(
        r#"SELECT o."approvalRules" FROM "Organisation" o WHERE o.id = $1 AND {}"#,
        crate::team_plan::TEAM_FEATURES_SQL
    ))
    .bind(organisation_id)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| rules_or_default(&row.get::<Value, _>("approvalRules"))))
}

/// The active members holding the rules' approver role, oldest first.
pub async fn approvers<'e, E>(
    executor: E,
    organisation_id: &str,
    rules: &Value,
) -> Result<Vec<String>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    let roles = roles_of(rules["approverRole"].as_str().unwrap_or("ADMINS"));
    sqlx::query_scalar(
        r#"SELECT "userId" FROM "Membership" WHERE "organisationId" = $1 AND status = 'active' AND "removedAt" IS NULL
             AND "membershipRole" = ANY($2) ORDER BY "createdAt" ASC LIMIT 50"#,
    )
    .bind(organisation_id)
    .bind(roles)
    .fetch_all(executor)
    .await
}

/// The sentence a gate the risky-step rule opened shows.
pub const RISKY_STEP_REASON: &str = "Your organisation asks for approval before a step that sends something outside the workspace or changes something that already exists.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_default_to_admins_and_never_self_approval() {
        let rules = rules_or_default(&json!({}));
        assert_eq!(rules["riskySteps"], false);
        assert_eq!(rules["approverRole"], "ADMINS");
        assert_eq!(rules["independentApprover"], true);
        let rules = rules_or_default(
            &json!({ "riskySteps": true, "approverRole": "MEMBERS", "independentApprover": false }),
        );
        assert_eq!(
            rules["independentApprover"], true,
            "a Team organisation never turns it off"
        );
        assert_eq!(roles_of("MEMBERS"), ["owner", "admin", "member"]);
        assert_eq!(roles_of("ADMINS"), ["owner", "admin"]);
        assert!(
            !roles_of("MEMBERS").contains(&"viewer") && !roles_of("MEMBERS").contains(&"billing")
        );
    }

    #[test]
    fn saved_rules_are_checked() {
        assert!(validate(&json!({ "riskySteps": true, "approverRole": "ADMINS" })).is_ok());
        assert_eq!(
            validate(&json!({ "riskySteps": "yes" })).unwrap_err().0,
            "riskySteps"
        );
        assert_eq!(
            validate(&json!({ "approverRole": "VIEWERS" }))
                .unwrap_err()
                .0,
            "approverRole"
        );
        assert_eq!(validate(&json!({ "spend": 1 })).unwrap_err().0, "rules");
        assert_eq!(validate(&json!([])).unwrap_err().0, "rules");
    }
}
