//! The Customer 360 writers `wf-foundation` exports to Session 3's command
//! transaction (RC2-23): `tenancy::change_customer_membership_tx` and
//! `canonical_object::retention::extend_customer_retention_tx`. Success,
//! the version race and every refusal, each inside a transaction the test
//! rolls back (the race commits its fixture first). The TypeScript parity of
//! the same writes is `wf-documents/tests/admin_tx_parity.rs`.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

#[path = "support/customer_fixture.rs"]
mod fixture;

use std::time::Duration;

use chrono::NaiveDateTime;
use fixture::*;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use wf_foundation::admin_tx::{AdminTxError, ErrorClass};
use wf_foundation::canonical_object::retention::extend_customer_retention_tx;
use wf_foundation::tenancy::change_customer_membership_tx;
use wf_foundation::time::{iso, now};

async fn pool() -> Option<PgPool> {
    let url = std::env::var("WF_CORE_TEST_DATABASE_URL").ok()?;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .connect(&url)
        .await
        .ok()
}

fn refusal(error: AdminTxError) -> (u16, &'static str) {
    match error {
        AdminTxError::Refused {
            class: ErrorClass::Customer360Command,
            message,
            status,
            ..
        } => (status, message),
        other => panic!("not a Customer 360 refusal: {other:?}"),
    }
}

