//! Personal tenancy: `src/backend/application/tenancy/personal-tenancy.ts` and
//! `src/backend/repositories/tenancy/personal-tenancy.repository.ts`.

use serde::Serialize;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::ids::{public_id, row_id};
use crate::time::now;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalTenant {
    pub organisation_id: String,
    pub organisation_public_id: String,
    pub organisation_status: String,
    pub workspace_id: String,
    pub workspace_public_id: String,
    pub workspace_status: String,
    pub membership_id: String,
    pub membership_status: String,
    pub membership_role: String,
    pub policy_revision: String,
}

const FIND_SQL: &str = r#"
SELECT o.id AS organisation_id, o."publicId" AS organisation_public_id, o.status AS organisation_status,
       w.id AS workspace_id, w."publicId" AS workspace_public_id, w.status AS workspace_status,
       m.id AS membership_id, m.status AS membership_status, m."membershipRole" AS membership_role,
       m."policyRevision" AS policy_revision
FROM "Organisation" o
JOIN LATERAL (SELECT id, "publicId", status FROM "Workspace"
              WHERE "organisationId" = o.id AND "isDefault" = true ORDER BY id LIMIT 1) w ON true
JOIN LATERAL (SELECT id, status, "membershipRole", "policyRevision" FROM "Membership"
              WHERE "organisationId" = o.id AND "userId" = $1 ORDER BY id LIMIT 1) m ON true
WHERE o."personalOwnerUserId" = $1"#;

fn tenant_from(row: &sqlx::postgres::PgRow) -> PersonalTenant {
    PersonalTenant {
        organisation_id: row.get("organisation_id"),
        organisation_public_id: row.get("organisation_public_id"),
        organisation_status: row.get("organisation_status"),
        workspace_id: row.get("workspace_id"),
        workspace_public_id: row.get("workspace_public_id"),
        workspace_status: row.get("workspace_status"),
        membership_id: row.get("membership_id"),
        membership_status: row.get("membership_status"),
        membership_role: row.get("membership_role"),
        policy_revision: row.get("policy_revision"),
    }
}

/// `resolvePersonalTenancyForUser`.
pub async fn find_personal_tenant<'e, E>(
    db: E,
    user_id: &str,
) -> Result<Option<PersonalTenant>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    Ok(sqlx::query(FIND_SQL)
        .bind(user_id)
        .fetch_optional(db)
        .await?
        .as_ref()
        .map(tenant_from))
}

// ---- Active tenant (docs/platform/organisations-design.md §2, QF-2201) -------------------

/// The browser selector cookie the dashboard switcher sets: the organisation
/// `publicId` (`org_…`). It is read only for signed-in browser sessions.
pub const ACTIVE_ORGANISATION_COOKIE: &str = "wf_org";

/// Which organisation a request asks to act in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgSelector {
    /// `Organisation.publicId`, from the `wf_org` cookie.
    PublicId(String),
    /// `Organisation.id`, stored on an API key or MCP grant (slice 2b).
    OrganisationId(String),
}

