//! Architecture §2.4, ported to the Rust core:
//!
//! 1. dependency boundary — wf-ocr reaches no billing, credit, quota,
//!    payment, developer-API or tool crate (its resolved dependency closure in
//!    Cargo.lock), and its SQL touches OCR tables only, besides the one
//!    read of the sign-in account's Google subject (§2.3, `IDENTITY_SEAM`)
//!    and one call of the core-owned AI processing agreement reader
//!    (QF-2591, `AGREEMENT_READER`), which exposes one boolean, never the
//!    account tables;
//! 2. schema boundary — `prisma/models/ocr.prisma` relates only OCR models
//!    to each other (the only outside reference is the plain `userId`
//!    column), no other schema file refers to an OCR model, and the OCR
//!    migration has no foreign key out of the OCR tables;
//! 3. every `INSERT` wf-ocr writes names each required column (non-null,
//!    no database default), and every written column exists (RC1-32's rule,
//!    applied to this crate);
//! 4. the edge route table lists exactly the routes the crate serves.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../..")
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(repo().join(path.as_ref()))
        .unwrap_or_else(|e| panic!("{}: {e}", path.as_ref().display()))
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The crate's own SQL: `src/**` with any trailing `#[cfg(test)] mod` removed.
fn crate_sql() -> Vec<(String, String)> {
    let mut files = Vec::new();
    sources(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    files
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file).unwrap();
            let text = match text.find("#[cfg(test)]\nmod tests") {
                Some(at) => text[..at].to_owned(),
                None => text,
            };
            (file.display().to_string(), text)
        })
        .collect()
}

