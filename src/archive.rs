//! Publish a complete accounted ZIP payload audit as a streamed JSONL artifact.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::{Artifact, SourceFormat, digest};
use crate::runtime::{check_page_limit, format_cursor, parse_cursor};
use crate::store::{
    Result, hash_stream, read_json, rename_bundle, sync_directory, verify_file, write_json_new,
};
use crate::{RunError, Workspace};

pub use crate::zipmeta::AuditCensus;

const MANIFEST: &str = "manifest.json";
const RECORDS: &str = "members.jsonl";
const MAX_EXPANDED_BYTES: u64 = 2 << 30;

#[derive(Debug, Deserialize, Serialize)]
pub struct Audit {
    pub id: String,
    pub occurrence: u64,
    pub source_sha256: String,
    pub expanded_budget: u64,
    pub census: AuditCensus,
    pub artifact: Artifact,
}

#[derive(Serialize)]
pub struct Rows {
    pub audit_id: String,
    pub members: Vec<Value>,
    pub next: Option<String>,
}

/// A structurally invalid directory never gets a committed audit manifest.
/// Payload failures are reported separately and do not erase other members.
pub fn verify_zip(workspace: &Workspace, occurrence: u64, budget: u64) -> Result<Audit> {
    if budget == 0 || budget > MAX_EXPANDED_BYTES {
        return Err(RunError::Invalid(
            "ZIP audit needs an expanded byte budget up to 2 GiB".into(),
        ));
    }
    let (receipt, path) = workspace.open_source(occurrence)?;
    let source = receipt
        .source
        .expect("object reads require a source version");
    if source.format != SourceFormat::Zip {
        return Err(RunError::Invalid(
            "ZIP audit requires a ZIP occurrence".into(),
        ));
    }
    let id = digest(format!(
        "zip-payload-audit-v1:{occurrence}:{}:{budget}",
        source.sha256
    ));
    let directory = workspace.root().join("archive-audits");
    fs::create_dir_all(&directory)?;
    sync_directory(workspace.root())?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("writer.lock"))?;
    lock.lock()?;
    let published = directory.join(&id);
    if published.is_dir() {
        return open(workspace, &id).map(|(audit, _)| audit);
    }
    let stage = tempfile::Builder::new()
        .prefix(".zip-audit-")
        .tempdir_in(&directory)?;
    let records = stage.path().join(RECORDS);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&records)?;
    let mut output = BufWriter::new(file);
    let census = crate::zipmeta::audit(File::open(path)?, budget, &mut output)?;
    output.get_ref().sync_all()?;
    drop(output);
    let (sha256, bytes) = hash_stream(File::open(&records)?)?;
    let audit = Audit {
        id,
        occurrence,
        source_sha256: source.sha256,
        expanded_budget: budget,
        census,
        artifact: Artifact {
            name: RECORDS.into(),
            sha256,
            bytes,
        },
    };
    write_json_new(&stage.path().join(MANIFEST), &audit)?;
    sync_directory(stage.path())?;
    rename_bundle(stage.path(), &published)?;
    Ok(audit)
}

pub fn rows(
    workspace: &Workspace,
    audit_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Rows> {
    check_page_limit(limit)?;
    let (audit, file) = open(workspace, audit_id)?;
    let scope = crate::runtime::Runtime::open(workspace)?.scope()?;
    let cursor_scope = format!("{scope}.{audit_id}");
    let after = cursor
        .map(|value| parse_cursor(value, "zip", &cursor_scope, 0))
        .transpose()?
        .unwrap_or(0);
    if after > audit.census.entries {
        return Err(RunError::Invalid(
            "ZIP audit cursor is beyond the inventory".into(),
        ));
    }
    let mut members = Vec::new();
    for line in BufReader::new(File::open(file)?)
        .lines()
        .skip(after as usize)
        .take(limit)
    {
        members.push(serde_json::from_str(&line?)?);
    }
    let position = after + members.len() as u64;
    let next =
        (position < audit.census.entries).then(|| format_cursor("zip", &cursor_scope, 0, position));
    Ok(Rows {
        audit_id: audit.id,
        members,
        next,
    })
}

fn open(workspace: &Workspace, id: &str) -> Result<(Audit, PathBuf)> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RunError::Invalid("invalid ZIP audit ID".into()));
    }
    let directory = workspace.root().join("archive-audits").join(id);
    let audit: Audit = read_json(&directory.join(MANIFEST))?;
    if audit.id != id
        || audit.artifact.name != RECORDS
        || audit
            .census
            .verified_payloads
            .checked_add(audit.census.directories)
            .and_then(|count| count.checked_add(audit.census.rejected))
            != Some(audit.census.entries)
    {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "invalid ZIP audit manifest").into(),
        );
    }
    let records = directory.join(RECORDS);
    verify_file(&records, &audit.artifact.sha256, audit.artifact.bytes)?;
    Ok((audit, records))
}
