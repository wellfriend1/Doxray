//! The model route table in the database (architecture §7.1: "The routing
//! config is the `OcrModelRoute` table, which can be edited from the admin
//! panel without a deploy. Changes are audited.").
//!
//! - **One contract.** A table is the [`RouteConfig`] JSON the engine already
//!   takes (`{ "version": 1, "routes": [...] }`), checked by the one
//!   structural validator, [`RouteTable::from_config`] (`ocr_core::routing`).
//!   The worker adds the engine's check against its registered models
//!   (`ocr_models::RouteModels::validate_models`) before it runs a table.
//! - **Rows.** Each active `OcrModelRoute` row is one route: `role`, `tier`,
//!   `userId` (a tenant override, or none) and `chain`
//!   (`{ "mode", "steps" }`; a bare array of steps is a cascade). A save
//!   ([`replace`]) deactivates every active row and inserts the new ones in
//!   one transaction, so earlier revisions stay readable; saving no table
//!   ([`replace`] with `None`) returns the worker to its built-in table.
//! - **Revision.** [`revision`] names the active rows (their ids); an editor
//!   saves against the revision it read, and the worker reloads only when it
//!   changes.
//! - **Never an invalid route.** [`load`] answers the built-in table when no
//!   row is active and refuses the whole table when any row is invalid
//!   ([`Loaded::Invalid`]): the worker then keeps running its built-in table.
//!
//! The private Admin route editor (`wf-admin` `ocr_routes`) is the only
//! writer, behind the owner gate, a receipt and the admin audit log; the
//! worker reports which revision each one runs ([`report_status`]).

use chrono::NaiveDateTime;
use ocr_core::routing::{
    QualityTier, Role, Route, RouteChain, RouteConfig, RouteError, RouteTable,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};

/// The route table contract, for callers outside the engine (the Admin editor).
pub use ocr_core::routing::{
    EngineModel, RouteConfig as Config, RouteError as Error, RouteProblem as Problem,
    RouteTable as Table,
};

/// The revision of an empty table: each job runs the default routes on the
/// model it was admitted on (the Admin AI model switch, [`crate::ai_models`]).
pub const BUILTIN: &str = "builtin";
/// How often the worker reads the table again.
pub const RELOAD_SECONDS: u64 = 30;

/// One active `OcrModelRoute` row.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteRow {
    pub id: String,
    pub role: String,
    pub tier: String,
    pub tenant: Option<String>,
    pub chain: Value,
    pub updated_by: String,
    pub reason: Option<String>,
    pub updated_at: NaiveDateTime,
}

/// The revision of a set of active rows: [`BUILTIN`] for none, otherwise the
/// first 16 hex digits of the SHA-256 of their sorted ids (a save always
/// writes new rows, so every save is a new revision).
pub fn revision(rows: &[RouteRow]) -> String {
    if rows.is_empty() {
        return BUILTIN.to_owned();
    }
    let mut ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    ids.sort_unstable();
    ocr_core::sha256_hex(ids.join("\n").as_bytes())[..16].to_owned()
}

fn label(row: &RouteRow) -> String {
    format!(
        "{}/{}/{}",
        row.role,
        row.tier,
        row.tenant.as_deref().unwrap_or("*")
    )
}

/// The route a row holds, or why it is not one.
pub fn route_of(row: &RouteRow) -> Result<Route, String> {
    let role: Role = serde_json::from_value(Value::String(row.role.clone()))
        .map_err(|_| format!("{}: unknown role {:?}", label(row), row.role))?;
    let tier: QualityTier = serde_json::from_value(Value::String(row.tier.clone()))
        .map_err(|_| format!("{}: unknown tier {:?}", label(row), row.tier))?;
    let chain = RouteChain::from_value(&row.chain)
        .map_err(|error| format!("{}: chain is not a route chain: {error}", label(row)))?;
    Ok(Route {
        role,
        tier,
        tenant: row.tenant.clone(),
        mode: chain.mode,
        steps: chain.steps,
    })
}

/// The table the rows hold, checked by the structural validator. Every row
/// that cannot be read is named; one bad row refuses the whole table.
pub fn table_of(rows: &[RouteRow]) -> Result<RouteTable, RouteError> {
    let mut problems = Vec::new();
    let mut routes = Vec::new();
    for row in rows {
        match route_of(row) {
            Ok(route) => routes.push(route),
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Err(RouteError { problems });
    }
    RouteTable::from_config(RouteConfig {
        version: ocr_core::routing::ROUTE_CONFIG_VERSION,
        routes,
    })
}

/// The active rows, oldest first.
pub async fn active(conn: &mut PgConnection) -> Result<Vec<RouteRow>, sqlx::Error> {
    let rows = sqlx::query(
        r#"SELECT id, role, tier, "userId", chain, "updatedBy", reason, "updatedAt"
           FROM "OcrModelRoute" WHERE active ORDER BY "createdAt", id"#,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| RouteRow {
            id: row.get("id"),
            role: row.get("role"),
            tier: row.get("tier"),
            tenant: row.get("userId"),
            chain: row.get("chain"),
            updated_by: row.get("updatedBy"),
            reason: row.get("reason"),
            updated_at: row.get("updatedAt"),
        })
        .collect())
}

