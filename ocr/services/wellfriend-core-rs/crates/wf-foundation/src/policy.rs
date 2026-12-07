//! Canonical tenancy policy: `evaluateUserPolicy` and
//! `evaluateUserPolicyBatch` (`src/backend/application/tenancy/policy-decision.ts`).
//!
//! The refusal precedence, the evaluated relations and the audit event are
//! the TypeScript ones. Every evaluation records one `TenancyAuditEvent`
//! when the subject has a tenant, exactly as TypeScript does.

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::identity::{CurrentUser, read_account_admission};
use crate::ids::{decision_id, public_id, row_id};
use crate::relation::{bounded_relation, bounded_relations};
use crate::tenancy::{
    ActiveTenant, ActiveTenantError, BillingSubject, OrgSelector, PersonalTenant, TenantSelection,
    resolve_active_tenant,
};
use crate::time::now;

pub const POLICY_ACTIONS: &[&str] = &[
    "organisation.read",
    "organisation.manage",
    "workspace.read",
    "workspace.manage",
    "document.create",
    "document.read",
    "document.edit",
    "document.process",
    "document.download",
    "document.view",
    "document.search",
    "document.print",
    "document.annotate",
    "document.annotation.export",
    "document.form.read",
    "document.form.write",
    "document.form.submit",
    "document.template.read",
    "document.template.manage",
    "editor.session.create",
    "editor.session.revoke",
    "workflow.read",
    "workflow.write",
    "workflow.run",
    "workflow.approve",
    "workflow.email.send",
    "workflow.notification.create",
    "workflow.connector.send",
    "workflow.webhook.call",
    "room.read",
    "room.write",
    "room.manage_access",
    "room.document.read",
    "room.document.write",
    "room.analytics.read",
    "room.request.read",
    "room.request.write",
    "room.request.review",
    "room.question.read",
    "room.question.write",
    "room.question.answer",
    "portal.read",
    "portal.write",
    "intelligence.run",
    "intelligence.read",
    "intelligence.review",
    "intelligence.provider.manage",
    "extraction.run",
    "extraction.schema.manage",
    "comparison.run",
    "reconciliation.run",
    "completeness.run",
    "qa.ask",
    "redaction.propose",
    "redaction.apply",
    "risk.read",
    "risk.review",
    "assembly.run",
    "translation.run",
    "case_file.read",
    "case_file.manage",
    "signature_requests.read",
    "signature_requests.write",
    "signature_validation.read",
    "connector.read",
    "connector.manage",
    "connector.import",
    "connector.send",
    "connector.export",
    "mcp.client.manage",
    "mcp.authorize",
    "mcp.invoke",
    "agent.read",
    "agent.manage",
    "agent.run",
    "agent.approve",
    "secure_link.create",
    "secure_link.manage",
    "secure_link.open",
    "viewer.session.create",
    "viewer.session.refresh",
    "storage.read",
    "storage.write",
    "storage.delete",
    "job.read",
    "job.cancel",
    "audit.read",
    "api_key.manage",
    "service_account.manage",
];

/// The actions a `viewer` membership may take (design §2): reads of
/// documents, links, rooms, runs and usage, and opening what it may read; no
/// writes. Every entry is a [`POLICY_ACTIONS`] member (unit test).
pub const VIEWER_ACTIONS: &[&str] = &[
    "organisation.read",
    "workspace.read",
    "document.read",
    "document.download",
    "document.view",
    "document.search",
    "document.print",
    "document.form.read",
    "document.template.read",
    "workflow.read",
    "room.read",
    "room.document.read",
    "room.analytics.read",
    "room.request.read",
    "room.question.read",
    "portal.read",
    "intelligence.read",
    "risk.read",
    "case_file.read",
    "signature_requests.read",
    "signature_validation.read",
    "connector.read",
    "agent.read",
    "secure_link.open",
    "viewer.session.create",
    "viewer.session.refresh",
    "storage.read",
    "job.read",
];

/// Tenant administration a `member` never takes in its organisation: these
/// stay with `owner` and `admin` (design §1, §2 per-surface rules). The
/// organisation's API keys and webhook endpoints (`api_key.manage`), its
/// registered MCP clients, its connector accounts and its AI provider keys
/// are organisation settings.
pub const TENANT_ADMIN_ACTIONS: &[&str] = &[
    "organisation.manage",
    "workspace.manage",
    "service_account.manage",
    "audit.read",
    "api_key.manage",
    "mcp.client.manage",
    "connector.manage",
    "intelligence.provider.manage",
];

