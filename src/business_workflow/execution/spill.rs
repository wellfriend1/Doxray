//! Disk-backed workflow execution for a closed set of extraction shards.
//!
//! SQLite indexes only route rows; all business comparisons and arithmetic
//! use the same Rust operators as review-time execution.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
#[cfg(all(unix, feature = "quorum"))]
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::*;
use crate::contracts::Artifact;
use crate::extraction::{self, Format, Plan};
use crate::partitioned::{Batch, Cutoff, Shard};
use crate::store::{hash_stream, rename_bundle, sync_directory, write_json_new};

const VOLUME_BYTES: u64 = 16 << 20;

#[derive(Deserialize, Serialize)]
pub struct Publication {
    version: u32,
    input_revision: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    input_review_revisions: BTreeMap<u64, u64>,
    partitions: u64,
    plan: Plan,
    output: String,
    output_rows: u64,
    manifest: Artifact,
    request_id: String,
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) type ShuffleRow = Row;

#[cfg(all(unix, feature = "quorum"))]
pub(crate) struct ShuffleStage {
    node: Node,
    schema: Columns,
    currencies: Vec<String>,
}

#[cfg(all(unix, feature = "quorum"))]
impl ShuffleStage {
    pub(crate) fn open(plan: &Plan, stage: &str) -> Result<Self> {
        plan.validate()?;
        let workflow = plan
            .workflow
            .as_ref()
            .ok_or_else(|| invalid("shuffle requires a typed workflow"))?;
        let schemas = workflow.schemas(&plan.fields)?;
        let node = workflow
            .nodes
            .iter()
            .find(|node| node.id == stage)
            .ok_or_else(|| invalid("unknown shuffle workflow stage"))?;
        let schema = schemas[&node.input].clone();
        let currencies = match &node.step {
            Step::Aggregate { measures, .. } => currency_fields(measures, &schema)
                .into_iter()
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            node: node.clone(),
            schema,
            currencies,
        })
    }

    pub(crate) fn relation(&self, right: bool) -> Result<&str> {
        match (right, &self.node.step) {
            (true, Step::Join { right, .. }) => Ok(right),
            (true, _) => Err(invalid("only join stages have a right input")),
            (false, _) => Ok(&self.node.input),
        }
    }

    pub(crate) fn is_aggregate(&self) -> bool {
        matches!(self.node.step, Step::Aggregate { .. })
    }

    pub(crate) fn bucket(&self, row: &ShuffleRow, right: bool, buckets: u64) -> Result<u64> {
        let key = match &self.node.step {
            Step::Join {
                left_key,
                right_key,
                ..
            } => row
                .cells
                .get(if right { right_key } else { left_key })
                .map(|cell| serde_json::to_vec(&cell.value))
                .transpose()?,
            Step::Aggregate { group_by, .. } => {
                group_key(row, group_by, &self.currencies.iter().collect::<Vec<_>>())?
            }
            _ => None,
        };
        let hash = digest(key.as_deref().unwrap_or(row.key.as_bytes()));
        Ok(u64::from_str_radix(&hash[..16], 16).expect("hex digest") % buckets)
    }
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn sort_aggregate_piece(
    stage: &ShuffleStage,
    directory: &Path,
    scratch_bytes: u64,
    mut input: impl FnMut(&mut dyn FnMut(ShuffleRow) -> Result<()>) -> Result<()>,
    mut heartbeat: impl FnMut() -> Result<()>,
) -> Result<(u64, usize)> {
    let Step::Aggregate { group_by, .. } = &stage.node.step else {
        return Err(invalid("only an aggregate can write a sorted group run"));
    };
    let db = Connection::open(directory.join("sort.sqlite")).map_err(db_error)?;
    db.execute_batch(
        "PRAGMA page_size=4096;
         PRAGMA cache_size=-8192;
         PRAGMA mmap_size=0;
         PRAGMA temp_store=FILE;
         PRAGMA journal_mode=OFF;
         PRAGMA synchronous=OFF;
         CREATE TABLE shuffle (key BLOB, row_key TEXT, sequence INTEGER, body BLOB NOT NULL,
              PRIMARY KEY (key, row_key, sequence)) WITHOUT ROWID;",
    )
    .map_err(db_error)?;
    limit_pages(&db, scratch_bytes)?;
    let tx = db.unchecked_transaction().map_err(db_error)?;
    let currencies: Vec<_> = stage.currencies.iter().collect();
    let mut sequence = 0_i64;
    let mut unresolved = 0;
    input(&mut |row| {
        if sequence % 256 == 0 {
            heartbeat()?;
        }
        sequence += 1;
        if let Some(key) = group_key(&row, group_by, &currencies)? {
            shuffle(&db, &key, sequence, &row)?;
        } else {
            unresolved += 1;
        }
        Ok(())
    })?;
    tx.commit().map_err(db_error)?;
    let mut output = BufWriter::new(create(&directory.join("sorted.jsonl"))?);
    let mut query = db
        .prepare("SELECT key,body FROM shuffle ORDER BY key,row_key,sequence")
        .map_err(db_error)?;
    let mut cursor = query.query([]).map_err(db_error)?;
    let mut written = 0_u64;
    while let Some(value) = cursor.next().map_err(db_error)? {
        if written % 256 == 0 {
            heartbeat()?;
        }
        let key: Vec<u8> = value.get(0).map_err(db_error)?;
        let key =
            String::from_utf8(key).map_err(|_| invalid("aggregate group key is not UTF-8"))?;
        json_line(
            &mut output,
            &(key, decode(value.get(1).map_err(db_error)?)?),
        )?;
        written += 1;
    }
    output.flush()?;
    output.get_ref().sync_all()?;
    Ok((written, unresolved))
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn merge_aggregate_pieces(
    stage: &ShuffleStage,
    runs: Vec<File>,
    rows: &mut impl Write,
    edges: &mut impl Write,
    mut heartbeat: impl FnMut() -> Result<()>,
) -> Result<(u64, u64)> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let Step::Aggregate { group_by, measures } = &stage.node.step else {
        return Err(invalid("only an aggregate can merge sorted group runs"));
    };
    let currencies: Vec<_> = stage.currencies.iter().collect();
    let mut runs: Vec<_> = runs
        .into_iter()
        .map(|file| {
            serde_json::Deserializer::from_reader(BufReader::new(file)).into_iter::<(String, Row)>()
        })
        .collect();
    let mut heads = BinaryHeap::new();
    for (run, input) in runs.iter_mut().enumerate() {
        if let Some((group, row)) = input.next().transpose()? {
            heads.push(Reverse(RunHead { group, row, run }));
        }
    }
    let mut fold = GroupFold::new(&stage.node, group_by, measures);
    let mut emit_row = |row: &Row| json_line(&mut *rows, row);
    let mut emit_edge = |entry: &serde_json::Value| json_line(&mut *edges, entry);
    let mut consumed = 0_u64;
    while let Some(Reverse(head)) = heads.pop() {
        if consumed % 256 == 0 {
            heartbeat()?;
        }
        let key = group_key(&head.row, group_by, &currencies)?;
        if key.as_deref() != Some(head.group.as_bytes()) {
            return Err(invalid("sorted aggregation row differs from its group key"));
        }
        if let Some((group, row)) = runs[head.run].next().transpose()? {
            let next = RunHead {
                group,
                row,
                run: head.run,
            };
            if next < head {
                return Err(invalid("aggregate input run is not in canonical order"));
            }
            heads.push(Reverse(next));
        }
        fold.push(
            head.group.into_bytes(),
            head.row,
            &mut emit_row,
            &mut emit_edge,
        )?;
        consumed += 1;
    }
    Ok((fold.finish(&mut emit_row)?, consumed))
}