/// `org_` plus 18 random bytes as unpadded base64url (`createPlatformPublicId`).
pub fn is_organisation_public_id(value: &str) -> bool {
    value.strip_prefix("org_").is_some_and(|suffix| {
        suffix.len() == 24
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

impl OrgSelector {
    /// The selector for an organisation named by stored data (an object's
    /// `organisationId`, a key's binding): its public id when it has the
    /// `org_` form, else its row id.
    pub fn named(value: &str) -> Self {
        if is_organisation_public_id(value) {
            Self::PublicId(value.to_owned())
        } else {
            Self::OrganisationId(value.to_owned())
        }
    }

    /// The `wf_org` cookie of a request, when it is exactly one well-formed
    /// organisation public id. A missing, repeated or malformed cookie is no
    /// selector: the request resolves to the personal tenant, as before.
    pub fn from_cookie_headers(headers: &axum::http::HeaderMap) -> Option<Self> {
        let mut found: Option<String> = None;
        let mut count = 0_usize;
        for header in headers.get_all(axum::http::header::COOKIE) {
            let Ok(header) = header.to_str() else {
                return None;
            };
            for part in header.split(';') {
                if let Some((key, value)) = part.trim().split_once('=')
                    && key.trim() == ACTIVE_ORGANISATION_COOKIE
                {
                    count += 1;
                    found = Some(value.trim().trim_matches('"').to_owned());
                }
            }
        }
        match (count, found) {
            (1, Some(value)) if is_organisation_public_id(&value) => Some(Self::PublicId(value)),
            _ => None,
        }
    }
}

/// Which tenant a principal acts in (design §2, slice 2b). Every
/// [`crate::identity::CurrentUser`] carries one, so each policy evaluation
/// and tenant read of a request resolves the same tenant.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TenantSelection {
    /// The personal tenant: a browser session without a `wf_org` selector,
    /// exactly the behaviour before organisations.
    #[default]
    Personal,
    /// The organisation the request selected: the `wf_org` cookie of a
    /// browser session, or the organisation an API key or MCP grant is bound
    /// to. Membership and organisation are re-checked on every resolution.
    Organisation(OrgSelector),
    /// A stored principal acting for an object (a worker, a link owner, an
    /// embed host, a workflow creator): the organisation the policy input
    /// names, which is always server data (the object's own organisation),
    /// else the personal tenant. The principal must still be an active
    /// member there.
    Object,
}

impl TenantSelection {
    /// The selection of a signed-in browser request: its `wf_org` cookie, else
    /// personal.
    pub fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        OrgSelector::from_cookie_headers(headers).map_or(Self::Personal, Self::Organisation)
    }

    /// The selector to resolve for a decision whose input names
    /// `requested_organisation_id`.
    pub fn selector(&self, requested_organisation_id: Option<&str>) -> Option<OrgSelector> {
        match self {
            Self::Personal => None,
            Self::Organisation(selector) => Some(selector.clone()),
            Self::Object => requested_organisation_id
                .filter(|value| !value.is_empty())
                .map(OrgSelector::named),
        }
    }
}

/// Whether the active tenant is the account's own organisation or a shared one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TenantKind {
    Personal,
    Shared,
}

/// Where a metered call is charged (design §4). Owned by
/// [`crate::org_billing`], the only constructor: on the active tenant (and on
/// a policy decision acting for the organisation) it is the subject a charge
/// resolves to first, the acting user in the personal tenant and the pool
/// head (the primary owner) in a shared organisation. Each charge is resolved
/// by [`crate::org_billing::resolve_billing_subject`], whose first candidate is
/// exactly this subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingSubjectSource {
    ActingUser,
    OrganisationPool,
    /// A Team seat holder's own allowance inside their Team organisation
    /// (design §4, slice 3, QF-2248).
    TeamSeat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BillingSubject {
    pub user_id: String,
    pub source: BillingSubjectSource,
}

/// The tenant a request acts in: every [`PersonalTenant`] field (through
/// `Deref`, so existing readers keep working) plus the organisation kind, its
/// primary owner and the billing subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTenant {
    #[serde(flatten)]
    pub tenant: PersonalTenant,
    pub kind: TenantKind,
    pub primary_owner_user_id: Option<String>,
    pub billing_subject: BillingSubject,
}

impl std::ops::Deref for ActiveTenant {
    type Target = PersonalTenant;

    fn deref(&self) -> &PersonalTenant {
        &self.tenant
    }
}

impl ActiveTenant {
    /// The personal tenant of `user_id`, exactly as [`find_personal_tenant`]
    /// returned it.
    pub fn personal(user_id: &str, tenant: PersonalTenant) -> Self {
        Self {
            tenant,
            kind: TenantKind::Personal,
            primary_owner_user_id: Some(user_id.to_owned()),
            billing_subject: crate::org_billing::acting_user_subject(user_id),
        }
    }

    pub fn is_shared(&self) -> bool {
        self.kind == TenantKind::Shared
    }

    /// The owner a tenant list filters by (design §2, object visibility):
    /// `Some(user_id)` in the personal tenant, the per-owner lists exactly as
    /// before; `None` in a shared organisation, whose objects every active
    /// member sees.
    pub fn owner_filter<'a>(&self, user_id: &'a str) -> Option<&'a str> {
        owner_filter(self.is_shared(), user_id)
    }
}

/// [`ActiveTenant::owner_filter`] for a tenant known only by its kind.
pub fn owner_filter(shared: bool, user_id: &str) -> Option<&str> {
    (!shared).then_some(user_id)
}