/// The role → action table next to [`POLICY_ACTIONS`] (design §2). `owner`
/// and `admin` keep every action (the global-permission checks still apply);
/// `member` loses tenant administration; `viewer` reads only, and so does
/// `billing` (release 6, QF-8501: a Team organisation's billing role reads
/// like a viewer; its Billing and Usage pages are decided in wf-orgs and
/// wf-billing). A role outside these keeps the legacy behaviour (allowed
/// here): the organisation writers store only these five, and personal
/// memberships are `owner`.
pub fn membership_role_allows(role: &str, action: &str) -> bool {
    match role {
        "viewer" | "billing" => VIEWER_ACTIONS.contains(&action),
        "member" => !TENANT_ADMIN_ACTIONS.contains(&action),
        _ => true,
    }
}

/// Platform v2 scopes a `member` key never uses in a shared organisation:
/// the organisation settings of [`TENANT_ADMIN_ACTIONS`] (keys, webhook
/// endpoints, connector accounts) and workflow approval. The MCP role map
/// (`MCP_ROLE_SCOPES` in `src/backend/contracts/mcp.ts`) is the same rule
/// (unit test).
pub const MEMBER_DENIED_SCOPES: &[&str] = &[
    "keys.read",
    "keys.write",
    "webhooks.write",
    "connectors.write",
    "workflows.approve",
];

/// Platform v2 scopes a `viewer` key keeps in a shared organisation: reads
/// only (design §1).
pub const VIEWER_SCOPES: &[&str] = &[
    "mcp.invoke",
    "documents.read",
    "links.read",
    "webhooks.read",
    "workflows.read",
    "resources.read",
    "analytics.read",
    "connectors.read",
    "rooms.read",
    "embeds.read",
];

/// Whether a membership `role` lets an API key (or an MCP grant) of a shared
/// organisation use `scope` (design §2): owners and admins every scope,
/// members all but [`MEMBER_DENIED_SCOPES`], viewers and the billing role
/// (QF-8501) [`VIEWER_SCOPES`]. An
/// unknown role allows nothing. The key holder's current role is read on
/// every request, so a downgrade applies to the next call.
pub fn role_allows_scope(role: &str, scope: &str) -> bool {
    match role {
        "owner" | "admin" => true,
        "member" => !MEMBER_DENIED_SCOPES.contains(&scope),
        "viewer" | "billing" => VIEWER_SCOPES.contains(&scope),
        _ => false,
    }
}

/// `GLOBAL_PERMISSION_BY_ACTION`.
pub fn required_permission(action: &str) -> Option<&'static str> {
    Some(match action {
        "organisation.manage" | "workspace.manage" | "service_account.manage" | "agent.manage" => {
            "users.write"
        }
        "audit.read" => "audit.read",
        "workflow.email.send" => "workflow.email.send",
        "workflow.notification.create" => "workflow.notification.create",
        "workflow.connector.send"
        | "connector.manage"
        | "connector.send"
        | "connector.export"
        | "agent.approve" => "workflow.connector.send",
        "workflow.webhook.call" => "workflow.webhook.call",
        "intelligence.review" | "redaction.apply" | "risk.review" => "ai.write",
        "intelligence.provider.manage" => "ai.keys.manage",
        "mcp.client.manage" => "settings.write",
        _ => return None,
    })
}