/// Package name → its dependency names, from Cargo.lock.
fn lock_graph() -> BTreeMap<String, Vec<String>> {
    let lock = read("services/wellfriend-core-rs/Cargo.lock");
    let mut graph = BTreeMap::new();
    for package in lock.split("[[package]]").skip(1) {
        let name = package
            .lines()
            .find_map(|l| l.strip_prefix("name = \""))
            .map(|n| n.trim_end_matches('"').to_owned())
            .unwrap();
        let deps = package
            .split("dependencies = [")
            .nth(1)
            .map(|block| {
                block
                    .split(']')
                    .next()
                    .unwrap()
                    .lines()
                    .filter_map(|line| line.trim().strip_prefix('"'))
                    .map(|dep| dep.split([' ', '"']).next().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        graph
            .entry(name)
            .or_insert_with(Vec::new)
            .extend::<Vec<String>>(deps);
    }
    graph
}

#[test]
fn wf_ocr_reaches_no_billing_credit_quota_payment_or_tool_crate() {
    let manifest = read("services/wellfriend-core-rs/crates/wf-ocr/Cargo.toml");
    let direct: Vec<&str> = manifest
        .lines()
        .filter_map(|line| {
            line.split_once('=')
                .map(|(name, _)| name.trim().split('.').next().unwrap_or(""))
        })
        .filter(|name| name.starts_with("wf-") || name.starts_with("wf_"))
        // Itself, as a dev-dependency turning on the test clock (`test-clock`).
        .filter(|name| *name != "wf-ocr")
        .collect();
    assert_eq!(
        direct,
        ["wf-foundation"],
        "wf-ocr's only Wellfriend dependency is the foundation"
    );
    let graph = lock_graph();
    let mut seen = BTreeSet::new();
    let mut stack = vec!["wf-ocr".to_owned()];
    while let Some(name) = stack.pop() {
        if seen.insert(name.clone()) {
            stack.extend(graph.get(&name).cloned().unwrap_or_default());
        }
    }
    assert!(seen.contains("ocr-core") && seen.contains("wf-foundation"));
    let wellfriend: BTreeSet<&str> = seen
        .iter()
        .map(String::as_str)
        .filter(|n| n.starts_with("wf-"))
        .collect();
    // wf-envelope-key-service is a dev-dependency of wf-foundation (its tests).
    assert_eq!(
        wellfriend,
        BTreeSet::from(["wf-envelope-key-service", "wf-foundation", "wf-ocr"]),
        "no other Wellfriend crate is reachable"
    );
    for forbidden in [
        "billing",
        "credit",
        "quota",
        "payment",
        "dodo",
        "tool",
        "developer",
    ] {
        assert!(
            !seen
                .iter()
                .any(|name| name.starts_with("wf-") && name.contains(forbidden)),
            "{forbidden}"
        );
    }
}

/// The one read outside OCR's tables (architecture §2.3's identity seam):
/// the free grant reads the person's Google subject from the sign-in
/// `account` row, in `free_grant.rs` only, and never writes it.
const IDENTITY_SEAM: (&str, &str, &str) = ("free_grant.rs", "FROM", "account");

#[test]
fn wf_ocr_sql_touches_ocr_tables_only() {
    let mut outside = Vec::new();
    let mut seam = 0;
    for (file, text) in crate_sql() {
        for keyword in ["FROM", "JOIN", "INTO", "UPDATE"] {
            for (index, _) in text.match_indices(&format!("{keyword} \"")) {
                let table: String = text[index + keyword.len() + 2..]
                    .chars()
                    .take_while(|c| *c != '"')
                    .collect();
                if table.starts_with("Ocr") {
                    continue;
                }
                if file.ends_with(IDENTITY_SEAM.0)
                    && keyword == IDENTITY_SEAM.1
                    && table == IDENTITY_SEAM.2
                {
                    seam += 1;
                    continue;
                }
                outside.push(format!("{file}: {keyword} {table}"));
            }
        }
    }
    assert!(
        outside.is_empty(),
        "wf-ocr reads or writes non-OCR tables: {outside:#?}"
    );
    assert_eq!(
        seam, 1,
        "the identity seam is one read of the sign-in account"
    );
}

const SCALARS: [&str; 9] = [
    "String", "Int", "BigInt", "Float", "Decimal", "Boolean", "DateTime", "Json", "Bytes",
];

/// (model, [(field, type, line)]) of a schema file.
/// (field, type, whole line).
type Field = (String, String, String);

fn models(schema: &str) -> Vec<(String, Vec<Field>)> {
    let mut out = Vec::new();
    for block in schema.split("\nmodel ").skip(1) {
        let name = block.split_whitespace().next().unwrap().to_owned();
        let body = &block[block.find('{').unwrap() + 1..block.find("\n}").unwrap()];
        let fields = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with("@@"))
            .map(|line| {
                let mut parts = line.split_whitespace();
                (
                    parts.next().unwrap().to_owned(),
                    parts.next().unwrap_or("").to_owned(),
                    line.to_owned(),
                )
            })
            .collect();
        out.push((name, fields));
    }
    out
}

#[test]
fn ocr_models_relate_only_to_each_other_and_key_on_user_id() {
    let schema = read("prisma/models/ocr.prisma");
    let models = models(&schema);
    let names: BTreeSet<String> = models.iter().map(|(name, _)| name.clone()).collect();
    assert_eq!(names.len(), 31, "{names:?}");
    assert!(names.iter().all(|name| name.starts_with("Ocr")));
    for (model, fields) in &models {
        for (field, kind, line) in fields {
            let base = kind.trim_end_matches(['?']).trim_end_matches("[]");
            if SCALARS.contains(&base) {
                continue;
            }
            assert!(
                names.contains(base),
                "{model}.{field} relates to {base}, outside OCR"
            );
            if line.contains("@relation") {
                assert!(
                    !line.contains("fields: [userId]"),
                    "{model}.{field}: userId is a plain column, never a relation"
                );
            }
        }
        // Configuration tables are global; every other table belongs to one person.
        // Configuration tables are global, the inbound payment event log
        // records events before (or without) knowing whose they are, the
        // engine status is each worker's, not a person's, a quality
        // alert is a model's, and a guest's free run belongs to a guest
        // (its `guestId`; the guest owner is not a person, §3.9).
        if model == "OcrGuestFreeRun" {
            assert!(
                fields
                    .iter()
                    .any(|(field, kind, _)| field == "guestId" && kind == "String")
            );
            continue;
        }
        if !matches!(
            model.as_str(),
            "OcrPromptVersion"
                | "OcrModelRoute"
                | "OcrTopUpTier"
                | "OcrBillingEvent"
                | "OcrEngineStatus"
                | "OcrQualityAlert"
                | "OcrAiModel"
                | "OcrAiModelSwitch"
        ) {
            assert!(
                fields
                    .iter()
                    .any(|(field, kind, _)| field == "userId" && kind == "String"),
                "{model} keys on userId"
            );
        }
    }
    // No other schema file names an OCR model.
    for entry in std::fs::read_dir(repo().join("prisma/models")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == "ocr.prisma") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for name in &names {
            assert!(
                !text
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == name),
                "{} refers to {name}",
                path.display()
            );
        }
    }
    // OCR ships in migrations of its own (`*_ocr_engine`, then later
    // `*_ocr_*` ones); their foreign keys stay inside the OCR tables and they
    // change OCR tables only.
    let migrations = std::fs::read_dir(repo().join("prisma/migrations")).unwrap();
    let mut ocr: Vec<PathBuf> = migrations
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().contains("_ocr_"))
        })
        .collect();
    ocr.sort();
    assert_eq!(
        ocr.iter()
            .filter(|p| p.to_string_lossy().ends_with("_ocr_engine"))
            .count(),
        1,
        "OCR's tables ship in exactly one migration of their own"
    );
    assert!(
        ocr[0].to_string_lossy().ends_with("_ocr_engine"),
        "the engine migration comes first"
    );
    for migration in &ocr {
        ocr_migration_stays_in_ocr(
            &std::fs::read_to_string(migration.join("migration.sql")).unwrap(),
        );
    }
}