/// The row id of the shared organisation `selector` names, `None` for a
/// personal, unknown or malformed one (r54). Crates that may not read the
/// tenancy tables themselves (wf-ocr's isolation rule) ask here.
pub async fn shared_organisation_id<'e, E>(
    db: E,
    selector: &OrgSelector,
) -> Result<Option<String>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let (column, value) = match selector {
        OrgSelector::PublicId(value) => (r#""publicId""#, value),
        OrgSelector::OrganisationId(value) => ("id", value),
    };
    if value.is_empty() || value.len() > 64 {
        return Ok(None);
    }
    sqlx::query_scalar(&format!(
        r#"SELECT id FROM "Organisation" WHERE {column} = $1 AND kind = 'shared'"#
    ))
    .bind(value)
    .fetch_optional(db)
    .await
}

/// The tenant `user` acts in for this request (design §2): its
/// [`TenantSelection`] resolved with [`resolve_active_tenant`]. An object-bound
/// principal without an object resolves to its personal tenant.
pub async fn active_tenant_of<'e, E>(
    db: E,
    user: &crate::identity::CurrentUser,
) -> Result<Option<ActiveTenant>, ActiveTenantError>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    resolve_active_tenant(db, &user.id, user.tenant_selection.selector(None).as_ref()).await
}

#[derive(Debug, thiserror::Error)]
pub enum ActiveTenantError {
    /// `ORGANISATION_ACCESS_DENIED`: the same refusal for "no such
    /// organisation", "not a member" and every inactive state.
    #[error("ORGANISATION_ACCESS_DENIED")]
    AccessDenied,
    /// `ORGANISATION_SUSPENDED` (QF-9190): the shared organisation is
    /// suspended or closed ([`organisation_halted`]) and the caller is still
    /// an active member of it. Every org-scoped read and write is refused;
    /// only the caller's members learn the state (anyone else gets
    /// [`Self::AccessDenied`]), so they can be told to switch to their
    /// personal account and contact Support.
    #[error("ORGANISATION_SUSPENDED")]
    Suspended,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl ActiveTenantError {
    /// The registry code of a refusal (`shared/error-codes.json`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::AccessDenied => "ORGANISATION_ACCESS_DENIED",
            Self::Suspended => ORGANISATION_SUSPENDED,
            Self::Database(_) => "INTERNAL_ERROR",
        }
    }
}

/// QF-9190: the registry code of an org-scoped request in a suspended or
/// closed organisation.
pub const ORGANISATION_SUSPENDED: &str = "ORGANISATION_SUSPENDED";

/// QF-9190: the plain message beside [`ORGANISATION_SUSPENDED`] (the same
/// text as the registry's `safeMessage`).
pub const ORGANISATION_SUSPENDED_MESSAGE: &str = "Your organisation has been suspended. Switch to your personal account to keep working, and contact Support.";

/// QF-9190: whether an `"Organisation".status` stops all use of a shared
/// organisation while keeping its data: `suspended` (by Wellfriend) and
/// `closed`. Both are the one [`ActiveTenantError::Suspended`] refusal;
/// `deleted` and `erased` organisations are gone ([`ActiveTenantError::AccessDenied`]).
pub fn organisation_halted(status: &str) -> bool {
    matches!(status, "suspended" | "closed")
}

/// QF-9190: the SQL condition "the organisation `column` names is not
/// suspended or closed", for the token-based paths that admit an outside
/// person by a record of the organisation (a room participant, a signer)
/// rather than by a membership: they see the record as gone.
pub fn organisation_not_halted_sql(column: &str) -> String {
    format!(
        r#"NOT EXISTS (SELECT 1 FROM "Organisation" halted_org WHERE halted_org.id = {column} AND halted_org.status IN ('suspended', 'closed'))"#
    )
}

/// The selected organisation with its default workspace and the user's
/// membership; the caller appends the indexed `WHERE` (by `publicId` or `id`).
const ACTIVE_SQL: &str = r#"
SELECT o.id AS organisation_id, o."publicId" AS organisation_public_id, o.status AS organisation_status,
       o.kind AS organisation_kind, o."ownerUserId" AS owner_user_id, o."personalOwnerUserId" AS personal_owner_user_id,
       w.id AS workspace_id, w."publicId" AS workspace_public_id, w.status AS workspace_status,
       m.id AS membership_id, m.status AS membership_status, m."membershipRole" AS membership_role,
       m."policyRevision" AS policy_revision