/// What the worker should run.
#[derive(Clone, Debug, PartialEq)]
pub enum Loaded {
    /// No active row: the built-in table.
    Builtin,
    /// A valid table (structurally; the engine checks its models).
    Table { revision: String, table: RouteTable },
    /// The active rows do not make a valid table: run the built-in table.
    Invalid {
        revision: String,
        problems: Vec<String>,
    },
}

/// The table the worker should run now.
pub async fn load(pool: &PgPool) -> Result<Loaded, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let rows = active(&mut conn).await?;
    if rows.is_empty() {
        return Ok(Loaded::Builtin);
    }
    let revision = revision(&rows);
    Ok(match table_of(&rows) {
        Ok(table) => Loaded::Table { revision, table },
        Err(error) => Loaded::Invalid {
            revision,
            problems: error.problems,
        },
    })
}

/// A short line per route of `table` (`role/tier/tenant: mode model → model`)
/// for the audit log and the editor.
pub fn summary(table: &RouteTable) -> Vec<String> {
    table
        .routes()
        .map(|route| {
            let models: Vec<String> = route
                .steps
                .iter()
                .map(|step| match step.shadow {
                    Some(shadow) => format!("{} (shadow {})", step.model, shadow.sample_rate),
                    None => step.model.to_string(),
                })
                .collect();
            format!(
                "{}/{}/{}: {} {}",
                route.role,
                serde_json::to_value(route.tier)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                route.tenant.as_deref().unwrap_or("*"),
                serde_json::to_value(route.mode)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                models.join(" → ")
            )
        })
        .collect()
}