fn ocr_migration_stays_in_ocr(sql: &str) {
    for (index, _) in sql.match_indices("REFERENCES \"") {
        let table: String = sql[index + 12..]
            .chars()
            .take_while(|c| *c != '"')
            .collect();
        assert!(
            table.starts_with("Ocr"),
            "a foreign key leaves OCR: {table}"
        );
    }
    let code: String = sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for statement in code.split(';') {
        let upper = statement.to_uppercase();
        if upper.contains("ALTER TABLE")
            || upper.contains("CREATE TABLE")
            || upper.contains("CREATE INDEX")
            || upper.contains("CREATE UNIQUE INDEX")
        {
            let target = statement.split('"').nth(1).unwrap_or("");
            let target = if upper.contains("INDEX") {
                statement
                    .split(" ON \"")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                    .unwrap_or("")
            } else {
                target
            };
            assert!(
                target.starts_with("Ocr"),
                "the OCR migration changes a non-OCR table: {statement}"
            );
        }
    }
}

/// Table → columns an INSERT must name (non-null scalars without a database
/// default; Prisma's client-side `cuid()` and `@updatedAt` count as none).
fn required_columns(schema: &str) -> BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> {
    let mut out = BTreeMap::new();
    for (model, fields) in models(schema) {
        let mut required = BTreeSet::new();
        let mut all = BTreeSet::new();
        for (field, kind, line) in fields {
            let base = kind.trim_end_matches('?').trim_end_matches("[]");
            if !SCALARS.contains(&base) {
                continue;
            }
            all.insert(field.clone());
            let has_db_default = line.contains("@default(") && !line.contains("@default(cuid())");
            if !kind.ends_with('?') && !kind.ends_with("[]") && !has_db_default {
                required.insert(field);
            }
        }
        out.insert(model, (required, all));
    }
    out
}

