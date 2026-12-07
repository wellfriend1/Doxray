//! Global roles and permissions: `getUserRoles` / `getUserPermissions`
//! (`src/lib/rbac.ts`) and the baseline grant repair `getCurrentUser` runs.

use sqlx::{PgPool, Row};

use crate::ids::row_id;
use crate::time::now;

pub const SYSTEM_ROLES: &[&str] = &[
    "owner",
    "admin",
    "moderator",
    "support",
    "content_manager",
    "billing_admin",
    "ai_admin",
    "ops_viewer",
    "user",
];

pub const SYSTEM_PERMISSIONS: &[&str] = &[
    "admin.access",
    "admin.owner",
    "users.read",
    "users.write",
    "users.roles.manage",
    "users.suspend",
    "plans.read",
    "plans.write",
    "usage.read",
    "usage.write",
    "tools.read",
    "tools.write",
    "tools.override",
    "backend.read",
    "backend.write",
    "ai.read",
    "ai.write",
    "ai.keys.manage",
    "ai.routing.manage",
    "support.read",
    "support.write",
    "support.reply",
    "support.assign",
    "support.departments.manage",
    "support.internal_notes",
    "support.email.forward",
    "support.reports.review",
    "workflow.email.send",
    "workflow.notification.create",
    "workflow.connector.send",
    "workflow.webhook.call",
    "employment.read",
    "employment.write",
    "recruitment.read",
    "recruitment.write",
    "employment.provision",
    "employment.documents.manage",
    "employment.settings.manage",
    "employment.separation.prepare",
    "employment.separation.approve",
    "employment.separation.execute",
    "employment.compensation.read",
    "employment.compensation.write",
    "employment.earnings.approve",
    "employment.payroll.prepare",
    "employment.payroll.release",
    "employment.payouts.manage",
    "employment.budgets.manage",
    "employment.leave.manage",
    "employment.timesheets.manage",
    "employment.benefits.manage",
    "employment.statements.read",
    "employment.statutory.export",
    "employee.mail.manage",
    "employee.tickets.manage",
    "email.read",
    "email.send",
    "email.approve",
    "content.read",
    "content.write",
    "billing.read",
    "billing.write",
    "health.read",
    "logs.read",
    "audit.read",
    "settings.read",
    "settings.write",
];

pub fn is_system_role(name: &str) -> bool {
    SYSTEM_ROLES.contains(&name)
}

/// `getUserRoles`: unexpired grants in assignment order, then the legacy
/// `User.role`, de-duplicated in first-seen order; `user` when none apply.
pub async fn user_roles(pool: &PgPool, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
    let at = now();
    let grants = sqlx::query(
        r#"SELECT r.name FROM "UserRole" ur JOIN "Role" r ON r.id = ur."roleId"
           WHERE ur."userId" = $1 AND (ur."expiresAt" IS NULL OR ur."expiresAt" > $2)
           ORDER BY ur."assignedAt" ASC"#,
    )
    .bind(user_id)
    .bind(at)
    .fetch_all(pool)
    .await?;
    let legacy: Option<String> = sqlx::query_scalar(r#"SELECT role FROM "User" WHERE id = $1"#)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    let mut roles: Vec<String> = Vec::new();
    for name in grants
        .iter()
        .map(|row| row.get::<String, _>("name"))
        .chain(legacy)
    {
        if is_system_role(&name) && !roles.contains(&name) {
            roles.push(name);
        }
    }
    if roles.is_empty() {
        roles.push("user".to_owned());
    }
    Ok(roles)
}

/// `hasRole(userId, roleName, legacyRole)`.
pub async fn has_role(
    pool: &PgPool,
    user_id: &str,
    role: &str,
    legacy_role: Option<&str>,
) -> Result<bool, sqlx::Error> {
    if legacy_role == Some(role) {
        return Ok(true);
    }
    Ok(user_roles(pool, user_id)
        .await?
        .iter()
        .any(|name| name == role))
}

/// `getUserPermissions`. Owners hold every system permission; otherwise the
/// permissions of named non-`user` roles plus any role currently granted.
pub async fn user_permissions(
    pool: &PgPool,
    user_id: &str,
    roles: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    if roles.iter().any(|role| role == "owner") {
        return Ok(SYSTEM_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect());
    }
    let named: Vec<String> = roles
        .iter()
        .filter(|role| *role != "user")
        .cloned()
        .collect();
    let at = now();
    let keys: Vec<String> = sqlx::query_scalar(
        r#"SELECT p.key FROM "RolePermission" rp
           JOIN "Role" r ON r.id = rp."roleId"
           JOIN "Permission" p ON p.id = rp."permissionId"
           WHERE r.name = ANY($2)
              OR EXISTS (SELECT 1 FROM "UserRole" ur WHERE ur."roleId" = r.id AND ur."userId" = $1
                         AND (ur."expiresAt" IS NULL OR ur."expiresAt" > $3))"#,
    )
    .bind(user_id)
    .bind(&named)
    .bind(at)
    .fetch_all(pool)
    .await?;
    let mut permissions: Vec<String> = Vec::new();
    for key in keys {
        if SYSTEM_PERMISSIONS.contains(&key.as_str()) && !permissions.contains(&key) {
            permissions.push(key);
        }
    }
    Ok(permissions)
}

/// `ensureUserBaselineRbac`: grants `user`, plus the legacy role when it is a
/// bootstrap role. Failures are logged, never surfaced, as in TypeScript.
pub async fn ensure_baseline_grants(pool: &PgPool, user_id: &str, legacy_role: &str) {
    ensure_grant(pool, user_id, "user").await;
    if !legacy_role.is_empty() && legacy_role != "user" {
        ensure_grant(pool, user_id, legacy_role).await;
    }
}

async fn ensure_grant(pool: &PgPool, user_id: &str, role_name: &str) {
    if !is_system_role(role_name) {
        return;
    }
    let result = sqlx::query(
        r#"INSERT INTO "UserRole" (id, "userId", "roleId", "assignedAt")
           SELECT $1, $2, r.id, $4 FROM "Role" r WHERE r.name = $3
           ON CONFLICT ("userId", "roleId") DO UPDATE SET "expiresAt" = NULL"#,
    )
    .bind(row_id())
    .bind(user_id)
    .bind(role_name)
    .bind(now())
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::error!(error = %error, "[rbac] Failed to ensure user role grant");
    }
}
