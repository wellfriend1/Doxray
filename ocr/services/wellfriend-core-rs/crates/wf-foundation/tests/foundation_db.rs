//! Database-backed checks of the base layer against the canonical Prisma
//! schema. They run when `WF_CORE_TEST_DATABASE_URL` names a disposable
//! database materialised with `prisma db push` and the deletion guards
//! (`scripts/apply-deletion-admission-guards.mjs`); otherwise they are skipped.

use axum::http::{HeaderMap, HeaderValue, Method};
use sqlx::PgPool;
use wf_foundation::cache::Cache;
use wf_foundation::config::Config;
use wf_foundation::identity::AssuranceOptions;
use wf_foundation::policy::{PolicyInput, evaluate_user_policy};
use wf_foundation::request::{Ctx, FullAuthFailure};
use wf_foundation::session::SessionCredentials;
use wf_foundation::state::AppState;
use wf_foundation::tenancy::find_personal_tenant;
use wf_foundation::transport::{TransportFacts, TransportKey};

const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

async fn pool() -> Option<PgPool> {
    let url = std::env::var("WF_CORE_TEST_DATABASE_URL").ok()?;
    Some(PgPool::connect(&url).await.expect("test database"))
}

fn state(pool: PgPool) -> AppState {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        database_url: String::new(),
        database_max_connections: 4,
        redis_url: None,
        credentials: SessionCredentials::new(true, SECRET).unwrap(),
        transport_key: TransportKey::new(SECRET).unwrap(),
        test_mode: true,
    };
    AppState::from_parts(config, pool, Cache::disabled())
}

fn unique(label: &str) -> String {
    format!("{label}{}", wf_foundation::ids::row_id())
}

struct Fixture {
    user_id: String,
    token: String,
}

async fn seed_user(pool: &PgPool, email: &str, configure: &str) -> Fixture {
    let user_id = unique("u");
    let token = unique("tok_").replace('-', "_");
    sqlx::query(
        r#"INSERT INTO "User" (id, email, "emailVerified", "loginOtpRequired", "updatedAt", "termsAgreedAt", "termsVersion", "privacyAgreedAt", "privacyVersion")
           VALUES ($1, $2, true, false, now(), now(), '2026-10-27', now(), '2026-10-27')"#,
    )
    .bind(&user_id)
    .bind(email)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "session" (id, token, "userId", "expiresAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, now() + interval '1 day', now(), now())"#,
    )
    .bind(unique("s"))
    .bind(&token)
    .bind(&user_id)
    .execute(pool)
    .await
    .unwrap();
    if !configure.is_empty() {
        sqlx::query(&format!(r#"UPDATE "User" SET {configure} WHERE id = $1"#))
            .bind(&user_id)
            .execute(pool)
            .await
            .unwrap();
    }
    Fixture { user_id, token }
}

fn ctx(state: &AppState, token: &str, client_ip: Option<&str>) -> Ctx {
    let credentials = SessionCredentials::new(true, SECRET).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        "cookie",
        HeaderValue::from_str(&format!(
            "{}={}",
            credentials.cookie_name(),
            credentials.sign(token)
        ))
        .unwrap(),
    );
    headers.insert("user-agent", HeaderValue::from_static("fixture-agent"));
    Ctx {
        state: state.clone(),
        headers,
        method: Method::GET,
        path_and_query: "/fixture".into(),
        reference_id: "fixture_reference".into(),
        facts: TransportFacts {
            public_origin: Some("https://documents.wellfriend.dev".into()),
            client_ip: client_ip.map(str::to_owned),
            method: "GET".into(),
            path: "/fixture".into(),
            production: true,
        },
    }
}

fn email(label: &str) -> String {
    format!("{}@example.test", unique(label).to_lowercase())
}

#[tokio::test]
async fn signed_in_user_gets_a_personal_tenant_and_an_audited_decision() {
    let Some(pool) = pool().await else { return };
    let state = state(pool.clone());
    let fixture = seed_user(&pool, &email("ok"), "").await;
    let ctx = ctx(&state, &fixture.token, None);

    let user = ctx
        .current_user(AssuranceOptions::default())
        .await
        .unwrap()
        .expect("signed in");
    assert_eq!(user.id, fixture.user_id);
    assert!(wf_foundation::ids::is_valid_public_user_id(
        &user.public_user_id
    ));
    let tenant = find_personal_tenant(&pool, &user.id)
        .await
        .unwrap()
        .expect("personal tenancy was repaired");
    assert_eq!(tenant.membership_role, "owner");

    let context = ctx
        .document_context("document.read")
        .await
        .unwrap()
        .expect("allowed");
    assert_eq!(
        context.policy.decision.reason,
        "CURRENT_ENFORCEMENT_ALLOWED"
    );
    let audits: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM "TenancyAuditEvent" WHERE "decisionId" = $1 AND "eventType" = 'policy_decision_evaluated'"#,
    )
    .bind(&context.policy.decision.decision_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audits, 1);
    assert!(ctx.require_api_auth().await.is_ok());
}