FROM "Organisation" o
JOIN LATERAL (SELECT id, "publicId", status FROM "Workspace"
              WHERE "organisationId" = o.id AND "isDefault" = true ORDER BY id LIMIT 1) w ON true
JOIN LATERAL (SELECT id, status, "membershipRole", "policyRevision" FROM "Membership"
              WHERE "organisationId" = o.id AND "userId" = $2 ORDER BY id LIMIT 1) m ON true"#;

/// `resolve_active_tenant(db, user_id, requested)` (design §2).
///
/// * No selector: the personal tenant, exactly [`find_personal_tenant`]
///   (`Ok(None)` when the account has none, as before).
/// * A selector: the organisation it names, only while the organisation, its
///   default workspace and the user's membership are all `active`; the
///   user's own personal organisation resolves as personal. An active
///   member of a suspended or closed shared organisation is
///   [`ActiveTenantError::Suspended`] (QF-9190). Everything else (unknown,
///   someone else's, removed, deleted) is [`ActiveTenantError::AccessDenied`],
///   one indistinguishable refusal.
pub async fn resolve_active_tenant<'e, E>(
    db: E,
    user_id: &str,
    requested: Option<&OrgSelector>,
) -> Result<Option<ActiveTenant>, ActiveTenantError>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let Some(selector) = requested else {
        return Ok(find_personal_tenant(db, user_id)
            .await?
            .map(|tenant| ActiveTenant::personal(user_id, tenant)));
    };
    // Each selector uses its unique index (`publicId` or the primary key).
    let (value, column) = match selector {
        OrgSelector::PublicId(value) => (value.as_str(), r#"o."publicId""#),
        OrgSelector::OrganisationId(value) => (value.as_str(), "o.id"),
    };
    if value.is_empty() || value.len() > 64 {
        return Err(ActiveTenantError::AccessDenied);
    }
    let sql = format!("{ACTIVE_SQL}\nWHERE {column} = $1");
    let Some(row) = sqlx::query(&sql)
        .bind(value)
        .bind(user_id)
        .fetch_optional(db)
        .await?
    else {
        return Err(ActiveTenantError::AccessDenied);
    };
    let tenant = tenant_from(&row);
    let kind: String = row.get("organisation_kind");
    let owner: Option<String> = row.get("owner_user_id");
    let personal_owner: Option<String> = row.get("personal_owner_user_id");
    // QF-9190: an active member of a suspended or closed shared organisation
    // is told so; everyone else gets the one indistinguishable refusal.
    if tenant.membership_status == "active"
        && kind == "shared"
        && personal_owner.is_none()
        && organisation_halted(&tenant.organisation_status)
    {
        return Err(ActiveTenantError::Suspended);
    }
    if tenant.organisation_status != "active"
        || tenant.workspace_status != "active"
        || tenant.membership_status != "active"
    {
        return Err(ActiveTenantError::AccessDenied);
    }
    match personal_owner.as_deref() {
        Some(personal) if personal == user_id => Ok(Some(ActiveTenant::personal(user_id, tenant))),
        Some(_) => Err(ActiveTenantError::AccessDenied),
        None if kind == "shared" => {
            let Some(primary) = owner else {
                return Err(ActiveTenantError::AccessDenied);
            };
            Ok(Some(ActiveTenant {
                tenant,
                kind: TenantKind::Shared,
                billing_subject: crate::org_billing::pool_subject(&primary),
                primary_owner_user_id: Some(primary),
            }))
        }
        None => Err(ActiveTenantError::AccessDenied),
    }
}

fn personal_organisation_name(
    email: &str,
    name: Option<&str>,
    display_username: Option<&str>,
) -> String {
    let label = name
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| display_username.map(str::trim).filter(|v| !v.is_empty()));
    if let Some(label) = label {
        return format!("{label}'s organisation");
    }
    let local = email
        .split('@')
        .next()
        .filter(|v| !v.is_empty())
        .unwrap_or("Personal");
    format!("{local}'s organisation")
}