#[cfg(all(unix, feature = "quorum"))]
struct RunHead {
    group: String,
    row: Row,
    run: usize,
}

#[cfg(all(unix, feature = "quorum"))]
impl Ord for RunHead {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.group, &self.row.key, self.run).cmp(&(&other.group, &other.row.key, other.run))
    }
}

#[cfg(all(unix, feature = "quorum"))]
impl PartialOrd for RunHead {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(all(unix, feature = "quorum"))]
impl PartialEq for RunHead {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

#[cfg(all(unix, feature = "quorum"))]
impl Eq for RunHead {}

#[cfg(all(test, unix, feature = "quorum"))]
#[test]
fn split_aggregate_replays_checked_sums_and_lineage_in_canonical_order() {
    const SCRATCH: u64 = 64 << 20;
    let row = |key: &str, units| Row {
        key: key.into(),
        cells: BTreeMap::from([(
            "amount".into(),
            Cell {
                value: Scalar::Number(money::format(units, SCALE)),
                inputs: BTreeSet::new(),
            },
        )]),
        ..Row::default()
    };
    let left = vec![row("a", i128::MAX - 1), row("c", -2)];
    let right = vec![row("b", 2)];
    let stage = ShuffleStage {
        node: Node {
            id: "total".into(),
            input: RECORDS.into(),
            step: Step::Aggregate {
                group_by: Vec::new(),
                measures: vec![Measure::Sum {
                    field: "amount".into(),
                    column: "sum".into(),
                }],
            },
        },
        schema: BTreeMap::from([("amount".into(), FieldType::Number)]),
        currencies: Vec::new(),
    };
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for (directory, source) in [(&a, &left), (&b, &right)] {
        sort_aggregate_piece(
            &stage,
            directory.path(),
            SCRATCH,
            |sink| {
                for item in source.iter().cloned() {
                    sink(item)?;
                }
                Ok(())
            },
            || Ok(()),
        )
        .unwrap();
    }
    let mut outputs = Vec::new();
    let mut links = Vec::new();
    let (groups, consumed) = merge_aggregate_pieces(
        &stage,
        [a.path(), b.path()]
            .map(|dir| File::open(dir.join("sorted.jsonl")).unwrap())
            .into(),
        &mut outputs,
        &mut links,
        || Ok(()),
    )
    .unwrap();
    let baseline = tempfile::tempdir().unwrap();
    run_bucket(
        &stage,
        baseline.path(),
        SCRATCH,
        |right_side, sink| {
            assert!(!right_side);
            for item in left.iter().chain(&right).cloned() {
                sink(item)?;
            }
            Ok(())
        },
        || Ok(()),
    )
    .unwrap();
    assert_eq!((groups, consumed), (1, 3));
    assert_eq!(
        outputs,
        fs::read(baseline.path().join("rows.jsonl")).unwrap()
    );
    assert_eq!(
        links,
        fs::read(baseline.path().join("lineage.jsonl")).unwrap()
    );
    assert!(
        std::str::from_utf8(&outputs)
            .unwrap()
            .contains("sum:unresolved_sum")
    );
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn shard_rows(
    input: impl Read,
    shard: &Shard,
    plan: &Plan,
    mut row: impl FnMut(ShuffleRow) -> Result<()>,
) -> Result<usize> {
    let extraction: Results = serde_json::from_reader(BufReader::new(input))?;
    if &extraction.plan != plan || extraction.revision != 1 || extraction.extraction_revision != 1 {
        return Err(invalid(
            "extraction artifact differs from the approved shuffle plan",
        ));
    }
    let schema = plan
        .fields
        .iter()
        .map(|field| (field.id.clone(), field.kind))
        .collect();
    let mut unresolved = 0;
    let mut seen = BTreeSet::new();
    for source in extraction.sources {
        if !(1..=shard.manifest.cutoff).contains(&source.occurrence)
            || !seen.insert(source.occurrence)
        {
            return Err(invalid(
                "extraction source is outside the shuffled partition",
            ));
        }
        let (rows, pending) = source_rows(
            &source,
            shard.first_occurrence + source.occurrence - 1,
            &schema,
        )?;
        unresolved += pending;
        for item in rows {
            row(item)?;
        }
    }
    if seen.len() as u64 != shard.manifest.cutoff {
        return Err(invalid(
            "shuffled extraction does not account for every admitted source",
        ));
    }
    Ok(unresolved)
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn read_rows(input: impl Read) -> impl Iterator<Item = Result<ShuffleRow>> {
    serde_json::Deserializer::from_reader(BufReader::new(input))
        .into_iter::<ShuffleRow>()
        .map(|row| Ok(row?))
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn run_bucket(
    stage: &ShuffleStage,
    directory: &Path,
    scratch_bytes: u64,
    mut inputs: impl FnMut(bool, &mut dyn FnMut(ShuffleRow) -> Result<()>) -> Result<()>,
    mut heartbeat: impl FnMut() -> Result<()>,
) -> Result<(u64, usize, usize)> {
    if !((64 << 20)..=(2_u64 << 40)).contains(&scratch_bytes) {
        return Err(invalid("invalid bucket scratch allowance"));
    }
    let db = Connection::open(directory.join("bucket.sqlite")).map_err(db_error)?;
    db.execute_batch(
        "PRAGMA page_size=4096;
         PRAGMA cache_size=-8192;
         PRAGMA mmap_size=0;
         PRAGMA temp_store=FILE;
         PRAGMA journal_mode=OFF;
         PRAGMA synchronous=OFF;
         CREATE TABLE relation (name TEXT, sequence INTEGER, body BLOB NOT NULL,
             PRIMARY KEY (name, sequence)) WITHOUT ROWID;
         CREATE TABLE shuffle (key BLOB, row_key TEXT, sequence INTEGER, body BLOB NOT NULL,
             PRIMARY KEY (key, row_key, sequence)) WITHOUT ROWID;
         CREATE TABLE needed_join_keys (key BLOB PRIMARY KEY) WITHOUT ROWID;
         CREATE TABLE lineage (stage TEXT, sequence INTEGER, body BLOB NOT NULL,
             PRIMARY KEY (stage, sequence)) WITHOUT ROWID;",
    )
    .map_err(db_error)?;
    limit_pages(&db, scratch_bytes)?;
    let transaction = db.unchecked_transaction().map_err(db_error)?;
    let mut left_sequence = 0;
    let join = match &stage.node.step {
        Step::Join {
            left_key,
            right_key,
            ..
        } => Some((left_key, right_key)),
        _ => None,
    };
    inputs(false, &mut |row| {
        if left_sequence % 256 == 0 {
            heartbeat()?;
        }
        if let Some((left_key, _)) = join
            && let Some(cell) = row.cells.get(left_key)
        {
            db.prepare_cached("INSERT OR IGNORE INTO needed_join_keys VALUES (?1)")
                .map_err(db_error)?
                .execute([serde_json::to_vec(&cell.value)?])
                .map_err(db_error)?;
        }
        insert(&db, &stage.node.input, &mut left_sequence, &row)
    })?;
    let right_index_ready = if let Some((_, right_key)) = join {
        let mut right_sequence = 0;
        inputs(true, &mut |row| {
            if right_sequence % 256 == 0 {
                heartbeat()?;
            }
            right_sequence += 1;
            if let Some(cell) = row.cells.get(right_key) {
                let key = serde_json::to_vec(&cell.value)?;
                let observed: bool = db
                    .prepare_cached("SELECT EXISTS(SELECT 1 FROM needed_join_keys WHERE key=?1)")
                    .map_err(db_error)?
                    .query_row([&key], |row| row.get(0))
                    .map_err(db_error)?;
                if observed {
                    join_candidate(&db, &key, right_sequence, &row)?;
                }
            }
            Ok(())
        })?;
        true
    } else {
        false
    };
    let mut lineage = Lineage {
        db: &db,
        stage: &stage.node.id,
        next: 1,
    };
    let progress = match &stage.node.step {
        Step::Aggregate { group_by, measures } => reduce_group(
            &db,
            &stage.node,
            &stage.schema,
            group_by,
            measures,
            &mut lineage,
            &mut heartbeat,
        )?,
        _ => map_relation(
            &db,
            &stage.node,
            &stage.schema,
            &mut lineage,
            right_index_ready,
            &mut heartbeat,
        )?,
    };
    transaction.commit().map_err(db_error)?;
    let mut rows = BufWriter::new(create(&directory.join("rows.jsonl"))?);
    scan(&db, &stage.node.id, |sequence, row| {
        if sequence % 256 == 0 {
            heartbeat()?;
        }
        json_line(&mut rows, &row)
    })?;
    rows.flush()?;
    rows.get_ref().sync_all()?;
    let mut edges = BufWriter::new(create(&directory.join("lineage.jsonl"))?);
    let mut query = db
        .prepare("SELECT sequence,body FROM lineage ORDER BY stage,sequence")
        .map_err(db_error)?;
    let mut cursor = query.query([]).map_err(db_error)?;
    while let Some(entry) = cursor.next().map_err(db_error)? {
        let sequence: i64 = entry.get(0).map_err(db_error)?;
        if sequence % 256 == 0 {
            heartbeat()?;
        }
        let value: Vec<u8> = entry.get(1).map_err(db_error)?;
        edges.write_all(&value)?;
        edges.write_all(b"\n")?;
    }
    edges.flush()?;
    edges.get_ref().sync_all()?;
    Ok(progress)
}

#[derive(Deserialize, Serialize)]
struct InputCheckpoint {
    manifest: serde_json::Value,
    unresolved: usize,
    end: u64,
}

#[derive(Deserialize, Serialize)]
struct StageCheckpoint {
    rows: u64,
    excluded: usize,
    unresolved: usize,
}

pub(crate) fn reduce(
    batch: &Batch,
    cutoff: Cutoff,
    job: &str,
    revision: u64,
    scratch: &Path,
    scratch_bytes: u64,
    destination: &Path,
) -> Result<Publication> {
    let scope = digest(serde_json::to_vec(&(batch.root_path(), job))?);
    reduce_inputs(
        &scope,
        cutoff,
        revision,
        scratch,
        scratch_bytes,
        destination,
        |partition| {
            let (_, shard) = batch.sealed_shard(partition)?;
            let workspace = batch.workspace(partition)?;
            Batch::verify_admissions(&workspace, &shard)?;
            Ok((
                shard,
                extraction::artifact_at(&workspace, job, revision, Format::Json.name())?,
            ))
        },
    )
}

pub(crate) fn reduce_inputs(
    scope: &str,
    cutoff: Cutoff,
    revision: u64,
    scratch: &Path,
    scratch_bytes: u64,
    destination: &Path,
    input: impl FnMut(u64) -> Result<(Shard, File)>,
) -> Result<Publication> {
    reduce_inputs_with_review_revisions(
        scope, cutoff, revision, &BTreeMap::new(), scratch, scratch_bytes, destination, input,
    )
}

pub(crate) fn reduce_inputs_with_review_revisions(
    scope: &str,
    cutoff: Cutoff,
    revision: u64,
    review_revisions: &BTreeMap<u64, u64>,
    scratch: &Path,
    scratch_bytes: u64,
    destination: &Path,
    mut input: impl FnMut(u64) -> Result<(Shard, File)>,
) -> Result<Publication> {
    if !((64 << 20)..=(2_u64 << 40)).contains(&scratch_bytes) || revision == 0 {
        return Err(invalid("invalid reducer revision or scratch limit"));
    }
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = destination
        .file_name()
        .ok_or_else(|| invalid("reducer output directory name is required"))?;
    let parent = parent.canonicalize()?;
    let destination = parent.join(name);
    if review_revisions.iter().any(|(&partition, &review)| {
        !(1..=cutoff.partitions).contains(&partition)
            || !(2..=crate::extraction_review::MAX_REVISIONS).contains(&review)
    }) {
        return Err(invalid("reducer review selection is outside the sealed batch"));
    }
    let request = (
        "spill-v3",
        scope,
        &cutoff,
        revision,
        &destination,
    );
    let request_id = if review_revisions.is_empty() {
        digest(serde_json::to_vec(&request)?)
    } else {
        digest(serde_json::to_vec(&("reviewed-inputs-v1", request, review_revisions))?)
    };
    let checkpoint = scratch.join("doxray-reducers").join(&request_id);
    fs::create_dir_all(&checkpoint)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(checkpoint.join("reducer.lock"))?;
    lock.lock()?;
    if destination.try_exists()? {
        return verify_existing(&destination, &request_id);
    }
    let connection = Connection::open(checkpoint.join("shuffle.sqlite")).map_err(db_error)?;
    connection
        .execute_batch(
            "PRAGMA page_size=4096;
         PRAGMA cache_size=-8192;
         PRAGMA mmap_size=0;
         PRAGMA temp_store=FILE;
          PRAGMA journal_mode=DELETE;
          PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS relation (name TEXT, sequence INTEGER, body BLOB NOT NULL,
              PRIMARY KEY (name, sequence)) WITHOUT ROWID;
          CREATE TABLE IF NOT EXISTS shuffle (key BLOB, row_key TEXT, sequence INTEGER, body BLOB NOT NULL,
              PRIMARY KEY (key, row_key, sequence)) WITHOUT ROWID;
          CREATE TABLE IF NOT EXISTS input_progress (partition INTEGER PRIMARY KEY, body BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS stage_progress (name TEXT PRIMARY KEY, body BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, body BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS lineage (stage TEXT, sequence INTEGER, body BLOB NOT NULL,
              PRIMARY KEY (stage, sequence)) WITHOUT ROWID;",
        )
        .map_err(db_error)?;
    limit_pages(&connection, scratch_bytes)?;
    let mut plan: Option<Plan> =
        checkpoint_value(&connection, "SELECT body FROM meta WHERE name=?1", "plan")?;
    let mut unresolved = 0;
    let mut rows = 0_u64;
    for partition in 1..=cutoff.partitions {
        let expected_revision = review_revisions.get(&partition).copied().unwrap_or(revision);
        let (shard, mut file) = input(partition)?;
        let (sha256, bytes) = hash_stream(file.try_clone()?)?;
        let mut metadata = json!({"kind":"input","shard":shard,"sha256":sha256,"bytes":bytes});
        if review_revisions.contains_key(&partition) {
            metadata["extraction_revision"] = json!(expected_revision);
        }
        let slot = i64::try_from(partition)
            .map_err(|_| invalid("partition number overflows reducer profile"))?;
        if let Some(prior) = checkpoint_value::<InputCheckpoint>(
            &connection,
            "SELECT body FROM input_progress WHERE partition=?1",
            slot,
        )? {
            if prior.manifest != metadata || prior.end < rows {
                return Err(invalid(
                    "reducer inputs no longer match the durable checkpoint",
                ));
            }
            rows = prior.end;
            unresolved += prior.unresolved;
            continue;
        }
        use std::io::Seek;
        file.rewind()?;
        let result: Results = serde_json::from_reader(io::BufReader::new(file))?;
        result.plan.validate()?;
        if result.revision != 1
            || result.extraction_revision != expected_revision
            || result.plan.workflow.is_none()
            || plan
                .as_ref()
                .is_some_and(|expected| *expected != result.plan)
        {
            return Err(invalid(
                "every input shard must use the pinned typed plan and its selected revision",
            ));
        }
        let tx = connection.unchecked_transaction().map_err(db_error)?;
        if plan.is_none() {
            connection
                .execute(
                    "INSERT INTO meta VALUES ('plan',?1)",
                    [serde_json::to_vec(&result.plan)?],
                )
                .map_err(db_error)?;
            plan = Some(result.plan.clone());
        }
        let schema = result
            .plan
            .fields
            .iter()
            .map(|field| (field.id.clone(), field.kind))
            .collect();
        let mut occurrences = BTreeSet::new();
        let mut pending_total = 0;
        for source in &result.sources {
            if source.occurrence == 0
                || source.occurrence > shard.manifest.cutoff
                || !occurrences.insert(source.occurrence)
            {
                return Err(invalid(
                    "extraction input does not match its native partition",
                ));
            }
            let occurrence = shard.first_occurrence + source.occurrence - 1;
            let (source_rows, pending) = source_rows(source, occurrence, &schema)?;
            pending_total += pending;
            for row in source_rows {
                insert(&connection, RECORDS, &mut rows, &row)?;
            }
        }
        connection
            .execute(
                "INSERT INTO input_progress VALUES (?1,?2)",
                params![
                    slot,
                    serde_json::to_vec(&InputCheckpoint {
                        manifest: metadata,
                        unresolved: pending_total,
                        end: rows
                    })?
                ],
            )
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        unresolved += pending_total;
    }
    let plan = plan.ok_or_else(|| invalid("no extraction shards to reduce"))?;
    let workflow = plan
        .workflow
        .as_ref()
        .expect("validated plan requires workflow");
    let schemas = workflow.schemas(&plan.fields)?;
    let mut totals = BTreeMap::from([(
        RECORDS.to_owned(),
        StageCheckpoint {
            rows,
            excluded: 0,
            unresolved,
        },
    )]);
    for node in &workflow.nodes {
        if let Some(previous) = checkpoint_value(
            &connection,
            "SELECT body FROM stage_progress WHERE name=?1",
            node.id.as_str(),
        )? {
            totals.insert(node.id.clone(), previous);
            continue;
        }
        let tx = connection.unchecked_transaction().map_err(db_error)?;
        let mut lineage = Lineage {
            db: &connection,
            stage: &node.id,
            next: 1,
        };
        let (count, excluded, unresolved) = match &node.step {
            Step::Aggregate { group_by, measures } => reduce_group(
                &connection,
                node,
                &schemas[&node.input],
                group_by,
                measures,
                &mut lineage,
                &mut || Ok(()),
            )?,
            _ => map_relation(
                &connection,
                node,
                &schemas[&node.input],
                &mut lineage,
                false,
                &mut || Ok(()),
            )?,
        };
        let state = StageCheckpoint {
            rows: count,
            excluded,
            unresolved,
        };
        connection
            .execute(
                "INSERT INTO stage_progress VALUES (?1,?2)",
                params![node.id, serde_json::to_vec(&state)?],
            )
            .map_err(db_error)?;
        clear_shuffle(&connection)?;
        tx.commit().map_err(db_error)?;
        totals.insert(node.id.clone(), state);
    }
    let stage = tempfile::Builder::new()
        .prefix(".reducer-output-")
        .tempdir_in(&parent)?;
    let manifest_path = stage.path().join("manifest.jsonl");
    let mut manifest = BufWriter::new(create(&manifest_path)?);
    let mut query = connection
        .prepare("SELECT body FROM input_progress ORDER BY partition")
        .map_err(db_error)?;
    let mut inputs = query.query([]).map_err(db_error)?;
    while let Some(input) = inputs.next().map_err(db_error)? {
        let payload: Vec<u8> = input.get(0).map_err(db_error)?;
        let entry: InputCheckpoint = serde_json::from_slice(&payload)?;
        json_line(&mut manifest, &entry.manifest)?;
    }
    for (name, state) in &totals {
        json_line(
            &mut manifest,
            &json!({"kind":"stage","name":name,"progress":state}),
        )?;
    }
    let mut lineage = Volumes::new(stage.path(), "lineage-edges");
    let mut query = connection
        .prepare("SELECT body FROM lineage ORDER BY stage,sequence")
        .map_err(db_error)?;
    let mut records = query.query([]).map_err(db_error)?;
    while let Some(record) = records.next().map_err(db_error)? {
        let payload: Vec<u8> = record.get(0).map_err(db_error)?;
        lineage.push(
            &serde_json::from_slice::<serde_json::Value>(&payload)?,
            &mut manifest,
        )?;
    }
    lineage.close(&mut manifest)?;
    for (relation, schema) in &schemas {
        let mut volumes = Volumes::new(stage.path(), relation);
        json_line(
            &mut manifest,
            &json!({"kind":"schema","name":relation,"columns":schema}),
        )?;
        scan(&connection, relation, |_, row| {
            volumes.push(&row, &mut manifest)
        })?;
        volumes.close(&mut manifest)?;
    }
    manifest.flush()?;
    manifest.get_ref().sync_all()?;
    let (sha256, bytes) = hash_stream(File::open(&manifest_path)?)?;
    let publication = Publication {
        version: 1,
        input_revision: revision,
        input_review_revisions: review_revisions.clone(),
        partitions: cutoff.partitions,
        output: workflow.output.clone(),
        output_rows: totals[&workflow.output].rows,
        plan,
        manifest: Artifact {
            name: "manifest.jsonl".into(),
            sha256,
            bytes,
        },
        request_id,
    };
    write_json_new(&stage.path().join("publication.json"), &publication)?;
    sync_directory(stage.path())?;
    rename_bundle(stage.path(), &destination)?;
    Ok(publication)
}

fn map_relation(
    db: &Connection,
    node: &Node,
    schema: &Columns,
    lineage: &mut Lineage<'_>,
    right_index_ready: bool,
    heartbeat: &mut impl FnMut() -> Result<()>,
) -> Result<(u64, usize, usize)> {
    let mut join = None;
    if let Step::Join {
        right,
        left_key,
        right_key,
        ..
    } = &node.step
    {
        if !right_index_ready {
            clear_shuffle(db)?;
            scan(db, right, |sequence, row| {
                if sequence % 256 == 0 {
                    heartbeat()?;
                }
                if let Some(cell) = row.cells.get(right_key) {
                    join_candidate(db, &serde_json::to_vec(&cell.value)?, sequence, &row)?;
                }
                Ok(())
            })?;
        }
        join = Some((right, left_key));
    }
    let mut count = 0;
    let mut excluded = 0;
    let mut unresolved = 0;
    scan(db, &node.input, |sequence, row| {
        if sequence % 256 == 0 {
            heartbeat()?;
        }
        let input_key = row.key.clone();
        let other = match join {
            Some((_, left_key)) => Some(match row.cells.get(left_key) {
                Some(cell) => {
                    let key = serde_json::to_vec(&cell.value)?;
                    let mut query = db
                        .prepare_cached(
                            "SELECT body FROM shuffle WHERE key=?1 ORDER BY row_key,sequence LIMIT 2",
                        )
                        .map_err(db_error)?;
                    let mut cursor = query.query([key]).map_err(db_error)?;
                    let mut matches = Vec::new();
                    while let Some(hit) = cursor.next().map_err(db_error)? {
                        matches.push(decode(hit.get(0).map_err(db_error)?)?);
                    }
                    stage(matches)
                }
                None => stage(Vec::new()),
            }),
            None => None,
        };
        let (rows, skipped, pending) =
            execute(&node.step, &stage(vec![row]), other.as_ref(), schema, None)?;
        excluded += skipped;
        unresolved += pending;
        for row in rows {
            let right = join
                .zip(other.as_ref())
                .and_then(|((relation, _), candidates)| {
                    let [hit] = candidates.rows.as_slice() else {
                        return None;
                    };
                    Some(json!({"relation":relation,"row":hit.key}))
                });
            lineage.push(&json!({
                "stage":node.id,"row":row.key,
                "input":{"relation":node.input,"row":input_key},"right":right,
            }))?;
            insert(db, &node.id, &mut count, &row)?;
        }
        Ok(())
    })?;
    Ok((count, excluded, unresolved))
}

fn join_candidate(db: &Connection, key: &[u8], sequence: i64, row: &Row) -> Result<()> {
    // A join distinguishes absent, unique and ambiguous right keys. Keep
    // the first two in canonical row order even if millions share the key.
    shuffle(db, key, sequence, row)?;
    db.prepare_cached(
        "DELETE FROM shuffle WHERE key=?1 AND (row_key, sequence) = (
             SELECT row_key, sequence FROM shuffle WHERE key=?1 ORDER BY row_key, sequence LIMIT 1 OFFSET 2
         )",
    )
    .map_err(db_error)?
    .execute([key])
    .map_err(db_error)?;
    Ok(())
}

fn reduce_group(
    db: &Connection,
    node: &Node,
    schema: &Columns,
    group_by: &[String],
    measures: &[Measure],
    lineage: &mut Lineage<'_>,
    heartbeat: &mut impl FnMut() -> Result<()>,
) -> Result<(u64, usize, usize)> {
    clear_shuffle(db)?;
    let currencies = currency_fields(measures, schema);
    let mut unresolved = 0;
    scan(db, &node.input, |sequence, row| {
        if sequence % 256 == 0 {
            heartbeat()?;
        }
        if let Some(key) = group_key(&row, group_by, &currencies)? {
            shuffle(db, &key, sequence, &row)?;
        } else {
            unresolved += 1;
        }
        Ok(())
    })?;
    let mut query = db
        .prepare("SELECT key,body FROM shuffle ORDER BY key,row_key,sequence")
        .map_err(db_error)?;
    let mut cursor = query.query([]).map_err(db_error)?;
    let mut fold = GroupFold::new(node, group_by, measures);
    let mut sequence = 0;
    let mut emit_row = |row: &Row| insert(db, &node.id, &mut sequence, row);
    let mut emit_edge = |entry: &serde_json::Value| lineage.push(entry);
    let mut processed = 0_u64;
    while let Some(value) = cursor.next().map_err(db_error)? {
        processed += 1;
        if processed % 256 == 0 {
            heartbeat()?;
        }
        let key: Vec<u8> = value.get(0).map_err(db_error)?;
        let row = decode(value.get(1).map_err(db_error)?)?;
        fold.push(key, row, &mut emit_row, &mut emit_edge)?;
    }
    Ok((fold.finish(&mut emit_row)?, 0, unresolved))
}

struct GroupFold<'a> {
    node: &'a Node,
    group_by: &'a [String],
    measures: &'a [Measure],
    current: Option<Group>,
    emitted: u64,
}

impl<'a> GroupFold<'a> {
    fn new(node: &'a Node, group_by: &'a [String], measures: &'a [Measure]) -> Self {
        Self {
            node,
            group_by,
            measures,
            current: None,
            emitted: 0,
        }
    }

    fn push(
        &mut self,
        key: Vec<u8>,
        row: Row,
        mut emit_row: impl FnMut(&Row) -> Result<()>,
        mut emit_edge: impl FnMut(&serde_json::Value) -> Result<()>,
    ) -> Result<()> {
        if self.current.as_ref().is_none_or(|group| group.key != key) {
            self.flush(&mut emit_row)?;
            self.current = Some(Group {
                key,
                values: self
                    .group_by
                    .iter()
                    .map(|id| {
                        (
                            id.clone(),
                            Cell {
                                value: row.cells[id].value.clone(),
                                inputs: BTreeSet::new(),
                            },
                        )
                    })
                    .collect(),
                sums: vec![None; self.measures.len()],
                count: 0,
            });
        }
        let group = self.current.as_mut().expect("row was assigned to a group");
        emit_edge(&json!({
            "stage":self.node.id,"row":digest(&group.key),"input":{"relation":self.node.input,"row":row.key},
        }))?;
        group.push(&row, self.measures);
        Ok(())
    }

    fn flush(&mut self, mut emit: impl FnMut(&Row) -> Result<()>) -> Result<()> {
        if let Some(group) = self.current.take() {
            emit(&group.finish(self.measures))?;
            self.emitted += 1;
        }
        Ok(())
    }

    fn finish(mut self, emit: impl FnMut(&Row) -> Result<()>) -> Result<u64> {
        self.flush(emit)?;
        Ok(self.emitted)
    }
}

struct Group {
    key: Vec<u8>,
    values: BTreeMap<String, Cell>,
    sums: Vec<Option<Scalar>>,
    count: u64,
}

impl Group {
    fn push(&mut self, row: &Row, measures: &[Measure]) {
        for (measure, sum) in measures.iter().zip(&mut self.sums) {
            if let Measure::Sum { field, .. } = measure {
                let next = row.cells.get(field).map(|cell| &cell.value);
                *sum = if self.count == 0 {
                    next.cloned()
                } else {
                    sum.as_ref()
                        .zip(next)
                        .and_then(|(a, b)| calculate(a, b, Calculation::Add))
                };
            }
        }
        self.count += 1;
    }

    fn finish(self, measures: &[Measure]) -> Row {
        let mut row = Row {
            key: digest(&self.key),
            cells: self.values,
            ..Row::default()
        };
        for (measure, sum) in measures.iter().zip(self.sums) {
            let (column, value) = match measure {
                Measure::Count { column } => (
                    column,
                    Some(Scalar::Number(money::format(
                        i128::from(self.count) * 10_i128.pow(SCALE),
                        SCALE,
                    ))),
                ),
                Measure::Sum { column, .. } => (column, sum),
            };
            if let Some(value) = value {
                row.cells.insert(
                    column.clone(),
                    Cell {
                        value,
                        inputs: BTreeSet::new(),
                    },
                );
            } else {
                row.findings.push(format!("{column}:unresolved_sum"));
            }
        }
        row
    }
}

fn stage(rows: Vec<Row>) -> Stage {
    Stage {
        rows,
        fingerprint: String::new(),
        rule: String::new(),
        excluded: 0,
        unresolved: 0,
    }
}

fn scan(
    db: &Connection,
    relation: &str,
    mut read: impl FnMut(i64, Row) -> Result<()>,
) -> Result<()> {
    let mut after = 0_i64;
    loop {
        // Close the read cursor before any operator inserts into a relation.
        let chunk = {
            let mut query = db.prepare_cached(
                "SELECT sequence,body FROM relation WHERE name=?1 AND sequence>?2 ORDER BY sequence LIMIT 64",
            ).map_err(db_error)?;
            let mut cursor = query.query(params![relation, after]).map_err(db_error)?;
            let mut chunk = Vec::new();
            while let Some(row) = cursor.next().map_err(db_error)? {
                chunk.push((
                    row.get(0).map_err(db_error)?,
                    decode(row.get(1).map_err(db_error)?)?,
                ));
            }
            chunk
        };
        if chunk.is_empty() {
            return Ok(());
        }
        for (sequence, row) in chunk {
            read(sequence, row)?;
            after = sequence;
        }
    }
}

fn insert(db: &Connection, name: &str, sequence: &mut u64, row: &Row) -> Result<()> {
    *sequence += 1;
    db.prepare_cached("INSERT INTO relation VALUES (?1,?2,?3)")
        .map_err(db_error)?
        .execute(params![
            name,
            i64::try_from(*sequence).map_err(|_| invalid("workflow row limit reached"))?,
            serde_json::to_vec(row)?
        ])
        .map_err(db_error)?;
    Ok(())
}

fn clear_shuffle(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM shuffle", []).map_err(db_error)?;
    Ok(())
}

fn shuffle(db: &Connection, key: &[u8], sequence: i64, row: &Row) -> Result<()> {
    db.prepare_cached("INSERT INTO shuffle VALUES (?1,?2,?3,?4)")
        .map_err(db_error)?
        .execute(params![key, row.key, sequence, serde_json::to_vec(row)?])
        .map_err(db_error)?;
    Ok(())
}

fn decode(bytes: Vec<u8>) -> Result<Row> {
    Ok(serde_json::from_slice(&bytes)?)
}

fn db_error(error: rusqlite::Error) -> RunError {
    io::Error::other(error).into()
}

fn limit_pages(db: &Connection, scratch_bytes: u64) -> Result<()> {
    // Leave the other half for a rollback journal or staged output files.
    let allowed = (scratch_bytes / 8192) as i64;
    let current: i64 = db
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(db_error)?;
    if current > allowed {
        return Err(RunError::Conflict(
            "reducer checkpoint already exceeds the scratch limit".into(),
        ));
    }
    db.pragma_update(None, "max_page_count", allowed)
        .map_err(db_error)
}

struct Lineage<'a> {
    db: &'a Connection,
    stage: &'a str,
    next: i64,
}

impl Lineage<'_> {
    fn push(&mut self, value: &impl Serialize) -> Result<()> {
        self.db
            .prepare_cached("INSERT INTO lineage VALUES (?1,?2,?3)")
            .map_err(db_error)?
            .execute(params![self.stage, self.next, serde_json::to_vec(value)?])
            .map_err(db_error)?;
        self.next += 1;
        Ok(())
    }
}

fn checkpoint_value<T: serde::de::DeserializeOwned>(
    db: &Connection,
    sql: &str,
    key: impl rusqlite::ToSql,
) -> Result<Option<T>> {
    let bytes: Option<Vec<u8>> = db
        .query_row(sql, [key], |row| row.get(0))
        .optional()
        .map_err(db_error)?;
    Ok(bytes.as_deref().map(serde_json::from_slice).transpose()?)
}

fn verify_existing(path: &Path, request: &str) -> Result<Publication> {
    use std::io::BufRead;
    let result: Publication = crate::store::read_json(&path.join("publication.json"))?;
    if result.request_id != request
        || result.version != 1
        || result.manifest.name != "manifest.jsonl"
    {
        return Err(RunError::Conflict(
            "reducer output is bound to another request".into(),
        ));
    }
    let index = path.join(&result.manifest.name);
    crate::store::verify_file(&index, &result.manifest.sha256, result.manifest.bytes)?;
    for line in io::BufReader::new(File::open(index)?).lines() {
        let entry: serde_json::Value = serde_json::from_str(&line?)?;
        if entry["kind"] != "volume" {
            continue;
        }
        let artifact: Artifact = serde_json::from_value(entry["artifact"].clone())?;
        if !artifact.name.ends_with(".jsonl")
            || !artifact.name.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_' | b'.')
            })
        {
            return Err(invalid("invalid reducer artifact name"));
        }
        crate::store::verify_file(&path.join(&artifact.name), &artifact.sha256, artifact.bytes)?;
    }
    Ok(result)
}