#[tokio::test]
async fn forged_expired_or_blocked_sessions_are_unauthenticated() {
    let Some(pool) = pool().await else { return };
    let state = state(pool.clone());

    let expired = seed_user(&pool, &email("exp"), "").await;
    sqlx::query(
        r#"UPDATE "session" SET "expiresAt" = now() - interval '1 minute' WHERE token = wellfriend_stored_token($1)"#,
    )
    .bind(&expired.token)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        ctx(&state, &expired.token, None)
            .current_user(AssuranceOptions::default())
            .await
            .unwrap()
            .is_none()
    );

    let banned = seed_user(&pool, &email("ban"), "banned = true").await;
    let banned_ctx = ctx(&state, &banned.token, None);
    assert!(
        banned_ctx
            .current_user(AssuranceOptions::default())
            .await
            .unwrap()
            .is_none()
    );
    let refusal = banned_ctx.require_api_auth().await.unwrap_err();
    assert_eq!(refusal.http_status(), 401);
    assert_eq!(refusal.definition().code, "AUTH_REQUIRED");

    let deleted = seed_user(&pool, &email("del"), r#""deletionRequestedAt" = now()"#).await;
    assert!(
        ctx(&state, &deleted.token, None)
            .current_user(AssuranceOptions::default())
            .await
            .unwrap()
            .is_none()
    );

    let reserved = seed_user(
        &pool,
        &format!("{}@wellfriend.dev", unique("staff").to_lowercase()),
        "",
    )
    .await;
    assert!(
        ctx(&state, &reserved.token, None)
            .current_user(AssuranceOptions::default())
            .await
            .unwrap()
            .is_none()
    );

    let mut forged = ctx(&state, &unique("never"), None);
    forged.headers.insert(
        "cookie",
        HeaderValue::from_static("__Secure-better-auth.session_token=abc.def"),
    );
    assert!(
        forged
            .current_user(AssuranceOptions::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn assurance_legal_and_moderation_gates_keep_their_codes() {
    let Some(pool) = pool().await else { return };
    let state = state(pool.clone());

    let otp = seed_user(&pool, &email("otp"), r#""loginOtpRequired" = true"#).await;
    let otp_ctx = ctx(&state, &otp.token, None);
    assert!(matches!(
        otp_ctx.full_auth().await.unwrap(),
        Err(FullAuthFailure::OtpPending)
    ));
    assert_eq!(
        otp_ctx
            .require_api_auth()
            .await
            .unwrap_err()
            .definition()
            .code,
        "LOGIN_OTP_REQUIRED"
    );
    assert!(
        otp_ctx
            .document_context("document.read")
            .await
            .unwrap()
            .is_none()
    );

    let legal = seed_user(&pool, &email("legal"), r#""termsVersion" = 'old'"#).await;
    let legal_error = ctx(&state, &legal.token, None)
        .require_api_auth()
        .await
        .unwrap_err();
    assert_eq!(
        (
            legal_error.definition().code.as_str(),
            legal_error.http_status()
        ),
        ("LEGAL_ACCEPTANCE_REQUIRED", 428)
    );

    let banned_ip = seed_user(&pool, &email("ip"), "").await;
    sqlx::query(r#"INSERT INTO "UserIpBan" (id, "userId", "ipAddress", reason) VALUES ($1, $2, '203.0.113.9', 'fixture')"#)
        .bind(unique("ipb"))
        .bind(&banned_ip.user_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        ctx(&state, &banned_ip.token, None)
            .require_api_auth()
            .await
            .is_ok()
    );
    let blocked = ctx(&state, &banned_ip.token, Some("203.0.113.9"))
        .require_api_auth()
        .await
        .unwrap_err();
    assert_eq!(
        (blocked.definition().code.as_str(), blocked.http_status()),
        ("ACCOUNT_BLOCKED", 403)
    );
}

#[tokio::test]
async fn policy_refusal_precedence() {
    let Some(pool) = pool().await else { return };
    let state = state(pool.clone());
    let fixture = seed_user(&pool, &email("pol"), "").await;
    let ctx = ctx(&state, &fixture.token, None);
    let user = ctx
        .current_user(AssuranceOptions::default())
        .await
        .unwrap()
        .unwrap();
    let tenant = find_personal_tenant(&pool, &user.id)
        .await
        .unwrap()
        .unwrap();

    let mut cross = PolicyInput::session(&user, "document.read", Some(&tenant));
    cross.requested_workspace_id = Some("ws_someone_else");
    assert_eq!(
        evaluate_user_policy(&pool, cross)
            .await
            .unwrap()
            .decision
            .reason,
        "CROSS_WORKSPACE_FORBIDDEN"
    );

    let mut public_ids = PolicyInput::session(&user, "document.read", Some(&tenant));
    public_ids.requested_organisation_id = Some(&tenant.organisation_public_id);
    public_ids.requested_workspace_id = Some(&tenant.workspace_public_id);
    assert!(
        evaluate_user_policy(&pool, public_ids)
            .await
            .unwrap()
            .allowed()
    );

    let mut foreign = PolicyInput::session(&user, "document.read", Some(&tenant));
    foreign.object_owner_user_id = Some("someone-else");
    assert_eq!(
        evaluate_user_policy(&pool, foreign)
            .await
            .unwrap()
            .decision
            .reason,
        "OBJECT_OWNERSHIP_REQUIRED"
    );

    let scopes = vec!["document.read".to_owned()];
    let mut api_key = PolicyInput::session(&user, "document.edit", Some(&tenant));
    api_key.api_key_id = Some("key_1");
    api_key.api_key_scopes = &scopes;
    let decision = evaluate_user_policy(&pool, api_key).await.unwrap();
    assert_eq!(
        (decision.decision.reason.as_str(), decision.subject.kind),
        ("API_KEY_SCOPE_MISMATCH", "api_key")
    );

    // A tenant owner holds permission-gated actions; a plain member does not.
    // (`connector.manage` became owner/admin-only by role, QF-2222, so the
    // permission path is exercised with the member action `connector.send`.)
    assert!(
        evaluate_user_policy(
            &pool,
            PolicyInput::session(&user, "connector.send", Some(&tenant))
        )
        .await
        .unwrap()
        .allowed()
    );
    sqlx::query(r#"UPDATE "Membership" SET "membershipRole" = 'member' WHERE id = $1"#)
        .bind(&tenant.membership_id)
        .execute(&pool)
        .await
        .unwrap();
    let member = find_personal_tenant(&pool, &user.id)
        .await
        .unwrap()
        .unwrap();
    let decision = evaluate_user_policy(
        &pool,
        PolicyInput::session(&user, "connector.send", Some(&member)),
    )
    .await
    .unwrap();
    assert_eq!(decision.decision.reason, "PERMISSION_REQUIRED");
    assert!(
        decision
            .decision
            .evaluated_relations
            .contains(&"scoped_role:none".to_owned())
    );

    sqlx::query(r#"UPDATE "Membership" SET status = 'suspended' WHERE id = $1"#)
        .bind(&tenant.membership_id)
        .execute(&pool)
        .await
        .unwrap();
    let decision = evaluate_user_policy(
        &pool,
        PolicyInput::session(&user, "document.read", Some(&member)),
    )
    .await
    .unwrap();
    assert_eq!(decision.decision.reason, "TENANT_MEMBERSHIP_INACTIVE");
}

#[tokio::test]
async fn concurrent_tenancy_repair_creates_one_tenant() {
    let Some(pool) = pool().await else { return };
    let fixture = seed_user(&pool, &email("race"), "").await;
    let tasks: Vec<_> = (0..6)
        .map(|_| {
            let pool = pool.clone();
            let user_id = fixture.user_id.clone();
            tokio::spawn(async move {
                wf_foundation::tenancy::ensure_personal_tenant(&pool, &user_id)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut tenants = Vec::new();
    for task in tasks {
        tenants.push(task.await.unwrap());
    }
    assert!(tenants.windows(2).all(|pair| pair[0] == pair[1]));
    let organisations: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM "Organisation" WHERE "personalOwnerUserId" = $1"#,
    )
    .bind(&fixture.user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(organisations, 1);
}