pub fn scope_allows(scopes: &[String], action: &str) -> bool {
    scopes.iter().any(|s| s == "*" || s == action)
        || (action == "document.process" && scopes.iter().any(|s| s == "tools:write"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Anonymous,
    Pending,
    Active,
    Blocked,
    Suspended,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Blocked => "blocked",
            Self::Suspended => "suspended",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CurrentAuthorization {
    pub allowed: bool,
    pub profile: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct PolicyInput<'a> {
    pub user: &'a CurrentUser,
    pub action: &'a str,
    pub session_state: SessionState,
    pub object_owner_user_id: Option<&'a str>,
    pub requested_organisation_id: Option<&'a str>,
    pub requested_workspace_id: Option<&'a str>,
    pub api_key_id: Option<&'a str>,
    pub api_key_scopes: &'a [String],
    pub current_authorization: Option<CurrentAuthorization>,
}

impl<'a> PolicyInput<'a> {
    /// A session decision in `tenant`, the request's active tenant: the
    /// requested organisation and workspace are the active ones. Evaluate it
    /// with [`evaluate_active_policy`].
    pub fn active(user: &'a CurrentUser, action: &'a str, tenant: &'a ActiveTenant) -> Self {
        Self::session(user, action, Some(&tenant.tenant))
    }

    pub fn session(
        user: &'a CurrentUser,
        action: &'a str,
        tenant: Option<&'a PersonalTenant>,
    ) -> Self {
        Self {
            user,
            action,
            session_state: SessionState::Active,
            object_owner_user_id: None,
            requested_organisation_id: tenant.map(|t| t.organisation_id.as_str()),
            requested_workspace_id: tenant.map(|t| t.workspace_id.as_str()),
            api_key_id: None,
            api_key_scopes: &[],
            current_authorization: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub decision_id: String,
    pub allowed: bool,
    pub reason: String,
    pub policy_version: &'static str,
    pub required_actions: Vec<String>,
    pub evaluated_relations: Vec<String>,
    pub context_revision: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub id: String,
    pub user_id: Option<String>,
    pub global_role: Option<String>,
    pub permissions: Vec<String>,
    pub api_key_scopes: Vec<String>,
    pub service_account_scopes: Vec<String>,
    pub plan: Option<String>,
    pub tier: Option<String>,
    pub session_state: &'static str,
    pub employment_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantProjection {
    /// A shared organisation (design §2): every member sees its objects.
    #[serde(skip)]
    pub shared: bool,
    pub organisation_id: Option<String>,
    pub organisation_public_id: Option<String>,
    pub organisation_status: Option<String>,
    pub workspace_id: Option<String>,
    pub workspace_public_id: Option<String>,
    pub workspace_status: Option<String>,
    pub membership_id: Option<String>,
    pub membership_status: Option<String>,
    pub membership_role: Option<String>,
    pub policy_revision: String,
}

/// An organisation-owned object acting as its organisation (design §2):
/// its creator is no longer an active member, so the primary owner is the
/// principal for policy and billing, and the creator is kept for audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActingForOrganisation {
    pub creator_user_id: String,
    pub billing_subject: BillingSubject,
}

#[derive(Debug, Clone, Serialize)]
pub struct PolicyDecision {
    pub decision: Decision,
    pub subject: Subject,
    pub tenant: TenantProjection,
    /// Set when the decision acts as the organisation for an object whose
    /// creator left ([`ActingForOrganisation`]).
    #[serde(skip)]
    pub acting_for_organisation: Option<ActingForOrganisation>,
}

impl PolicyDecision {
    pub fn allowed(&self) -> bool {
        self.decision.allowed
    }

    /// The owner a list in this decision's tenant filters by
    /// ([`ActiveTenant::owner_filter`]): the user in the personal tenant,
    /// nobody in a shared organisation.
    pub fn owner_filter<'a>(&self, user_id: &'a str) -> Option<&'a str> {
        crate::tenancy::owner_filter(self.tenant.shared, user_id)
    }
}

/// The invocation-local read snapshot of `readUserPolicyContext`, in the
/// principal's active tenant (design §2).
#[derive(Debug, Clone)]
pub struct PolicySnapshot {
    pub tenant: Option<ActiveTenant>,
    /// The selected organisation refused the principal
    /// (`ORGANISATION_ACCESS_DENIED`): unknown, someone else's, or an
    /// inactive organisation, workspace or membership.
    pub organisation_denied: bool,
    /// QF-9190: the selected organisation is suspended or closed and the
    /// principal is still its active member (`ORGANISATION_SUSPENDED`);
    /// `organisation_denied` is set too, so every refusal applies.
    pub organisation_suspended: bool,
    /// The snapshot is the primary owner's, acting as the organisation for
    /// an object of this creator ([`ActingForOrganisation`]).
    pub on_behalf_of: Option<String>,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    pub employment_active: bool,
    pub account_allowed: bool,
    assignments: Option<Vec<(String, Vec<String>)>>,
}

impl PolicySnapshot {
    /// The snapshot in `user`'s active tenant: its [`TenantSelection`]
    /// resolved for a decision that names `requested_organisation_id`.
    ///
    /// [`TenantSelection`]: crate::tenancy::TenantSelection
    pub async fn read(
        pool: &PgPool,
        user: &CurrentUser,
        requested_organisation_id: Option<&str>,
    ) -> Result<Self, sqlx::Error> {
        // A stored principal acting for an object of its own personal
        // organisation reads exactly the personal snapshot it always did
        // (inactive states included, so the refusal reasons are unchanged).
        if user.tenant_selection == crate::tenancy::TenantSelection::Object
            && let Some(requested) = requested_organisation_id.filter(|v| !v.is_empty())
        {
            let personal = crate::tenancy::find_personal_tenant(pool, &user.id).await?;
            if let Some(personal) = personal
                .filter(|t| t.organisation_id == requested || t.organisation_public_id == requested)
            {
                let tenant = ActiveTenant::personal(&user.id, personal);
                return Self::read_in(pool, &user.id, Some(tenant)).await;
            }
        }
        let selector = user.tenant_selection.selector(requested_organisation_id);
        match resolve_active_tenant(pool, &user.id, selector.as_ref()).await {
            Ok(tenant) => Self::read_in(pool, &user.id, tenant).await,
            Err(denied @ (ActiveTenantError::AccessDenied | ActiveTenantError::Suspended)) => {
                let mut snapshot = Self::read_in(pool, &user.id, None).await?;
                snapshot.organisation_denied = true;
                snapshot.organisation_suspended = matches!(denied, ActiveTenantError::Suspended);
                Ok(snapshot)
            }
            Err(ActiveTenantError::Database(error)) => Err(error),
        }
    }

    /// The snapshot with an already-resolved tenant (the request's active
    /// tenant).
    pub async fn read_in(
        pool: &PgPool,
        user_id: &str,
        tenant: Option<ActiveTenant>,
    ) -> Result<Self, sqlx::Error> {
        let roles = crate::rbac::user_roles(pool, user_id).await?;
        let permissions = crate::rbac::user_permissions(pool, user_id, &roles).await?;
        let employment_active: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM "EmployeeProfile" WHERE "userId" = $1 AND status = 'active' AND "workspaceActivatedAt" IS NOT NULL)"#,
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?;
        let account_allowed = read_account_admission(pool, user_id).await?.is_some();
        Ok(Self {
            tenant,
            organisation_denied: false,
            organisation_suspended: false,
            on_behalf_of: None,
            roles,
            permissions,
            employment_active,
            account_allowed,
            assignments: None,
        })
    }

    async fn assignments(
        &mut self,
        pool: &PgPool,
        user_id: &str,
    ) -> Result<&[(String, Vec<String>)], sqlx::Error> {
        if self.assignments.is_none() {
            let loaded = match &self.tenant {
                None => Vec::new(),
                Some(tenant) => {
                    let rows = sqlx::query(
                        r#"SELECT a.id, r.name, COALESCE(array_agg(p.key) FILTER (WHERE p.key IS NOT NULL), '{}') AS keys
                           FROM "ScopedRoleAssignment" a
                           JOIN "Role" r ON r.id = a."roleId"
                           LEFT JOIN "RolePermission" rp ON rp."roleId" = r.id
                           LEFT JOIN "Permission" p ON p.id = rp."permissionId"
                           WHERE a."userId" = $1 AND a."organisationId" = $2
                             AND (a."workspaceId" IS NULL OR a."workspaceId" = $3)
                             AND a.status = 'active' AND a."revokedAt" IS NULL
                             AND (a."expiresAt" IS NULL OR a."expiresAt" > $4)
                           GROUP BY a.id, r.name ORDER BY a.id"#,
                    )
                    .bind(user_id)
                    .bind(&tenant.organisation_id)
                    .bind(&tenant.workspace_id)
                    .bind(now())
                    .fetch_all(pool)
                    .await?;
                    rows.into_iter()
                        .map(|row| {
                            (
                                row.get::<String, _>("name"),
                                row.get::<Vec<String>, _>("keys"),
                            )
                        })
                        .collect()
                }
            };
            self.assignments = Some(loaded);
        }
        Ok(self.assignments.as_deref().unwrap_or_default())
    }
}

/// `evaluateUserPolicy`, in the principal's active tenant (design §2): the
/// personal tenant for a session without a `wf_org` selector (exactly as
/// before), the selected organisation for a session or key bound to one, the
/// object's organisation for a stored principal acting for an object.
pub async fn evaluate_user_policy(
    pool: &PgPool,
    input: PolicyInput<'_>,
) -> Result<PolicyDecision, sqlx::Error> {
    let mut snapshot =
        PolicySnapshot::read(pool, input.user, input.requested_organisation_id).await?;
    if snapshot.organisation_denied
        && let Some((owner, tenant)) =
            organisation_principal(pool, input.user, input.requested_organisation_id).await?
    {
        let mut acting = PolicySnapshot::read_in(pool, &owner.id, Some(tenant)).await?;
        acting.on_behalf_of = Some(input.user.id.clone());
        let input = PolicyInput {
            user: &owner,
            ..input
        };
        return evaluate_with_snapshot(pool, input, &mut acting).await;
    }
    evaluate_with_snapshot(pool, input, &mut snapshot).await
}

/// The principal an organisation-owned object acts as once its creator is no
/// longer an active member (design §2, QF-2226): the primary owner of the
/// shared organisation the decision names, in that organisation. Only a
/// stored principal acting for an object (`TenantSelection::Object`) falls
/// back. Sessions, API keys and MCP grants never do (credentials belong to
/// the person), and neither do personal objects (no shared organisation) or
/// an organisation that is itself inactive (the owner is refused too).
pub async fn organisation_principal(
    pool: &PgPool,
    user: &CurrentUser,
    requested_organisation_id: Option<&str>,
) -> Result<Option<(CurrentUser, ActiveTenant)>, sqlx::Error> {
    if user.tenant_selection != TenantSelection::Object {
        return Ok(None);
    }
    let Some(requested) = requested_organisation_id.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let owner: Option<String> = sqlx::query_scalar(
        r#"SELECT "ownerUserId" FROM "Organisation"
           WHERE (id = $1 OR "publicId" = $1) AND kind = 'shared' AND "personalOwnerUserId" IS NULL AND status = 'active'"#,
    )
    .bind(requested)
    .fetch_optional(pool)
    .await?
    .flatten();
    let Some(owner_id) = owner.filter(|owner| *owner != user.id) else {
        return Ok(None);
    };
    let Some(owner) = crate::identity::stored_user(pool, &owner_id).await? else {
        return Ok(None);
    };
    let selector = OrgSelector::named(requested);
    match resolve_active_tenant(pool, &owner.id, Some(&selector)).await {
        Ok(Some(tenant)) if tenant.is_shared() => Ok(Some((
            owner.with_tenant_selection(TenantSelection::Organisation(selector)),
            tenant,
        ))),
        Ok(_) | Err(ActiveTenantError::AccessDenied | ActiveTenantError::Suspended) => Ok(None),
        Err(ActiveTenantError::Database(error)) => Err(error),
    }
}

/// [`evaluate_user_policy`] in the request's active tenant (design §2): the
/// tenant, its membership role and its status come from `tenant`, not from
/// the personal organisation. With the personal tenant this is exactly
/// [`evaluate_user_policy`].
pub async fn evaluate_active_policy(
    pool: &PgPool,
    input: PolicyInput<'_>,
    tenant: &ActiveTenant,
) -> Result<PolicyDecision, sqlx::Error> {
    let mut snapshot = PolicySnapshot::read_in(pool, &input.user.id, Some(tenant.clone())).await?;
    evaluate_with_snapshot(pool, input, &mut snapshot).await
}

/// [`evaluate_user_policy_batch`] in the request's active tenant.
pub async fn evaluate_active_policy_batch(
    pool: &PgPool,
    input: PolicyInput<'_>,
    tenant: &ActiveTenant,
    actions: &[&str],
) -> Result<Vec<PolicyDecision>, sqlx::Error> {
    if actions.is_empty() {
        return Ok(Vec::new());
    }
    let mut snapshot = PolicySnapshot::read_in(pool, &input.user.id, Some(tenant.clone())).await?;
    let mut decisions = Vec::with_capacity(actions.len());
    for action in actions {
        let mut each = input.clone();
        each.action = action;
        decisions.push(evaluate_with_snapshot(pool, each, &mut snapshot).await?);
    }
    Ok(decisions)
}

/// `evaluateUserPolicyBatch`: one snapshot, one decision and audit per action.
pub async fn evaluate_user_policy_batch(
    pool: &PgPool,
    input: PolicyInput<'_>,
    actions: &[&str],
) -> Result<Vec<PolicyDecision>, sqlx::Error> {
    if actions.is_empty() {
        return Ok(Vec::new());
    }
    let mut snapshot =
        PolicySnapshot::read(pool, input.user, input.requested_organisation_id).await?;
    let mut decisions = Vec::with_capacity(actions.len());
    if snapshot.organisation_denied
        && let Some((owner, tenant)) =
            organisation_principal(pool, input.user, input.requested_organisation_id).await?
    {
        let mut acting = PolicySnapshot::read_in(pool, &owner.id, Some(tenant)).await?;
        acting.on_behalf_of = Some(input.user.id.clone());
        for action in actions {
            let each = PolicyInput {
                user: &owner,
                action,
                ..input.clone()
            };
            decisions.push(evaluate_with_snapshot(pool, each, &mut acting).await?);
        }
        return Ok(decisions);
    }
    for action in actions {
        let mut each = input.clone();
        each.action = action;
        decisions.push(evaluate_with_snapshot(pool, each, &mut snapshot).await?);
    }
    Ok(decisions)
}

pub async fn evaluate_with_snapshot(
    pool: &PgPool,
    input: PolicyInput<'_>,
    snapshot: &mut PolicySnapshot,
) -> Result<PolicyDecision, sqlx::Error> {
    assert!(
        POLICY_ACTIONS.contains(&input.action),
        "unknown policy action {}",
        input.action
    );
    let user = input.user;
    let api_key_id = input.api_key_id.filter(|id| !id.is_empty());
    let subject = Subject {
        kind: if api_key_id.is_some() {
            "api_key"
        } else {
            "user"
        },
        id: api_key_id.unwrap_or(&user.id).to_owned(),
        user_id: Some(user.id.clone()),
        global_role: Some(user.role.clone()),
        permissions: snapshot.permissions.clone(),
        api_key_scopes: input.api_key_scopes.to_vec(),
        service_account_scopes: Vec::new(),
        plan: Some(user.plan.clone()),
        tier: Some(user.developer_plan.clone()),
        session_state: input.session_state.as_str(),
        employment_active: snapshot.employment_active,
    };
    let shared = snapshot
        .tenant
        .as_ref()
        .is_some_and(ActiveTenant::is_shared);
    let tenant: Option<PersonalTenant> = snapshot.tenant.as_ref().map(|t| t.tenant.clone());
    let membership_role = tenant
        .as_ref()
        .map_or("none", |t| t.membership_role.as_str())
        .to_owned();
    let tenant_admin = matches!(membership_role.as_str(), "owner" | "admin");
    let mut relations = bounded_relations("global_role", &snapshot.roles, "user");
    relations.extend(bounded_relations(
        "permission",
        &snapshot.permissions,
        "none",
    ));
    relations.push(bounded_relation("membership_role", &membership_role));
    relations.push(bounded_relation("session", input.session_state.as_str()));
    relations.push(bounded_relation(
        "employment",
        if snapshot.employment_active {
            "active"
        } else {
            "none"
        },
    ));
    relations.push(bounded_relation(
        "authorization_profile",
        input
            .current_authorization
            .as_ref()
            .map_or("existing-route-enforcement", |a| a.profile.as_str()),
    ));
    let mut required_actions = Vec::new();
    let has_role = |role: &str| snapshot.roles.iter().any(|r| r == role);
    let (owner, admin) = (has_role("owner"), has_role("admin"));

    let mut refusal: Option<String> = None;
    if let Some(prior) = input.current_authorization.as_ref().filter(|a| !a.allowed) {
        refusal = Some(prior.reason.clone());
    } else if input.session_state != SessionState::Active {
        refusal = Some(format!(
            "SESSION_{}",
            input.session_state.as_str().to_uppercase()
        ));
        required_actions.push("complete_session_assurance".to_owned());
    } else if !snapshot.account_allowed || user.banned || user.suspended {
        refusal = Some("ACCOUNT_BLOCKED".into());
    } else if snapshot.organisation_suspended {
        refusal = Some(crate::tenancy::ORGANISATION_SUSPENDED.into());
    } else if snapshot.organisation_denied {
        refusal = Some("ORGANISATION_ACCESS_DENIED".into());
    } else if let Some(t) = &tenant {
        let requested_org = input.requested_organisation_id.filter(|v| !v.is_empty());
        let requested_ws = input.requested_workspace_id.filter(|v| !v.is_empty());
        if t.organisation_status != "active"
            || t.workspace_status != "active"
            || t.membership_status != "active"
        {
            refusal = Some("TENANT_MEMBERSHIP_INACTIVE".into());
        } else if requested_org
            .is_some_and(|id| id != t.organisation_id && id != t.organisation_public_id)
        {
            refusal = Some("CROSS_ORGANISATION_FORBIDDEN".into());
        } else if requested_ws.is_some_and(|id| id != t.workspace_id && id != t.workspace_public_id)
        {
            refusal = Some("CROSS_WORKSPACE_FORBIDDEN".into());
        } else if !membership_role_allows(&membership_role, input.action) {
            refusal = Some("ORGANISATION_ROLE_FORBIDDEN".into());
        } else if !shared
            && input
                .object_owner_user_id
                .is_some_and(|owner_id| !owner_id.is_empty() && owner_id != user.id)
            && !owner
            && !admin
        {
            // A shared organisation's objects belong to the organisation: the
            // membership role above decides there, not the creator.
            refusal = Some("OBJECT_OWNERSHIP_REQUIRED".into());
        } else if api_key_id.is_some() && !scope_allows(input.api_key_scopes, input.action) {
            refusal = Some("API_KEY_SCOPE_MISMATCH".into());
        } else if let Some(permission) = required_permission(input.action)
            && !owner
            && !tenant_admin
            && !snapshot.permissions.iter().any(|p| p == permission)
        {
            let assignments = snapshot.assignments(pool, &user.id).await?;
            let names: Vec<String> = assignments.iter().map(|(name, _)| name.clone()).collect();
            relations.extend(bounded_relations("scoped_role", &names, "none"));
            if !assignments
                .iter()
                .any(|(_, keys)| keys.iter().any(|k| k == permission))
            {
                refusal = Some("PERMISSION_REQUIRED".into());
            }
        }
    } else {
        refusal = Some("TENANT_CONTEXT_REQUIRED".into());
        required_actions.push("repair_personal_tenancy".to_owned());
    }

    let policy_revision = tenant.as_ref().map_or_else(
        || "personal-tenancy-v1".to_owned(),
        |t| t.policy_revision.clone(),
    );
    let decision = Decision {
        decision_id: decision_id(),
        allowed: refusal.is_none(),
        reason: refusal.unwrap_or_else(|| "CURRENT_ENFORCEMENT_ALLOWED".into()),
        policy_version: "pol_v1",
        required_actions,
        evaluated_relations: relations,
        context_revision: policy_revision.clone(),
    };
    let acting_for_organisation = snapshot.on_behalf_of.as_ref().and_then(|creator| {
        snapshot.tenant.as_ref().map(|t| ActingForOrganisation {
            creator_user_id: creator.clone(),
            billing_subject: t.billing_subject.clone(),
        })
    });
    let result = PolicyDecision {
        acting_for_organisation,
        decision,
        subject,
        tenant: TenantProjection {
            shared,
            organisation_id: tenant.as_ref().map(|t| t.organisation_id.clone()),
            organisation_public_id: tenant.as_ref().map(|t| t.organisation_public_id.clone()),
            organisation_status: tenant.as_ref().map(|t| t.organisation_status.clone()),
            workspace_id: tenant.as_ref().map(|t| t.workspace_id.clone()),
            workspace_public_id: tenant.as_ref().map(|t| t.workspace_public_id.clone()),
            workspace_status: tenant.as_ref().map(|t| t.workspace_status.clone()),
            membership_id: tenant.as_ref().map(|t| t.membership_id.clone()),
            membership_status: tenant.as_ref().map(|t| t.membership_status.clone()),
            membership_role: tenant.as_ref().map(|t| t.membership_role.clone()),
            policy_revision,
        },
    };
    audit_decision(pool, &result, input.action).await?;
    Ok(result)
}

/// `recordPolicyDecisionAudit`.
async fn audit_decision(
    pool: &PgPool,
    policy: &PolicyDecision,
    action: &str,
) -> Result<(), sqlx::Error> {
    let Some(organisation_id) = &policy.tenant.organisation_id else {
        return Ok(());
    };
    let mut metadata: Value = json!({
        "subjectType": policy.subject.kind,
        "subjectId": policy.subject.id,
        "allowed": policy.decision.allowed,
        "reason": policy.decision.reason,
        "requiredActions": policy.decision.required_actions,
        "evaluatedRelations": policy.decision.evaluated_relations,
    });
    // Acting as the organisation: the original creator stays on the record,
    // with the billing subject the action is charged to (design §2).
    if let (Some(acting), Some(fields)) =
        (&policy.acting_for_organisation, metadata.as_object_mut())
    {
        fields.insert("actingFor".into(), json!("organisation"));
        fields.insert("onBehalfOfUserId".into(), json!(acting.creator_user_id));
        fields.insert(
            "billingSubjectUserId".into(),
            json!(acting.billing_subject.user_id),
        );
        fields.insert(
            "billingSubjectSource".into(),
            serde_json::to_value(acting.billing_subject.source).unwrap_or(Value::Null),
        );
    }
    sqlx::query(
        r#"INSERT INTO "TenancyAuditEvent" (id, "publicId", "organisationId", "workspaceId", "actorUserId", "decisionId",
             "eventType", "objectType", "objectId", "policyRevision", metadata, "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, 'policy_decision_evaluated', 'policy_action', $7, $8, $9, $10)"#,
    )
    .bind(row_id())
    .bind(public_id("aud"))
    .bind(organisation_id)
    .bind(&policy.tenant.workspace_id)
    .bind(&policy.subject.user_id)
    .bind(&policy.decision.decision_id)
    .bind(action)
    .bind(&policy.decision.context_revision)
    .bind(metadata)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_tables_name_only_known_actions() {
        for action in VIEWER_ACTIONS.iter().chain(TENANT_ADMIN_ACTIONS) {
            assert!(POLICY_ACTIONS.contains(action), "{action}");
        }
        for action in VIEWER_ACTIONS {
            for verb in [
                ".write", ".manage", ".create", ".edit", ".process", ".delete", ".run", ".send",
            ] {
                assert!(
                    !action.ends_with(verb) || *action == "viewer.session.create",
                    "viewer action {action} is a write"
                );
            }
        }
    }

    #[test]
    fn organisation_settings_are_owner_and_admin_only() {
        for action in [
            "api_key.manage",
            "mcp.client.manage",
            "connector.manage",
            "intelligence.provider.manage",
            "organisation.manage",
            "audit.read",
        ] {
            assert!(membership_role_allows("owner", action), "{action}");
            assert!(membership_role_allows("admin", action), "{action}");
            assert!(!membership_role_allows("member", action), "{action}");
            assert!(!membership_role_allows("viewer", action), "{action}");
        }
        // Members use the organisation's resources.
        for action in [
            "document.create",
            "document.process",
            "secure_link.create",
            "room.write",
            "workflow.run",
            "connector.send",
            "mcp.authorize",
        ] {
            assert!(membership_role_allows("member", action), "{action}");
            assert!(!membership_role_allows("viewer", action), "{action}");
        }
    }

    /// The quoted strings of the `role` entry of `MCP_ROLE_SCOPES`.
    fn ts_role_scopes(source: &str, role: &str) -> Vec<String> {
        let block = &source[source
            .find("export const MCP_ROLE_SCOPES")
            .expect("MCP_ROLE_SCOPES")..];
        let start = block.find(&format!("{role}:")).expect("role entry");
        let open = start + block[start..].find('[').expect("array");
        let close = open + block[open..].find(']').expect("array end");
        block[open + 1..close]
            .split(',')
            .map(|item| item.trim().trim_matches('"').to_owned())
            .filter(|item| !item.is_empty())
            .collect()
    }

    #[test]
    fn key_scopes_follow_the_mcp_role_map() {
        let source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../src/backend/contracts/mcp.ts"
        ))
        .expect("mcp contract");
        let all = ts_role_scopes(&source, "owner");
        for role in ["owner", "admin", "member", "viewer", "billing"] {
            let allowed = ts_role_scopes(&source, role);
            for scope in &all {
                assert_eq!(
                    role_allows_scope(role, scope),
                    allowed.contains(scope),
                    "{role} {scope}"
                );
            }
        }
        // The Share scopes outside the MCP vocabulary.
        assert!(role_allows_scope("member", "rooms.write"));
        assert!(role_allows_scope("viewer", "rooms.read"));
        assert!(!role_allows_scope("viewer", "rooms.write"));
        assert!(!role_allows_scope("viewer", "embeds.write"));
        assert!(!role_allows_scope("guest", "documents.read"));
    }

    #[test]
    fn roles_map_to_actions() {
        for action in POLICY_ACTIONS {
            assert!(membership_role_allows("owner", action));
            assert!(membership_role_allows("admin", action));
            assert_eq!(
                membership_role_allows("member", action),
                !TENANT_ADMIN_ACTIONS.contains(action)
            );
            assert_eq!(
                membership_role_allows("viewer", action),
                VIEWER_ACTIONS.contains(action)
            );
            assert_eq!(
                membership_role_allows("billing", action),
                VIEWER_ACTIONS.contains(action)
            );
        }
        assert!(!membership_role_allows("viewer", "document.edit"));
        assert!(!membership_role_allows("viewer", "document.process"));
        assert!(membership_role_allows("viewer", "document.read"));
        assert!(!membership_role_allows("member", "organisation.manage"));
    }
}