#[test]
fn every_insert_names_its_required_columns_and_only_declared_ones() {
    let columns = required_columns(&read("prisma/models/ocr.prisma"));
    let mut problems = Vec::new();
    let mut inserts = 0;
    for (file, text) in crate_sql() {
        for (index, _) in text.match_indices("INSERT INTO \"") {
            let rest = &text[index + 13..];
            let table: String = rest.chars().take_while(|c| *c != '"').collect();
            let list = &rest[rest.find('(').unwrap() + 1..rest.find(')').unwrap()];
            let named: BTreeSet<String> = list
                .split(',')
                .map(|c| c.trim().trim_matches('"').to_owned())
                .collect();
            let Some((required, all)) = columns.get(&table) else {
                problems.push(format!("{file}: {table} is not an OCR model"));
                continue;
            };
            inserts += 1;
            for column in required.difference(&named) {
                problems.push(format!(
                    "{file}: INSERT INTO {table} leaves out required {column}"
                ));
            }
            for column in named.difference(all) {
                problems.push(format!(
                    "{file}: INSERT INTO {table} names undeclared {column}"
                ));
            }
        }
    }
    assert!(
        inserts >= 10,
        "the scan found the crate's inserts ({inserts})"
    );
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn the_edge_route_table_lists_exactly_the_served_routes() {
    let table: serde_json::Value =
        serde_json::from_str(&read("infra/core-rs/edge-rust-api-routes.json")).unwrap();
    let listed: BTreeSet<(String, String)> = table["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|route| route["domain"] == "ocr")
        .flat_map(|route| {
            let path = route["path"].as_str().unwrap().to_owned();
            route["methods"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |m| (path.clone(), m.as_str().unwrap().to_owned()))
                .collect::<Vec<_>>()
        })
        .collect();
    let served: BTreeSet<(String, String)> = wf_ocr::ROUTES
        .iter()
        .flat_map(|(path, methods)| {
            methods
                .iter()
                .map(|m| ((*path).to_owned(), (*m).to_owned()))
        })
        .collect();
    assert_eq!(listed, served);
}

/// The test clock (`wf_ocr::queue::test_clock`, the `test-clock` feature)
/// moves the database clock every queue, spend and sweeper decision reads
/// (`queue::DB_NOW`). Only test builds may turn it on: every manifest that
/// names the feature does so under `[dev-dependencies]` (or defines it, in
/// wf-ocr's `[features]`), and the production `DB_NOW` is the database's
/// clock alone.
#[test]
fn the_test_clock_is_enabled_only_for_tests() {
    let mut manifests = Vec::new();
    for workspace in ["services/wellfriend-core-rs", "services/wellfriend-ocr-rs"] {
        manifests.push(format!("{workspace}/Cargo.toml"));
        for entry in std::fs::read_dir(repo().join(workspace).join("crates")).unwrap() {
            let manifest = entry.unwrap().path().join("Cargo.toml");
            if manifest.exists() {
                let relative = manifest.strip_prefix(repo()).unwrap().to_owned();
                manifests.push(relative.display().to_string());
            }
        }
    }
    let mut enabled_in = Vec::new();
    let mut misplaced = Vec::new();
    for manifest in &manifests {
        let mut section = String::new();
        for line in read(manifest).lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_owned();
            } else if !line.starts_with('#') && line.contains("test-clock") {
                let defines = section == "[features]" && line.starts_with("test-clock");
                if section == "[dev-dependencies]" {
                    enabled_in.push(manifest.clone());
                } else if !(defines && manifest.ends_with("crates/wf-ocr/Cargo.toml")) {
                    misplaced.push(format!("{manifest} {section}: {line}"));
                }
            }
        }
    }
    assert!(misplaced.is_empty(), "{misplaced:#?}");
    assert!(
        enabled_in
            .iter()
            .any(|m| m.ends_with("crates/ocr-worker/Cargo.toml"))
            && enabled_in
                .iter()
                .any(|m| m.ends_with("crates/wf-ocr/Cargo.toml")),
        "{enabled_in:?}"
    );
    let queue = read("services/wellfriend-core-rs/crates/wf-ocr/src/queue.rs");
    assert!(
        queue.contains(
            "#[cfg(not(feature = \"test-clock\"))]\npub const DB_NOW: &str = \"(statement_timestamp() AT TIME ZONE 'UTC')\";"
        ),
        "the production DB_NOW is the database's clock alone"
    );
}

/// The one database function outside OCR that wf-ocr may call: the core's
/// AI processing agreement reader (QF-2591), from `consent.rs` only.
const AGREEMENT_READER: &str = "wellfriend_ai_processing_accepted";
// The paid-lane reader (QF-3022): one boolean, never a billing row.
const PAID_LANE_READER: &str = "wellfriend_ocr_paid_lane";
const PAID_LANE_MIGRATION: &str = "prisma/migrations/20261110130000_ocr_paid_lane_reader/migration.sql";
const AGREEMENT_MIGRATION: &str =
    "prisma/migrations/20261104020000_ai_processing_agreement_reader/migration.sql";