/// Replaces the active table inside the caller's transaction: every active
/// row is deactivated and `table`'s routes inserted (`None` leaves no active
/// row: the built-in table). Returns the new revision.
pub async fn replace(
    conn: &mut PgConnection,
    table: Option<&RouteTable>,
    updated_by: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<String, sqlx::Error> {
    sqlx::query(r#"UPDATE "OcrModelRoute" SET active = false, "updatedAt" = $1 WHERE active"#)
        .bind(now)
        .execute(&mut *conn)
        .await?;
    let Some(table) = table else {
        return Ok(BUILTIN.to_owned());
    };
    let mut ids = Vec::new();
    for route in table.routes() {
        let id = format!("ocrroute_{}", wf_foundation::ids::row_id());
        let tier = serde_json::to_value(route.tier).unwrap_or(Value::Null);
        sqlx::query(
            r#"INSERT INTO "OcrModelRoute" (id, role, tier, "userId", chain, active, "updatedBy", reason, "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, true, $6, $7, $8, $8)"#,
        )
        .bind(&id)
        .bind(route.role.as_str())
        .bind(tier.as_str().unwrap_or("standard"))
        .bind(&route.tenant)
        .bind(sqlx::types::Json(RouteChain::of(route).to_value()))
        .bind(updated_by)
        .bind(reason)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        ids.push(id);
    }
    ids.sort_unstable();
    Ok(ocr_core::sha256_hex(ids.join("\n").as_bytes())[..16].to_owned())
}

/// Records which route revision a worker runs (`OcrEngineStatus`
/// `routesRevision`, `routesNote`): `revision` is [`BUILTIN`] or the table's,
/// `note` says why a table was not taken.
pub async fn report_status(
    pool: &PgPool,
    worker_id: &str,
    revision: &str,
    note: Option<&str>,
) -> Result<(), sqlx::Error> {
    // A first report is stamped on the database's clock, as every engine
    // status report is ([`crate::monitoring::report_engine_status`]).
    sqlx::query(&format!(
        r#"INSERT INTO "OcrEngineStatus" ("workerId", "routesRevision", "routesNote", "reportedAt")
           VALUES ($1, $2, $3, {})
           ON CONFLICT ("workerId") DO UPDATE SET "routesRevision" = EXCLUDED."routesRevision",
             "routesNote" = EXCLUDED."routesNote""#,
        crate::queue::DB_NOW
    ))
    .bind(worker_id)
    .bind(revision)
    .bind(note.map(|n| n.chars().take(2_000).collect::<String>()))
    .execute(pool)
    .await?;
    Ok(())
}

/// The route editor's read (private Admin): the active revision, the table
/// it holds (or the built-in table when none), why the stored rows are
/// invalid when they are, the built-in table (the default routes on the
/// model the AI model switch has OCR on; `null` while OCR is off), who saved
/// it, which revision each reporting worker runs, and the models the worker
/// engines register (`models`: the AI model registry's tested models, the
/// route form's model picker).
pub async fn editor(pool: &PgPool, now: NaiveDateTime) -> Result<Value, sqlx::Error> {
    let registry = crate::ai_models::load(pool).await?;
    let mut conn = pool.acquire().await?;
    let rows = active(&mut conn).await?;
    let builtin = registry.active_ocr().map(|model| {
        RouteTable::default_for_model(
            &ocr_core::routing::ModelKey::new(model.key()),
            model.thinking_off != crate::ai_models::ThinkingOff::Never,
        )
        .to_config()
    });
    let revision = revision(&rows);
    let (config, problems) = if rows.is_empty() {
        (json!(builtin), Vec::new())
    } else {
        match table_of(&rows) {
            Ok(table) => (json!(table.to_config()), Vec::new()),
            Err(error) => {
                let routes: Vec<Value> = rows
                    .iter()
                    .map(|row| {
                        json!({ "role": row.role, "tier": row.tier, "tenant": row.tenant, "chain": row.chain })
                    })
                    .collect();
                (
                    json!({ "version": ocr_core::routing::ROUTE_CONFIG_VERSION, "routes": routes }),
                    error.problems,
                )
            }
        }
    };
    let last = rows.iter().max_by_key(|row| row.updated_at);
    let workers = sqlx::query(
        r#"SELECT "workerId", "routesRevision", "routesNote", "reportedAt" FROM "OcrEngineStatus"
           WHERE "reportedAt" > $1 ORDER BY "workerId""#,
    )
    .bind(now - chrono::Duration::seconds(crate::monitoring::STATUS_FRESH_SECONDS))
    .fetch_all(&mut *conn)
    .await?;
    Ok(json!({
        "revision": revision,
        "source": if rows.is_empty() { "builtin" } else { "table" },
        "config": config,
        "problems": problems,
        "builtin": builtin,
        "updated_by": last.map(|row| row.updated_by.clone()),
        "updated_at": last.map(|row| wf_foundation::time::iso(row.updated_at)),
        "reason": last.and_then(|row| row.reason.clone()),
        "models": crate::ai_models::engine_models(&registry),
        "workers": workers.iter().map(|row| json!({
            "worker_id": row.get::<String, _>("workerId"),
            "revision": row.get::<Option<String>, _>("routesRevision"),
            "note": row.get::<Option<String>, _>("routesNote"),
            "reported_at": wf_foundation::time::iso(row.get::<NaiveDateTime, _>("reportedAt")),
        })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, role: &str, tier: &str, chain: Value) -> RouteRow {
        RouteRow {
            id: id.into(),
            role: role.into(),
            tier: tier.into(),
            tenant: None,
            chain,
            updated_by: "owner".into(),
            reason: None,
            updated_at: chrono::DateTime::from_timestamp(0, 0).unwrap().naive_utc(),
        }
    }

    fn rows_of(table: &RouteTable) -> Vec<RouteRow> {
        table
            .routes()
            .enumerate()
            .map(|(i, route)| RouteRow {
                tenant: route.tenant.clone(),
                ..row(
                    &format!("r{i}"),
                    route.role.as_str(),
                    serde_json::to_value(route.tier).unwrap().as_str().unwrap(),
                    RouteChain::of(route).to_value(),
                )
            })
            .collect()
    }

    /// A fixture table (tests may name a model; production code never does, QF-6400).
    fn haiku() -> RouteTable {
        RouteTable::default_for(&ocr_core::routing::ModelKey::new("anthropic/claude-haiku-5-5"))
    }

    #[test]
    fn rows_round_trip_the_route_table_and_a_bad_row_refuses_the_whole_table() {
        let table = haiku();
        let rows = rows_of(&table);
        assert_eq!(table_of(&rows).unwrap(), table);
        assert_eq!(
            revision(&rows),
            revision(&rows.iter().rev().cloned().collect::<Vec<_>>())
        );
        assert_eq!(revision(&[]), BUILTIN);

        // A bare array of steps is a cascade.
        let mut array = rows.clone();
        let steps = array[0].chain["steps"].clone();
        array[0].chain = steps;
        assert_eq!(table_of(&array).unwrap(), table);

        let mut bad = rows.clone();
        bad[0].role = "summarise".into();
        bad[1].chain = json!({ "mode": "cascade", "steps": [{ "model": "x" }] });
        let error = table_of(&bad).unwrap_err();
        assert_eq!(error.problems.len(), 2, "{error}");
        assert!(error.problems[0].contains("unknown role"), "{error}");
        assert!(
            error.problems[1].contains("chain is not a route chain"),
            "{error}"
        );

        // Structurally invalid (a role without its standard default) is refused too.
        let missing: Vec<RouteRow> = rows.iter().skip(1).cloned().collect();
        assert!(
            table_of(&missing)
                .unwrap_err()
                .problems
                .iter()
                .any(|p| p.contains("missing the standard-tier default"))
        );
    }

    #[test]
    fn the_summary_names_each_route_and_its_chain() {
        let lines = summary(&haiku());
        assert!(
            lines.contains(&"transcribe/standard/*: cascade anthropic/claude-haiku-5-5".to_owned()),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("consensus_read/high/*: ensemble "))
        );
    }
}
