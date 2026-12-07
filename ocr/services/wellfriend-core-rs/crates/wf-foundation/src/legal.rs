//! `hasRequiredLegalAcceptance(user)` (`src/lib/auth-consent.ts`) for the
//! stored User agreement fields.

use chrono::NaiveDateTime;
use sqlx::{PgPool, Row};

/// The User columns the check reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct StoredAgreements<'a> {
    pub terms_agreed_at: Option<NaiveDateTime>,
    pub terms_version: Option<&'a str>,
    pub privacy_agreed_at: Option<NaiveDateTime>,
    pub privacy_version: Option<&'a str>,
}

/// The versions that apply when no published policy requires acceptance (or
/// the read fails): `TERMS_POLICY_VERSION` and `PRIVACY_POLICY_VERSION`
/// (wf-auth `consent`), the 2026-10-27 versions that include AI processing.
const DEFAULT_POLICIES: [(&str, &str); 2] = [("terms", "2026-10-27"), ("privacy", "2026-10-27")];

/// `getCurrentRequiredLegalPolicies()`: `(policyType, version)` of the newest
/// published version of each policy type that requires acceptance, in
/// `policyType` order; the static versions when none is published or the
/// read fails (TypeScript falls back the same way).
pub async fn required_policies(pool: &PgPool) -> Vec<(String, String)> {
    let rows = sqlx::query(
        r#"SELECT "policyType", version FROM "LegalPolicyDocument"
           WHERE status = 'published' AND "requiredAcceptance" = true
           ORDER BY "policyType" ASC, "publishedAt" DESC"#,
    )
    .fetch_all(pool)
    .await;
    let mut policies: Vec<(String, String)> = Vec::new();
    if let Ok(rows) = rows {
        for row in rows {
            let kind: String = row.get("policyType");
            if !policies.iter().any(|(existing, _)| *existing == kind) {
                policies.push((kind, row.get("version")));
            }
        }
    }
    if policies.is_empty() {
        policies = DEFAULT_POLICIES
            .iter()
            .map(|(kind, version)| ((*kind).to_owned(), (*version).to_owned()))
            .collect();
    }
    policies
}

/// Whether the user accepted every published policy that requires it: on the
/// User row (terms, privacy) or as an unrevoked consent of that version.
pub async fn has_required_acceptance(
    pool: &PgPool,
    user_id: &str,
    agreements: StoredAgreements<'_>,
) -> Result<bool, sqlx::Error> {
    let policies = required_policies(pool).await;
    let required: Vec<(String, String)> = policies
        .into_iter()
        .filter(|(kind, version)| match kind.as_str() {
            "terms" => {
                !(agreements.terms_agreed_at.is_some()
                    && agreements.terms_version == Some(version.as_str()))
            }
            "privacy" => {
                !(agreements.privacy_agreed_at.is_some()
                    && agreements.privacy_version == Some(version.as_str()))
            }
            _ => true,
        })
        .collect();
    if required.is_empty() {
        return Ok(true);
    }
    let kinds: Vec<&str> = required.iter().map(|(kind, _)| kind.as_str()).collect();
    let versions: Vec<&str> = required
        .iter()
        .map(|(_, version)| version.as_str())
        .collect();
    let accepted = sqlx::query(
        r#"SELECT DISTINCT c.type, c.version FROM "UserConsent" c
           JOIN unnest($2::text[], $3::text[]) AS p(type, version) ON p.type = c.type AND p.version = c.version
           WHERE c."userId" = $1 AND c.revoked = false"#,
    )
    .bind(user_id)
    .bind(&kinds)
    .bind(&versions)
    .fetch_all(pool)
    .await?;
    Ok(required.iter().all(|(kind, version)| {
        accepted.iter().any(|row| {
            row.get::<String, _>("type") == *kind && row.get::<String, _>("version") == *version
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unreadable_policy_table_falls_back_to_the_static_versions() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://fallback@127.0.0.1:1/none")
            .expect("lazy pool");
        assert_eq!(
            required_policies(&pool).await,
            vec![
                ("terms".to_owned(), "2026-10-27".to_owned()),
                ("privacy".to_owned(), "2026-10-27".to_owned()),
            ]
        );
    }
}