#[test]
fn wf_ocr_calls_only_the_agreement_reader_and_it_exposes_one_boolean() {
    // Every call of a `wellfriend_*` database function in the crate's SQL.
    let mut calls = Vec::new();
    for (file, text) in crate_sql() {
        for (index, _) in text.match_indices("wellfriend_") {
            let name: String = text[index..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if text[index + name.len()..].starts_with('(') {
                let file = Path::new(&file)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                calls.push((file, name));
            }
        }
    }
    calls.sort();
    assert_eq!(
        calls,
        vec![
            ("consent.rs".to_owned(), AGREEMENT_READER.to_owned()),
            ("queue.rs".to_owned(), PAID_LANE_READER.to_owned()),
            ("spend.rs".to_owned(), PAID_LANE_READER.to_owned()),
        ],
        "wf-ocr calls only the owner's two reader functions outside OCR"
    );

    // The reader returns a boolean computed from the account's
    // `aiProcessingAllowed` column and its latest unrevoked acceptance
    // version, and reads nothing else.
    let sql = read(AGREEMENT_MIGRATION);
    assert!(sql.contains(&format!("CREATE OR REPLACE FUNCTION {AGREEMENT_READER}(p_user_id TEXT, p_version TEXT)\nRETURNS BOOLEAN")));
    assert!(
        sql.contains("SECURITY DEFINER") && sql.contains("SET search_path = pg_catalog, public")
    );
    assert!(sql.contains(&format!(
        "REVOKE ALL ON FUNCTION {AGREEMENT_READER}(TEXT, TEXT) FROM PUBLIC;"
    )));
    let body = sql
        .split("AS $$")
        .nth(1)
        .and_then(|b| b.split("$$;").next())
        .unwrap();
    let mut tables = BTreeSet::new();
    for (index, _) in body.match_indices("public.\"") {
        tables.insert(
            body[index + 8..]
                .chars()
                .take_while(|c| *c != '"')
                .collect::<String>(),
        );
    }
    assert_eq!(
        tables,
        BTreeSet::from(["User".to_owned(), "UserConsent".to_owned()])
    );
    let mut columns = BTreeSet::new();
    for alias in ["u.", "c."] {
        for (index, _) in body.match_indices(alias) {
            if body[..index].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                continue; // `public.` is not the alias `c.`
            }
            let rest = &body[index + 2..];
            let column: String = if let Some(quoted) = rest.strip_prefix('"') {
                quoted.chars().take_while(|c| *c != '"').collect()
            } else {
                rest.chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect()
            };
            columns.insert(format!("{alias}{column}"));
        }
    }
    let allowed: BTreeSet<String> = [
        "u.id",
        "u.aiProcessingAllowed",
        "c.userId",
        "c.type",
        "c.version",
        "c.revoked",
        "c.agreedAt",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        columns, allowed,
        "the reader reads only the agreement facts"
    );
    assert!(
        read("infra/postgres-roles/roles.sql")
            .contains("'wellfriend_ai_processing_accepted(text,text)'")
    );
}

#[test]
fn the_paid_lane_reader_exposes_one_boolean_and_is_owner_locked() {
    let sql = read(PAID_LANE_MIGRATION);
    assert!(sql.contains(&format!("CREATE OR REPLACE FUNCTION {PAID_LANE_READER}(p_user_id TEXT)\nRETURNS BOOLEAN")));
    assert!(sql.contains("SECURITY DEFINER") && sql.contains("SET search_path = pg_catalog, public"));
    assert!(sql.contains(&format!("REVOKE ALL ON FUNCTION {PAID_LANE_READER}(TEXT) FROM PUBLIC;")));
    let body = sql.split("AS $$").nth(1).and_then(|b| b.split("$$;").next()).unwrap();
    let mut tables = BTreeSet::new();
    for (index, _) in body.match_indices("public.\"") {
        tables.insert(body[index + 8..].chars().take_while(|c| *c != '"').collect::<String>());
    }
    assert_eq!(
        tables,
        BTreeSet::from(["BillingSubscription", "Membership", "OcrPageBucket", "OrganisationTeamPlan", "PaymentOrder", "User"].map(str::to_owned))
    );
    assert!(body.trim_start().starts_with("SELECT EXISTS"), "the body answers one boolean");
}