#[derive(Debug, thiserror::Error)]
pub enum TenancyError {
    #[error("TENANCY_USER_NOT_FOUND")]
    UserNotFound,
    #[error("TENANCY_PERSONAL_MAPPING_INCOMPLETE")]
    MappingIncomplete,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// `ensurePersonalTenancyForUser`: serialised per user by the same advisory
/// lock TypeScript takes, so either writer may run first.
pub async fn ensure_personal_tenant(
    pool: &PgPool,
    user_id: &str,
) -> Result<PersonalTenant, TenancyError> {
    let mut tx: Transaction<'_, Postgres> = pool.begin().await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('wellfriend:personal-tenancy:' || $1, 0))",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    if let Some(existing) = find_personal_tenant(&mut *tx, user_id).await? {
        tx.commit().await?;
        return Ok(existing);
    }
    let user = sqlx::query(r#"SELECT email, name, "displayUsername" FROM "User" WHERE id = $1"#)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(TenancyError::UserNotFound)?;
    let at = now();
    let partial: Option<String> =
        sqlx::query_scalar(r#"SELECT id FROM "Organisation" WHERE "personalOwnerUserId" = $1"#)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(organisation_id) = partial {
        let workspace: Option<String> =
            sqlx::query_scalar(r#"SELECT id FROM "Workspace" WHERE "organisationId" = $1 AND "isDefault" = true LIMIT 1"#)
                .bind(&organisation_id)
                .fetch_optional(&mut *tx)
                .await?;
        if workspace.is_none() {
            sqlx::query(
                r#"INSERT INTO "Workspace" (id, "publicId", "organisationId", name, status, "isDefault", "createdAt", "updatedAt")
                   VALUES ($1, $2, $3, 'Personal workspace', 'active', true, $4, $4)"#,
            )
            .bind(row_id())
            .bind(public_id("ws"))
            .bind(&organisation_id)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            r#"INSERT INTO "Membership" (id, "organisationId", "userId", status, "membershipRole", "policyRevision", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 'active', 'owner', 'personal-tenancy-v1', $4, $4)
               ON CONFLICT ("organisationId", "userId") DO NOTHING"#,
        )
        .bind(row_id())
        .bind(&organisation_id)
        .bind(user_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
    } else {
        let organisation_id = row_id();
        sqlx::query(
            r#"INSERT INTO "Organisation" (id, "publicId", name, kind, "ownerUserId", "personalOwnerUserId", status,
                 "defaultPolicyKey", "defaultPolicyRevision", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 'personal', $4, $4, 'active', 'personal-tenancy', 'personal-tenancy-v1', $5, $5)"#,
        )
        .bind(&organisation_id)
        .bind(public_id("org"))
        .bind(personal_organisation_name(
            user.get::<String, _>("email").as_str(),
            user.get::<Option<String>, _>("name").as_deref(),
            user.get::<Option<String>, _>("displayUsername").as_deref(),
        ))
        .bind(user_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"INSERT INTO "Workspace" (id, "publicId", "organisationId", name, status, "isDefault", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 'Personal workspace', 'active', true, $4, $4)"#,
        )
        .bind(row_id())
        .bind(public_id("ws"))
        .bind(&organisation_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"INSERT INTO "Membership" (id, "organisationId", "userId", status, "membershipRole", "policyRevision", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 'active', 'owner', 'personal-tenancy-v1', $4, $4)"#,
        )
        .bind(row_id())
        .bind(&organisation_id)
        .bind(user_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
    }
    let created = find_personal_tenant(&mut *tx, user_id)
        .await?
        .ok_or(TenancyError::MappingIncomplete)?;
    tx.commit().await?;
    Ok(created)
}

/// The Customer 360 `membership` action (`command-transaction.ts`, case
/// `"membership"`), inside the caller's command transaction: one membership
/// of an organisation the customer owns (`Organisation.ownerUserId`) set to
/// `state` (`active`, `suspended` or `removed`), with `suspendedAt` or
/// `removedAt` at the command's `now` and the other cleared. Returns the
/// audit `previous` (`{ membershipId, state }`) and `resulting`.
///
/// Refusals (`Customer360CommandError`): `Customer-owned membership not
/// found.` (404); `Transfer organisation ownership before removing its
/// owner's membership.` (409) when the customer's own membership would leave
/// `active`. A `state` outside the enum is the parse's `ZodError`.
pub async fn change_customer_membership_tx(
    conn: &mut sqlx::PgConnection,
    customer_user_id: &str,
    membership_id: &str,
    state: &str,
    now: chrono::NaiveDateTime,
) -> crate::admin_tx::AdminTxResult<crate::admin_tx::ResourceChange> {
    use crate::admin_tx::{AdminTxError, ErrorClass, ResourceChange};
    if !["active", "suspended", "removed"].contains(&state) {
        return Err(AdminTxError::Validation);
    }
    let Some(membership) = sqlx::query(
        r#"SELECT m.id, m."userId", m.status FROM "Membership" m JOIN "Organisation" o ON o.id = m."organisationId"
           WHERE m.id = $1 AND o."ownerUserId" = $2 LIMIT 1"#,
    )
    .bind(membership_id)
    .bind(customer_user_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Err(AdminTxError::refused(
            ErrorClass::Customer360Command,
            "Customer-owned membership not found.",
            404,
        ));
    };
    let id: String = membership.get("id");
    let previous_state: String = membership.get("status");
    if membership.get::<String, _>("userId") == customer_user_id && state != "active" {
        return Err(AdminTxError::customer360(
            "Transfer organisation ownership before removing its owner's membership.",
        ));
    }
    sqlx::query(
        r#"UPDATE "Membership" SET status = $2, "suspendedAt" = $3, "removedAt" = $4, "updatedAt" = $5 WHERE id = $1"#,
    )
    .bind(&id)
    .bind(state)
    .bind((state == "suspended").then_some(now))
    .bind((state == "removed").then_some(now))
    .bind(crate::time::now())
    .execute(&mut *conn)
    .await?;
    Ok(ResourceChange {
        previous: serde_json::json!({ "membershipId": id, "state": previous_state }),
        resulting: serde_json::json!({ "membershipId": id, "state": state }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_resolve_the_expected_selector() {
        let public = "org_AAAAAAAAAAAAAAAAAAAAAAAA";
        assert_eq!(TenantSelection::Personal.selector(Some("o1")), None);
        assert_eq!(
            TenantSelection::Organisation(OrgSelector::PublicId(public.into()))
                .selector(Some("o1")),
            Some(OrgSelector::PublicId(public.into()))
        );
        assert_eq!(
            TenantSelection::Object.selector(Some("o1")),
            Some(OrgSelector::OrganisationId("o1".into()))
        );
        assert_eq!(
            TenantSelection::Object.selector(Some(public)),
            Some(OrgSelector::PublicId(public.into()))
        );
        assert_eq!(TenantSelection::Object.selector(Some("")), None);
        assert_eq!(TenantSelection::Object.selector(None), None);
    }

    #[test]
    fn browser_selection_comes_only_from_one_wf_org_cookie() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(
            TenantSelection::from_headers(&headers),
            TenantSelection::Personal
        );
        headers.insert(
            axum::http::header::COOKIE,
            "a=1; wf_org=org_AAAAAAAAAAAAAAAAAAAAAAAA".parse().unwrap(),
        );
        assert_eq!(
            TenantSelection::from_headers(&headers),
            TenantSelection::Organisation(OrgSelector::PublicId(
                "org_AAAAAAAAAAAAAAAAAAAAAAAA".into()
            ))
        );
        headers.insert(
            axum::http::header::COOKIE,
            "wf_org=not-an-org".parse().unwrap(),
        );
        assert_eq!(
            TenantSelection::from_headers(&headers),
            TenantSelection::Personal
        );
    }

    #[test]
    fn shared_tenants_list_every_member_object() {
        assert_eq!(owner_filter(false, "u1"), Some("u1"));
        assert_eq!(owner_filter(true, "u1"), None);
    }

    #[test]
    fn organisation_names() {
        assert_eq!(
            personal_organisation_name("a@b.c", Some(" Ada "), None),
            "Ada's organisation"
        );
        assert_eq!(
            personal_organisation_name("a@b.c", Some(" "), Some("ada_l")),
            "ada_l's organisation"
        );
        assert_eq!(
            personal_organisation_name("@b.c", None, None),
            "Personal's organisation"
        );
        assert_eq!(
            personal_organisation_name("ada@b.c", None, None),
            "ada's organisation"
        );
    }
}