struct Volumes {
    directory: PathBuf,
    name: String,
    number: u64,
    open: Option<(String, BufWriter<File>, u64, u64)>,
}

impl Volumes {
    fn new(directory: &Path, name: &str) -> Self {
        Self {
            directory: directory.to_path_buf(),
            name: name.into(),
            number: 0,
            open: None,
        }
    }

    fn push(&mut self, value: &impl Serialize, manifest: &mut impl Write) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        let size = bytes.len() as u64 + 1;
        if size > VOLUME_BYTES {
            return Err(invalid("workflow row cannot fit in one export volume"));
        }
        if self
            .open
            .as_ref()
            .is_some_and(|(_, _, used, _)| used + size > VOLUME_BYTES)
        {
            self.close(manifest)?;
        }
        if self.open.is_none() {
            self.number += 1;
            let name = format!("{}-{:08}.jsonl", self.name, self.number);
            self.open = Some((
                name.clone(),
                BufWriter::new(create(&self.directory.join(&name))?),
                0,
                0,
            ));
        }
        let (_, file, used, rows) = self.open.as_mut().expect("open volume");
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        *used += size;
        *rows += 1;
        Ok(())
    }

    fn close(&mut self, manifest: &mut impl Write) -> Result<()> {
        if let Some((name, mut file, expected, rows)) = self.open.take() {
            file.flush()?;
            file.get_ref().sync_all()?;
            let (sha256, bytes) = hash_stream(File::open(self.directory.join(&name))?)?;
            if expected != bytes {
                return Err(invalid("workflow volume length differs from its census"));
            }
            json_line(
                manifest,
                &json!({"kind":"volume","relation":self.name,"rows":rows,"artifact":Artifact { name, sha256, bytes }}),
            )?;
        }
        Ok(())
    }
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new().create_new(true).write(true).open(path)
}

fn json_line(mut writer: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    Ok(())
}
