//! The OCR engine workspace's SQL (ocr-store and ocr-worker sources) against
//! Prisma, the schema authority:
//!
//! 1. every quoted table it reads or writes is an OCR model (architecture
//!    §2.4 isolation: no billing, credit, quota or tool table);
//! 2. every `INSERT` names each required column (non-null, no database
//!    default; Prisma's client-side `cuid()` and `@updatedAt` count as none)
//!    and only declared columns (the RC1-32 / RC1-55 rule, applied here
//!    because the core's column scanners cover `services/wellfriend-core-rs`
//!    only);
//! 3. ledger, queue and job-lifecycle writes stay in wf-ocr: this workspace
//!    never writes `OcrJob`, `OcrPage`, `OcrPageTask`, `OcrReservation` or
//!    the ledger tables.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const SCALARS: [&str; 9] = [
    "String", "Int", "BigInt", "Float", "Decimal", "Boolean", "DateTime", "Json", "Bytes",
];
/// Tables only wf-ocr (ledger, queue, lifecycle) may write.
const WF_OCR_OWNED: [&str; 8] = [
    "OcrJob",
    "OcrPage",
    "OcrPageTask",
    "OcrReservation",
    "OcrLedgerEntry",
    "OcrPageBucket",
    "OcrPageAccount",
    "OcrWebhookDelivery",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../..")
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

/// The SQL-bearing sources: `src/**` of ocr-store and ocr-worker, unit tests cut off.
fn crate_sql() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for krate in ["ocr-store", "ocr-worker"] {
        sources(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(krate)
                .join("src"),
            &mut files,
        );
    }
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

/// Table → (columns an INSERT must name, every column).
fn columns() -> BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> {
    let schema = std::fs::read_to_string(repo().join("prisma/models/ocr.prisma")).unwrap();
    let mut out = BTreeMap::new();
    for (model, fields) in models(&schema) {
        let (mut required, mut all) = (BTreeSet::new(), BTreeSet::new());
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
fn the_engine_workspace_sql_touches_ocr_tables_only() {
    let known = columns();
    let mut seen = BTreeSet::new();
    for (file, text) in crate_sql() {
        for keyword in ["FROM \"", "JOIN \"", "UPDATE \"", "INTO \""] {
            for (index, _) in text.match_indices(keyword) {
                let table: String = text[index + keyword.len()..]
                    .chars()
                    .take_while(|c| *c != '"')
                    .collect();
                assert!(
                    known.contains_key(&table),
                    "{file}: {table} is not an OCR model"
                );
                if keyword != "FROM \"" && keyword != "JOIN \"" {
                    assert!(
                        !WF_OCR_OWNED.contains(&table.as_str()),
                        "{file}: writes {table}, which only wf-ocr writes"
                    );
                }
                seen.insert(table);
            }
        }
    }
    assert!(
        seen.contains("OcrStageCheckpoint") && seen.contains("OcrPage"),
        "{seen:?}"
    );
}

#[test]
fn every_insert_names_its_required_columns_and_only_declared_ones() {
    let columns = columns();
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
        inserts >= 1,
        "the scan found the checkpoint insert ({inserts})"
    );
    assert!(problems.is_empty(), "{problems:#?}");
}