#[tokio::test]
async fn membership_states_change_with_their_markers() {
    let Some(pool) = pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    let customer = customer(&mut tx, &unique("atm")).await;
    let member = member(&mut tx, &customer, "x").await;
    let now = now();
    let change =
        change_customer_membership_tx(&mut tx, &customer.user_id, &member, "suspended", now)
            .await
            .unwrap();
    assert_eq!(
        change.previous,
        json!({ "membershipId": member, "state": "active" })
    );
    assert_eq!(
        change.resulting,
        json!({ "membershipId": member, "state": "suspended" })
    );
    let row = sqlx::query(
        r#"SELECT status, "suspendedAt", "removedAt", "updatedAt" FROM "Membership" WHERE id = $1"#,
    )
    .bind(&member)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "suspended");
    assert_eq!(
        row.get::<Option<NaiveDateTime>, _>("suspendedAt"),
        Some(now)
    );
    assert_eq!(row.get::<Option<NaiveDateTime>, _>("removedAt"), None);
    assert!(row.get::<NaiveDateTime, _>("updatedAt") > at(VERSION));
    let removed =
        change_customer_membership_tx(&mut tx, &customer.user_id, &member, "removed", now)
            .await
            .unwrap();
    assert_eq!(removed.previous["state"], "suspended");
    let row = sqlx::query(r#"SELECT "suspendedAt", "removedAt" FROM "Membership" WHERE id = $1"#)
        .bind(&member)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(row.get::<Option<NaiveDateTime>, _>("suspendedAt"), None);
    assert_eq!(row.get::<Option<NaiveDateTime>, _>("removedAt"), Some(now));
    change_customer_membership_tx(&mut tx, &customer.user_id, &member, "active", now)
        .await
        .unwrap();
    // The customer's own membership may stay active.
    let own = change_customer_membership_tx(
        &mut tx,
        &customer.user_id,
        &customer.membership_id,
        "active",
        now,
    )
    .await
    .unwrap();
    assert_eq!(own.resulting["state"], "active");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn membership_refusals() {
    let Some(pool) = pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    let customer = customer(&mut tx, &unique("atm")).await;
    let other = fixture::customer(&mut tx, &unique("atm")).await;
    let foreign = member(&mut tx, &other, "y").await;
    let now = now();
    for (id, state, expected) in [
        (
            foreign.as_str(),
            "suspended",
            (404, "Customer-owned membership not found."),
        ),
        (
            "missing",
            "removed",
            (404, "Customer-owned membership not found."),
        ),
        (
            customer.membership_id.as_str(),
            "suspended",
            (
                409,
                "Transfer organisation ownership before removing its owner's membership.",
            ),
        ),
        (
            customer.membership_id.as_str(),
            "removed",
            (
                409,
                "Transfer organisation ownership before removing its owner's membership.",
            ),
        ),
    ] {
        let error = change_customer_membership_tx(&mut tx, &customer.user_id, id, state, now)
            .await
            .unwrap_err();
        assert_eq!(refusal(error), expected, "{id} {state}");
    }
    assert!(matches!(
        change_customer_membership_tx(
            &mut tx,
            &customer.user_id,
            &customer.membership_id,
            "paused",
            now
        )
        .await,
        Err(AdminTxError::Validation)
    ));
    let status: String = sqlx::query_scalar(r#"SELECT status FROM "Membership" WHERE id = $1"#)
        .bind(&customer.membership_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(status, "active");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn retention_extends_with_audit_and_outbox() {
    let Some(pool) = pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    let customer = customer(&mut tx, &unique("atr")).await;
    let object = storage_object(&mut tx, &customer, "r", None, "ACTIVE").await;
    let now = now();
    let request = uuid::Uuid::new_v4().to_string();
    let change = extend_customer_retention_tx(
        &mut tx,
        &customer.user_id,
        &object,
        30,
        "owner-actor",
        &request,
        "Customer asked to keep this file for an audit.",
        now,
    )
    .await
    .unwrap();
    let until = now + chrono::Duration::days(30);
    assert_eq!(
        change.previous,
        json!({ "id": object, "publicId": format!("obj_{object}"), "organisationId": customer.organisation_id,
            "workspaceId": customer.workspace_id, "retainUntil": null, "legalHoldState": "none", "deletionState": "ACTIVE" })
    );
    assert_eq!(
        change.resulting,
        json!({ "id": object, "retainUntil": iso(until), "legalHoldState": "none" })
    );
    let stored: Option<NaiveDateTime> =
        sqlx::query_scalar(r#"SELECT "retainUntil" FROM "StorageObject" WHERE id = $1"#)
            .bind(&object)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(stored, Some(until));
    let audit = sqlx::query(
        r#"SELECT "eventType", "actorType", "actorId", "previousState", "currentState", "reasonReference", "requestId", "traceId"
           FROM "StorageObjectAuditEvent" WHERE "storageObjectId" = $1"#,
    )
    .bind(&object)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        audit.get::<String, _>("eventType"),
        "customer360.retention.extended"
    );
    assert_eq!(audit.get::<String, _>("actorType"), "user");
    assert_eq!(audit.get::<String, _>("actorId"), "owner-actor");
    assert_eq!(
        audit.get::<Value, _>("previousState"),
        json!({ "retainUntil": null, "legalHoldState": "none" })
    );
    assert_eq!(
        audit.get::<Value, _>("currentState"),
        json!({ "retainUntil": iso(until), "legalHoldState": "none" })
    );
    assert_eq!(audit.get::<String, _>("requestId"), request);
    let outbox: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM "DomainEventOutbox" WHERE "idempotencyKey" = $1 AND "eventType" = 'customer360.retention.extended'"#,
    )
    .bind(format!("customer360-storage:{request}"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(outbox, 1);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn retention_refusals() {
    let Some(pool) = pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    let customer = customer(&mut tx, &unique("atr")).await;
    let other = fixture::customer(&mut tx, &unique("atr")).await;
    let far = now() + chrono::Duration::days(400);
    let held = storage_object(&mut tx, &customer, "h", Some(far), "ACTIVE").await;
    let deleted = storage_object(&mut tx, &customer, "d", None, "DELETION_PENDING").await;
    let foreign = storage_object(&mut tx, &other, "f", None, "ACTIVE").await;
    let now = now();
    for (object, days, expected) in [
        (held.as_str(), 30, "Retention cannot be shortened."),
        (
            deleted.as_str(),
            30,
            "Active customer storage object not found.",
        ),
        (
            foreign.as_str(),
            30,
            "Active customer storage object not found.",
        ),
        ("missing", 30, "Active customer storage object not found."),
    ] {
        let error = extend_customer_retention_tx(
            &mut tx,
            &customer.user_id,
            object,
            days,
            "a",
            "r",
            "reason",
            now,
        )
        .await
        .unwrap_err();
        assert_eq!(refusal(error), (409, expected), "{object}");
    }
    assert!(matches!(
        extend_customer_retention_tx(
            &mut tx,
            &customer.user_id,
            &held,
            0,
            "a",
            "r",
            "reason",
            now
        )
        .await,
        Err(AdminTxError::Validation)
    ));
    // Extending past the current retention is allowed.
    extend_customer_retention_tx(
        &mut tx,
        &customer.user_id,
        &held,
        500,
        "a",
        &uuid::Uuid::new_v4().to_string(),
        "reason",
        now,
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn retention_refuses_a_concurrent_change() {
    let Some(pool) = pool().await else { return };
    let mut setup = pool.begin().await.unwrap();
    let customer = customer(&mut setup, &unique("atr")).await;
    let object = storage_object(&mut setup, &customer, "c", None, "ACTIVE").await;
    setup.commit().await.unwrap();
    // Another writer places a legal hold and holds the row until the export has read it.
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query(r#"UPDATE "StorageObject" SET "legalHoldState" = 'active' WHERE id = $1"#)
        .bind(&object)
        .execute(&mut *blocker)
        .await
        .unwrap();
    let task = {
        let (pool, user, object) = (pool.clone(), customer.user_id.clone(), object.clone());
        tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            let result = extend_customer_retention_tx(
                &mut tx,
                &user,
                &object,
                30,
                "a",
                "r",
                "reason",
                now(),
            )
            .await;
            tx.rollback().await.unwrap();
            result
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    blocker.commit().await.unwrap();
    let error = task.await.unwrap().unwrap_err();
    assert_eq!(
        refusal(error),
        (409, "Retention changed during confirmation.")
    );
}
