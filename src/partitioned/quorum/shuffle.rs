//! Quorum-fenced map/reduce of a typed relation graph. Each map task emits an
//! indexed pack of buckets; reducers read only their verified slices.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

use super::*;
use crate::business_workflow::spill::{self, ShuffleRow, ShuffleStage};
use crate::extraction::{Format, Plan};

const MAX_BUCKETS: u64 = 128;
const MAX_PIECES: usize = 256;

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Shuffle {
    scope: String,
    plan: Plan,
    buckets: u64,
    scratch_bytes: u64,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Slice {
    offset: u64,
    artifact: Artifact,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    segments: Vec<Segment>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Segment {
    offset: u64,
    sha256: String,
    bytes: u64,
}

struct MapWriter {
    file: BufWriter<File>,
    bytes: u64,
    cuts: Vec<u64>,
}

impl MapWriter {
    fn append(&mut self, data: &[u8], target: u64) -> io::Result<()> {
        let start = self.cuts.last().copied().unwrap_or(0);
        let end = self.bytes + data.len() as u64 + 1;
        if start != self.bytes && end - start > target {
            self.cuts.push(self.bytes);
        }
        self.file.write_all(data)?;
        self.file.write_all(b"\n")?;
        self.bytes = end;
        Ok(())
    }
}

impl Slice {
    fn segment_count(&self) -> usize {
        self.segments.len().max(1)
    }

    fn segment_sizes(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(self.artifact.bytes)
            .take(usize::from(self.segments.is_empty()))
            .chain(self.segments.iter().map(|part| part.bytes))
    }

    fn verified_segments(&self) -> Result<()> {
        if self.segments.len() > 64 {
            return Err(invalid("shuffle slice exceeds its segment metadata budget"));
        }
        let mut next = self.offset;
        for part in &self.segments {
            if part.offset != next || !hash(&part.sha256) || part.bytes == 0 {
                return Err(invalid("shuffle segment is outside its mapper slice"));
            }
            next = next
                .checked_add(part.bytes)
                .ok_or_else(|| invalid("shuffle segment position overflowed"))?;
        }
        if !self.segments.is_empty() && self.offset.checked_add(self.artifact.bytes) != Some(next) {
            return Err(invalid("shuffle segment census is incomplete"));
        }
        Ok(())
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Map {
    attempt: String,
    pack: Artifact,
    buckets: Vec<Option<Slice>>,
    unresolved_inputs: usize,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Bucket {
    attempt: String,
    rows: Artifact,
    lineage: Artifact,
    count: u64,
    excluded: usize,
    unresolved: usize,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
struct ProducerRange {
    first: u64,
    last: u64,
    #[serde(default, skip_serializing_if = "zero_segment")]
    first_segment: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_segment: Option<usize>,
    bytes: u64,
}

fn zero_segment(value: &usize) -> bool {
    *value == 0
}

impl ProducerRange {
    fn full(last: u64) -> Self {
        Self {
            first: 1,
            last,
            first_segment: 0,
            last_segment: None,
            bytes: 0,
        }
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct ReduceLayout {
    pieces: Vec<ProducerRange>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct SortedPiece {
    attempt: String,
    run: Artifact,
    rows: u64,
    unresolved: usize,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Piece {
    Bucket(Bucket),
    Sorted(SortedPiece),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShuffleMaintenance {
    Map {
        node: String,
        #[serde(default)]
        right: bool,
        producer: u64,
    },
    Piece {
        node: String,
        bucket: u64,
        piece: usize,
    },
    Bucket {
        node: String,
        bucket: u64,
    },
    Root,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct ShuffleRoot {
    attempt: String,
    index: Artifact,
    buckets: u64,
    rows: u64,
    output: String,
}

impl Coordinator {
    pub fn start_shuffle(&self, buckets: u64, scratch_bytes: u64) -> Result<Shuffle> {
        let plan = self.pinned_plan()?;
        if !plan
            .workflow
            .as_ref()
            .is_some_and(|workflow| workflow.nodes.iter().any(|node| node.id == workflow.output))
            || !(2..=MAX_BUCKETS).contains(&buckets)
            || !((64 << 20)..=(2_u64 << 40)).contains(&scratch_bytes)
        {
            return Err(invalid(
                "shuffle requires a named workflow output stage and bounded bucket/scratch limits",
            ));
        }
        let config = Shuffle {
            scope: self.extraction_scope()?,
            plan,
            buckets,
            scratch_bytes,
        };
        self.put_once(&self.key("shuffle/config"), &config)?;
        Ok(config)
    }

    pub fn shuffle_map(&self, node: &str, right: bool, producer: u64) -> Result<Map> {
        let config = self.shuffle()?;
        let stage = ShuffleStage::open(&config.plan, node)?;
        let relation = stage.relation(right)?;
        let count = self.producers(&config, relation)?;
        let side = if right { "right" } else { "left" };
        if !(1..=count).contains(&producer) {
            return Err(invalid("shuffle mapper is outside the source relation"));
        }
        let name = format!("shuffle/{node}/map/{side}/{producer:08}");
        self.shuffle_task(&name, |lease, stage_path| {
            let (source, file) = if relation == "records" {
                let (shard, file) = self.open_extraction(producer, Format::Json.name())?;
                (Some(shard), file)
            } else {
                let bucket = self.bucket_result(relation, producer)?;
                (
                    None,
                    self.open_shuffle(&bucket.attempt, &bucket.rows, None)?,
                )
            };
            let input_bytes = file.metadata()?.len();
            // Derived rows are written by the same serializer. Extraction
            // inputs can expand when logical records receive lineage roles.
            let estimated = if source.is_some() {
                input_bytes.saturating_mul(2).saturating_add(1 << 20)
            } else {
                input_bytes
            };
            let offload = estimated > config.scratch_bytes / 2;
            let maximum = if offload {
                estimated.min(2_u64 << 40)
            } else {
                config.scratch_bytes / 2
            };
            let _volume_stage;
            let stage_path = if offload {
                let dir = self.directory(&self.replicas[0], "shuffle/staging", true)?;
                crate::resources::reserve_disk(&dir, maximum.saturating_mul(2))?;
                _volume_stage = tempfile::Builder::new().prefix(".map-").tempdir_in(&dir)?;
                _volume_stage.path()
            } else {
                stage_path
            };
            let mut files: BTreeMap<u64, MapWriter> = BTreeMap::new();
            let segment_bytes = (config.scratch_bytes / 48)
                .max(1 << 20)
                .max(maximum.div_ceil(48));
            let mut rows = 0_u64;
            let mut bytes = 0_u64;
            let mut append = |row: ShuffleRow| -> Result<()> {
                if rows % 256 == 0 {
                    lease.checkpoint()?;
                }
                let bucket = stage.bucket(&row, right, config.buckets)?;
                let data = serde_json::to_vec(&row)?;
                bytes = bytes
                    .checked_add(data.len() as u64 + 1)
                    .ok_or_else(|| invalid("shuffle mapper byte count overflowed"))?;
                if bytes > maximum {
                    return Err(conflict("shuffle mapper reached its staging allowance"));
                }
                use std::collections::btree_map::Entry;
                let file = match files.entry(bucket) {
                    Entry::Occupied(file) => file.into_mut(),
                    Entry::Vacant(slot) => slot.insert(MapWriter {
                        file: BufWriter::new(File::create(
                            stage_path.join(format!("{bucket:08}.part")),
                        )?),
                        bytes: 0,
                        cuts: Vec::new(),
                    }),
                };
                file.append(&data, segment_bytes)?;
                rows += 1;
                Ok(())
            };
            let unresolved_inputs = if let Some(shard) = source {
                spill::shard_rows(file, &shard, &config.plan, &mut append)?
            } else {
                for row in spill::read_rows(file) {
                    append(row?)?;
                }
                0
            };
            let mut buckets: Vec<_> = (0..config.buckets).map(|_| None).collect();
            let packed = stage_path.join("buckets.pack");
            let mut pack = BufWriter::new(File::create(&packed)?);
            let mut offset = 0;
            for (bucket, mut file) in files {
                lease.checkpoint()?;
                file.file.flush()?;
                drop(file.file);
                let path = stage_path.join(format!("{bucket:08}.part"));
                let (sha256, bytes) = hash_stream(File::open(&path)?)?;
                let mut segments = Vec::new();
                if !file.cuts.is_empty() {
                    let mut segment_input = BufReader::new(File::open(&path)?);
                    let mut start = 0;
                    for end in file.cuts.into_iter().chain(std::iter::once(bytes)) {
                        let (sha256, count) = hash_stream((&mut segment_input).take(end - start))?;
                        if count != end - start {
                            return Err(invalid("mapper bytes changed inside a segment"));
                        }
                        segments.push(Segment {
                            offset: offset + start,
                            sha256,
                            bytes: count,
                        });
                        start = end;
                    }
                }
                let copied = io::copy(&mut File::open(&path)?, &mut pack)?;
                if copied != bytes || copied != file.bytes {
                    return Err(invalid("mapper bucket length changed"));
                }
                fs::remove_file(&path)?;
                buckets[bucket as usize] = Some(Slice {
                    offset,
                    artifact: Artifact {
                        name: format!("{bucket:08}.jsonl"),
                        sha256,
                        bytes,
                    },
                    segments,
                });
                offset += bytes;
            }
            pack.flush()?;
            pack.get_ref().sync_all()?;
            let pack = self.copy_shuffle(lease, &packed, "buckets.pack")?;
            if offload {
                self.replicas[0].check()?;
            }
            if pack.bytes != offset {
                return Err(invalid("mapper pack does not match its slice census"));
            }
            Ok(Map {
                attempt: lease.attempt()?,
                pack,
                buckets,
                unresolved_inputs,
            })
        })
    }

    pub fn shuffle_reduce(&self, node: &str, bucket: u64) -> Result<Bucket> {
        let config = self.shuffle()?;
        let stage = Self::reducer(&config, node, bucket)?;
        let name = format!("shuffle/{node}/reduce/{bucket:08}");
        if let Some(done) = self.store.get(&self.key(&format!("{name}/commit")))? {
            return Ok(done);
        }
        let layout = self.reduce_layout(&config, &stage, node, bucket)?;
        if layout.pieces.len() == 1 {
            return self.reduce_piece(&config, &stage, node, bucket, layout.pieces[0], &name);
        }
        if stage.is_aggregate() {
            return self.assemble_aggregate(&stage, node, bucket, layout.pieces.len(), &name);
        }
        let location = format!("shuffle/{node}/piece/{bucket:08}");
        let mut pieces = Vec::with_capacity(layout.pieces.len());
        for piece in 1..=layout.pieces.len() {
            let key = self.key(&format!("{location}/{piece:04}/commit"));
            let result = self.store.get::<Bucket>(&key)?.ok_or_else(|| {
                conflict("shuffle bucket is split; commit all pieces before reducing it")
            })?;
            pieces.push(result);
        }
        self.shuffle_task(&name, |lease, _| {
            let rows =
                self.concatenate_pieces(lease, &pieces, "rows.jsonl", |piece| &piece.rows)?;
            let lineage =
                self.concatenate_pieces(lease, &pieces, "lineage.jsonl", |piece| &piece.lineage)?;
            Ok(Bucket {
                attempt: lease.attempt()?,
                rows,
                lineage,
                count: pieces.iter().map(|piece| piece.count).sum(),
                excluded: pieces.iter().map(|piece| piece.excluded).sum(),
                unresolved: pieces.iter().map(|piece| piece.unresolved).sum(),
            })
        })
    }

    /// Freeze a data-dependent decomposition after all left producers have
    /// committed. Each row belongs to exactly one immutable producer range.
    pub fn shuffle_layout(&self, node: &str, bucket: u64) -> Result<ReduceLayout> {
        let config = self.shuffle()?;
        let stage = Self::reducer(&config, node, bucket)?;
        self.reduce_layout(&config, &stage, node, bucket)
    }

    pub fn shuffle_piece(&self, node: &str, bucket: u64, piece: usize) -> Result<Piece> {
        let config = self.shuffle()?;
        let stage = Self::reducer(&config, node, bucket)?;
        let layout = self.reduce_layout(&config, &stage, node, bucket)?;
        let range = piece
            .checked_sub(1)
            .and_then(|index| layout.pieces.get(index))
            .copied()
            .ok_or_else(|| invalid("shuffle piece is outside the published layout"))?;
        if layout.pieces.len() > 1 && stage.is_aggregate() {
            let name = format!("shuffle/{node}/sort/{bucket:08}/{piece:04}");
            let result = self.shuffle_task(&name, |lease, path| {
                let (rows, unresolved) = spill::sort_aggregate_piece(
                    &stage,
                    path,
                    config.scratch_bytes,
                    |sink| {
                        self.read_bucket_slices(&config, node, false, bucket, range, lease, sink)
                    },
                    || lease.checkpoint(),
                )?;
                let run = self.copy_shuffle(lease, &path.join("sorted.jsonl"), "sorted.jsonl")?;
                Ok(SortedPiece {
                    attempt: lease.attempt()?,
                    run,
                    rows,
                    unresolved,
                })
            })?;
            return Ok(Piece::Sorted(result));
        }
        let name = if layout.pieces.len() == 1 {
            format!("shuffle/{node}/reduce/{bucket:08}")
        } else {
            format!("shuffle/{node}/piece/{bucket:08}/{piece:04}")
        };
        self.reduce_piece(&config, &stage, node, bucket, range, &name)
            .map(Piece::Bucket)
    }

    fn reducer(config: &Shuffle, node: &str, bucket: u64) -> Result<ShuffleStage> {
        if !(1..=config.buckets).contains(&bucket) {
            return Err(invalid("shuffle bucket is outside the reducer cutoff"));
        }
        ShuffleStage::open(&config.plan, node)
    }

    fn reduce_layout(
        &self,
        config: &Shuffle,
        stage: &ShuffleStage,
        node: &str,
        bucket: u64,
    ) -> Result<ReduceLayout> {
        let layout = if stage.is_aggregate() {
            "aggregate-layout-v2"
        } else {
            "layout"
        };
        let key = self.key(&format!("shuffle/{node}/{layout}/{bucket:08}"));
        if let Some(layout) = self.store.get(&key)? {
            return Ok(layout);
        }
        let count = self.producers(config, stage.relation(false)?)?;
        let target = config.scratch_bytes / 12;
        let mut pieces = Vec::new();
        let mut range = ProducerRange::full(0);
        self.visit_maps(config, node, false, 1..=count, || Ok(()), |producer, mapping| {
            if let Some(slice) = &mapping.buckets[(bucket - 1) as usize] {
                slice.verified_segments()?;
                for (segment, bytes) in slice.segment_sizes().enumerate() {
                    if range.bytes != 0 && range.bytes.saturating_add(bytes) > target {
                        pieces.push(range);
                        if pieces.len() >= MAX_PIECES {
                            return Err(conflict("shuffle bucket exceeds the reducer piece limit; increase the scratch allowance or repartition the input"));
                        }
                        range = ProducerRange { first: producer, last: producer, first_segment: segment, last_segment: None, bytes: 0 };
                    }
                    range.last = producer;
                    range.last_segment = Some(segment);
                    range.bytes = range.bytes.checked_add(bytes).ok_or_else(|| invalid("shuffle piece byte count overflowed"))?;
                }
            } else {
                range.last = producer;
                range.last_segment = None;
            }
            Ok(())
        })?;
        pieces.push(range);
        let layout = ReduceLayout { pieces };
        self.put_once(&key, &layout)?;
        Ok(layout)
    }

    fn assemble_aggregate(
        &self,
        stage: &ShuffleStage,
        node: &str,
        bucket: u64,
        pieces: usize,
        task: &str,
    ) -> Result<Bucket> {
        self.shuffle_task(task, |lease, _| {
            let mut runs = Vec::with_capacity(pieces);
            let mut expected_rows = 0_u64;
            let mut unresolved = 0_usize;
            for piece in 1..=pieces {
                lease.checkpoint()?;
                let key = self.key(&format!(
                    "shuffle/{node}/sort/{bucket:08}/{piece:04}/commit"
                ));
                let source = self.store.get::<SortedPiece>(&key)?.ok_or_else(|| {
                    conflict("aggregate bucket is split; commit all sort pieces before reducing it")
                })?;
                if source.run.name != "sorted.jsonl" {
                    return Err(invalid("aggregate piece does not reference a sorted run"));
                }
                expected_rows = expected_rows
                    .checked_add(source.rows)
                    .ok_or_else(|| invalid("aggregate piece census overflowed"))?;
                unresolved = unresolved
                    .checked_add(source.unresolved)
                    .ok_or_else(|| invalid("aggregate unresolved census overflowed"))?;
                runs.push(self.open_shuffle(&source.attempt, &source.run, None)?);
            }
            let attempt = lease.attempt()?;
            let location = format!("shuffle/data/{attempt}");
            let targets = [
                self.directory(&self.replicas[0], &location, true)?,
                self.directory(&self.replicas[1], &location, true)?,
            ];
            for target in &targets {
                crate::resources::reserve_disk(target, expected_rows.saturating_mul(192))?;
            }
            let mut rows = ReplicatedOutput::open(&targets)?;
            let mut edges = ReplicatedOutput::open(&targets)?;
            let (count, consumed) =
                spill::merge_aggregate_pieces(stage, runs, &mut rows, &mut edges, || {
                    lease.checkpoint()
                })?;
            if consumed != expected_rows {
                return Err(invalid(
                    "merged aggregate rows differ from the committed piece census",
                ));
            }
            let rows = rows.publish(&targets, "rows.jsonl")?;
            let lineage = edges.publish(&targets, "lineage.jsonl")?;
            for replica in &self.replicas {
                replica.check()?;
            }
            Ok(Bucket {
                attempt,
                rows,
                lineage,
                count,
                excluded: 0,
                unresolved,
            })
        })
    }

    fn reduce_piece(
        &self,
        config: &Shuffle,
        stage: &ShuffleStage,
        node: &str,
        bucket: u64,
        left: ProducerRange,
        name: &str,
    ) -> Result<Bucket> {
        self.shuffle_task(name, |lease, stage_path| {
            let (count, excluded, unresolved) = spill::run_bucket(
                stage,
                stage_path,
                config.scratch_bytes,
                |right, sink| {
                    let producers = if right {
                        ProducerRange::full(self.producers(config, stage.relation(true)?)?)
                    } else {
                        left
                    };
                    self.read_bucket_slices(config, node, right, bucket, producers, lease, sink)
                },
                || lease.checkpoint(),
            )?;
            let rows = self.copy_shuffle(lease, &stage_path.join("rows.jsonl"), "rows.jsonl")?;
            let lineage =
                self.copy_shuffle(lease, &stage_path.join("lineage.jsonl"), "lineage.jsonl")?;
            Ok(Bucket {
                attempt: lease.attempt()?,
                rows,
                lineage,
                count,
                excluded,
                unresolved,
            })
        })
    }

    fn read_bucket_slices(
        &self,
        config: &Shuffle,
        node: &str,
        right: bool,
        bucket: u64,
        producers: ProducerRange,
        lease: &Lease<'_>,
        sink: &mut dyn FnMut(ShuffleRow) -> Result<()>,
    ) -> Result<()> {
        self.visit_maps(
            config,
            node,
            right,
            producers.first..=producers.last,
            || lease.checkpoint(),
            |producer, mapping| {
                if let Some(slice) = &mapping.buckets[(bucket - 1) as usize] {
                    slice.verified_segments()?;
                    let first = if producer == producers.first {
                        producers.first_segment
                    } else {
                        0
                    };
                    let last = if producer == producers.last {
                        producers.last_segment.unwrap_or(slice.segment_count() - 1)
                    } else {
                        slice.segment_count() - 1
                    };
                    if first > last || last >= slice.segment_count() {
                        return Err(invalid("shuffle reducer range is outside a mapper slice"));
                    }
                    if first == 0 && last + 1 == slice.segment_count() {
                        let read =
                            self.open_shuffle(&mapping.attempt, &mapping.pack, Some(slice))?;
                        for row in spill::read_rows(read.take(slice.artifact.bytes)) {
                            sink(row?)?;
                        }
                    } else {
                        for part in &slice.segments[first..=last] {
                            let segment = Slice {
                                offset: part.offset,
                                artifact: Artifact {
                                    name: slice.artifact.name.clone(),
                                    sha256: part.sha256.clone(),
                                    bytes: part.bytes,
                                },
                                segments: Vec::new(),
                            };
                            let read =
                                self.open_shuffle(&mapping.attempt, &mapping.pack, Some(&segment))?;
                            for row in spill::read_rows(read.take(segment.artifact.bytes)) {
                                sink(row?)?;
                            }
                        }
                    }
                }
                Ok(())
            },
        )
    }

    fn visit_maps(
        &self,
        config: &Shuffle,
        node: &str,
        right: bool,
        range: std::ops::RangeInclusive<u64>,
        mut heartbeat: impl FnMut() -> Result<()>,
        mut visit: impl FnMut(u64, Map) -> Result<()>,
    ) -> Result<()> {
        let end = *range.end();
        let side = if right { "right" } else { "left" };
        for first in range.step_by(16) {
            heartbeat()?;
            let keys: Vec<_> = (first..=end.min(first + 15))
                .map(|producer| {
                    self.key(&format!("shuffle/{node}/map/{side}/{producer:08}/commit"))
                })
                .collect();
            for (offset, mapping) in self.store.get_many::<Map>(&keys)?.into_iter().enumerate() {
                let mapping = mapping.ok_or_else(|| {
                    conflict("every required producer must commit its shuffle map first")
                })?;
                if mapping.buckets.len() != config.buckets as usize
                    || mapping.pack.name != "buckets.pack"
                {
                    return Err(invalid("shuffle map does not match its bucket profile"));
                }
                visit(first + offset as u64, mapping)?;
            }
        }
        Ok(())
    }

    fn concatenate_pieces<'a>(
        &self,
        lease: &Lease<'_>,
        pieces: &'a [Bucket],
        name: &str,
        select: impl Fn(&'a Bucket) -> &'a Artifact,
    ) -> Result<Artifact> {
        let bytes = pieces
            .iter()
            .try_fold(0_u64, |sum, piece| sum.checked_add(select(piece).bytes))
            .ok_or_else(|| invalid("assembled bucket byte count overflowed"))?;
        let mut verified: Option<Artifact> = None;
        let location = format!("shuffle/data/{}", lease.attempt()?);
        for replica in &self.replicas {
            lease.checkpoint()?;
            let directory = self.directory(replica, &location, true)?;
            crate::resources::reserve_disk(&directory, bytes)?;
            let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
            let mut output = BufWriter::new(staged.as_file_mut());
            for piece in pieces {
                let artifact = select(piece);
                let mut input = self.open_shuffle(&piece.attempt, artifact, None)?;
                if io::copy(&mut input, &mut output)? != artifact.bytes {
                    return Err(invalid("shuffle piece changed during assembly"));
                }
                lease.checkpoint()?;
            }
            output.flush()?;
            drop(output);
            staged.as_file().sync_all()?;
            let (sha256, found) = hash_stream(staged.reopen()?)?;
            let artifact = Artifact {
                name: name.into(),
                sha256,
                bytes,
            };
            if found != bytes || verified.as_ref().is_some_and(|prior| prior != &artifact) {
                return Err(invalid("assembled bucket differs between replicas"));
            }
            staged
                .persist_noclobber(directory.join(name))
                .map_err(|error| error.error)?;
            sync_directory(&directory)?;
            replica.check()?;
            verified = Some(artifact);
        }
        verified.ok_or_else(|| conflict("no assembled bucket replicas"))
    }

    pub fn publish_shuffle(&self) -> Result<ShuffleRoot> {
        let config = self.shuffle()?;
        let workflow = config
            .plan
            .workflow
            .as_ref()
            .ok_or_else(|| invalid("missing shuffle workflow"))?;
        self.shuffle_task("shuffle/root", |lease, stage| {
            let path = stage.join("buckets.jsonl");
            let mut index = BufWriter::new(File::create(&path)?);
            let mut rows = 0;
            for bucket in 1..=config.buckets {
                lease.checkpoint()?;
                let result = self.bucket_result(&workflow.output, bucket)?;
                rows += result.count;
                serde_json::to_writer(&mut index, &(bucket, result))?;
                index.write_all(b"\n")?;
            }
            index.flush()?;
            index.get_ref().sync_all()?;
            let artifact = self.copy_shuffle(lease, &path, "buckets.jsonl")?;
            Ok(ShuffleRoot {
                attempt: lease.attempt()?,
                index: artifact,
                buckets: config.buckets,
                rows,
                output: workflow.output.clone(),
            })
        })
    }

    pub fn shuffle_index(&self, mut out: impl Write) -> Result<u64> {
        Ok(io::copy(&mut self.open_shuffle_index()?, &mut out)?)
    }

    pub(super) fn open_shuffle_index(&self) -> Result<File> {
        let config = self.shuffle()?;
        let result: ShuffleRoot = self
            .store
            .get(&self.key("shuffle/root/commit"))?
            .ok_or_else(|| conflict("shuffle root is not published"))?;
        if result.buckets != config.buckets || result.index.name != "buckets.jsonl" {
            return Err(invalid("shuffle root does not match its bucket profile"));
        }
        self.open_shuffle(&result.attempt, &result.index, None)
    }

    pub fn shuffle_export(
        &self,
        node: &str,
        bucket: u64,
        lineage: bool,
        mut out: impl Write,
    ) -> Result<u64> {
        Ok(io::copy(
            &mut self.open_shuffle_export(node, bucket, lineage)?,
            &mut out,
        )?)
    }

    pub(super) fn open_shuffle_export(
        &self,
        node: &str,
        bucket: u64,
        lineage: bool,
    ) -> Result<File> {
        let config = self.shuffle()?;
        ShuffleStage::open(&config.plan, node)?;
        if !(1..=config.buckets).contains(&bucket) {
            return Err(invalid("shuffle export bucket is outside the cutoff"));
        }
        let result = self.bucket_result(node, bucket)?;
        let artifact = if lineage {
            &result.lineage
        } else {
            &result.rows
        };
        self.open_shuffle(&result.attempt, artifact, None)
    }

    pub fn reduce_all(&self, scratch_bytes: u64, destination: &Path) -> Result<spill::Publication> {
        let seal = self.seal()?;
        let _lane = self.compute_lane()?;
        spill::reduce_inputs(
            &self.extraction_scope()?,
            seal.cutoff,
            1,
            &self.scratch,
            scratch_bytes,
            destination,
            |partition| self.open_extraction(partition, Format::Json.name()),
        )
    }

    pub fn reduce_reviewed(
        &self,
        revisions: &std::collections::BTreeMap<u64, u64>,
        scratch_bytes: u64,
        destination: &Path,
    ) -> Result<spill::Publication> {
        if revisions.is_empty() {
            return Err(invalid("reviewed reduction requires at least one explicit review revision"));
        }
        let seal = self.seal()?;
        let _lane = self.compute_lane()?;
        spill::reduce_inputs_with_review_revisions(
            &self.extraction_scope()?,
            seal.cutoff,
            1,
            revisions,
            &self.scratch,
            scratch_bytes,
            destination,
            |partition| self.open_reviewed_extraction(
                partition,
                revisions.get(&partition).copied().unwrap_or(1),
                Format::Json.name(),
            ),
        )
    }

    fn shuffle(&self) -> Result<Shuffle> {
        let scope = self.extraction_scope()?;
        let config: Shuffle = self
            .store
            .get(&self.key("shuffle/config"))?
            .ok_or_else(|| conflict("distributed shuffle is not configured for this batch"))?;
        if config.scope != scope || !(2..=MAX_BUCKETS).contains(&config.buckets) {
            return Err(invalid("shuffle config is outside the sealed batch"));
        }
        Ok(config)
    }

    fn producers(&self, config: &Shuffle, relation: &str) -> Result<u64> {
        if relation == "records" {
            return Ok(self.seal()?.cutoff.partitions);
        }
        Ok(config.buckets)
    }

    fn bucket_result(&self, node: &str, bucket: u64) -> Result<Bucket> {
        self.store
            .get(&self.key(&format!("shuffle/{node}/reduce/{bucket:08}/commit")))?
            .ok_or_else(|| conflict("upstream shuffle bucket is not yet committed"))
    }

    pub fn repair_shuffle_bucket(
        &self,
        node: &str,
        bucket: u64,
        replica_id: &str,
    ) -> Result<Bucket> {
        let config = self.shuffle()?;
        Self::reducer(&config, node, bucket)?;
        let replica = self
            .replicas
            .iter()
            .find(|replica| replica.id == replica_id)
            .ok_or_else(|| invalid("repair destination must be a configured live replica"))?;
        let result = self.bucket_result(node, bucket)?;
        let _lane = self.compute_lane()?;
        for artifact in [&result.rows, &result.lineage] {
            self.repair_shuffle_artifact(replica, &result.attempt, artifact)?;
        }
        Ok(result)
    }

    pub fn maintain_shuffle(&self, request: ShuffleMaintenance) -> Result<Vec<Artifact>> {
        let config = self.shuffle()?;
        let (attempt, artifacts) = match request {
            ShuffleMaintenance::Map {
                node,
                right,
                producer,
            } => {
                let stage = ShuffleStage::open(&config.plan, &node)?;
                if !(1..=self.producers(&config, stage.relation(right)?)?).contains(&producer) {
                    return Err(invalid("invalid shuffle mapper producer"));
                }
                let side = if right { "right" } else { "left" };
                let key = self.key(&format!("shuffle/{node}/map/{side}/{producer:08}/commit"));
                let map = self
                    .store
                    .get::<Map>(&key)?
                    .ok_or_else(|| conflict("shuffle mapper is not committed"))?;
                (map.attempt, vec![map.pack])
            }
            ShuffleMaintenance::Piece {
                node,
                bucket,
                piece,
            } => {
                let stage = Self::reducer(&config, &node, bucket)?;
                let layout = self.reduce_layout(&config, &stage, &node, bucket)?;
                if !(1..=layout.pieces.len()).contains(&piece) {
                    return Err(invalid("shuffle piece is outside the published layout"));
                }
                if layout.pieces.len() == 1 {
                    let result = self.bucket_result(&node, bucket)?;
                    (result.attempt, vec![result.rows, result.lineage])
                } else if stage.is_aggregate() {
                    let key = self.key(&format!(
                        "shuffle/{node}/sort/{bucket:08}/{piece:04}/commit"
                    ));
                    let piece = self
                        .store
                        .get::<SortedPiece>(&key)?
                        .ok_or_else(|| conflict("aggregate piece is not committed"))?;
                    (piece.attempt, vec![piece.run])
                } else {
                    let key = self.key(&format!(
                        "shuffle/{node}/piece/{bucket:08}/{piece:04}/commit"
                    ));
                    let piece = self
                        .store
                        .get::<Bucket>(&key)?
                        .ok_or_else(|| conflict("shuffle piece is not committed"))?;
                    (piece.attempt, vec![piece.rows, piece.lineage])
                }
            }
            ShuffleMaintenance::Bucket { node, bucket } => {
                Self::reducer(&config, &node, bucket)?;
                let result = self.bucket_result(&node, bucket)?;
                (result.attempt, vec![result.rows, result.lineage])
            }
            ShuffleMaintenance::Root => {
                let root = self
                    .store
                    .get::<ShuffleRoot>(&self.key("shuffle/root/commit"))?
                    .ok_or_else(|| conflict("shuffle root is not published"))?;
                (root.attempt, vec![root.index])
            }
        };
        let _lane = self.compute_lane()?;
        for artifact in &artifacts {
            for replica in &self.replicas {
                self.repair_shuffle_artifact(replica, &attempt, artifact)?;
            }
            self.backup_artifact(artifact, || self.open_shuffle(&attempt, artifact, None))?;
        }
        Ok(artifacts)
    }

    fn repair_shuffle_artifact(
        &self,
        replica: &Replica,
        attempt: &str,
        artifact: &Artifact,
    ) -> Result<()> {
        if !valid_shuffle_artifact(attempt, artifact) || !hash(&artifact.sha256) {
            return Err(invalid("invalid committed shuffle artifact identity"));
        }
        if self
            .open_shuffle_copy(replica, attempt, artifact, artifact, 0)
            .is_err()
        {
            let location = format!("shuffle/repairs/{attempt}/{}", artifact.sha256);
            self.repair_artifact(
                replica,
                &location,
                artifact,
                self.open_shuffle(attempt, artifact, None)?,
            )?;
            self.open_shuffle_copy(replica, attempt, artifact, artifact, 0)?;
        }
        Ok(())
    }

    fn copy_shuffle(&self, lease: &Lease<'_>, path: &Path, name: &str) -> Result<Artifact> {
        let (sha256, bytes) = hash_stream(File::open(path)?)?;
        let attempt = lease.attempt()?;
        for replica in &self.replicas {
            lease.checkpoint()?;
            let directory = self.directory(replica, &format!("shuffle/data/{attempt}"), true)?;
            let expected = directory.join(name);
            if !expected.try_exists()? {
                crate::resources::reserve_disk(&directory, bytes)?;
                let mut file = tempfile::NamedTempFile::new_in(&directory)?;
                io::copy(&mut File::open(path)?, &mut file)?;
                file.as_file().sync_all()?;
                file.persist_noclobber(&expected)
                    .map_err(|error| error.error)?;
            }
            crate::store::verify_file(&expected, &sha256, bytes)?;
            sync_directory(&directory)?;
            replica.check()?;
        }
        Ok(Artifact {
            name: name.into(),
            sha256,
            bytes,
        })
    }

    fn open_shuffle(
        &self,
        attempt: &str,
        artifact: &Artifact,
        slice: Option<&Slice>,
    ) -> Result<File> {
        if !valid_shuffle_artifact(attempt, artifact) {
            return Err(invalid("invalid shuffle artifact identity"));
        }
        let (start, expected) = match slice {
            Some(slice)
                if slice
                    .offset
                    .checked_add(slice.artifact.bytes)
                    .is_some_and(|end| end <= artifact.bytes) =>
            {
                (slice.offset, &slice.artifact)
            }
            Some(_) => return Err(invalid("shuffle slice is outside the verified pack")),
            None => (0, artifact),
        };
        for replica in &self.replicas {
            if let Ok(file) = self.open_shuffle_copy(replica, attempt, artifact, expected, start) {
                return Ok(file);
            }
        }
        let mut backup = self
            .backup_artifact_file(artifact)
            .map_err(|_| conflict("no verified shuffle artifact replica or backup is available"))?;
        backup.seek(SeekFrom::Start(start))?;
        if slice.is_some() {
            crate::store::verify_reader(
                (&mut backup).take(expected.bytes),
                &expected.sha256,
                expected.bytes,
                &expected.name,
            )?;
            backup.seek(SeekFrom::Start(start))?;
        }
        Ok(backup)
    }

    fn open_shuffle_copy(
        &self,
        replica: &Replica,
        attempt: &str,
        artifact: &Artifact,
        expected: &Artifact,
        start: u64,
    ) -> Result<File> {
        let open = |location: &str| -> Result<File> {
            let root = self.directory(replica, location, false)?;
            let mut file = File::open(root.join(&artifact.name))?;
            if file.metadata()?.len() != artifact.bytes {
                return Err(invalid("shuffle replica length differs"));
            }
            file.seek(SeekFrom::Start(start))?;
            crate::store::verify_reader(
                (&mut file).take(expected.bytes),
                &expected.sha256,
                expected.bytes,
                &expected.name,
            )?;
            file.seek(SeekFrom::Start(start))?;
            Ok(file)
        };
        open(&format!("shuffle/data/{attempt}")).or_else(|error| {
            if hash(&artifact.sha256) && valid_shuffle_artifact(attempt, artifact) {
                open(&format!("shuffle/repairs/{attempt}/{}", artifact.sha256))
            } else {
                Err(error)
            }
        })
    }

    fn shuffle_task<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        name: &str,
        compute: impl FnOnce(&Lease<'_>, &Path) -> Result<T>,
    ) -> Result<T> {
        self.replicated_task(name, compute)
    }
}

fn valid_shuffle_artifact(attempt: &str, artifact: &Artifact) -> bool {
    hash(attempt)
        && matches!(
            artifact.name.as_str(),
            "buckets.pack" | "rows.jsonl" | "lineage.jsonl" | "buckets.jsonl" | "sorted.jsonl"
        )
}

struct ReplicatedOutput([BufWriter<tempfile::NamedTempFile>; 2]);

impl ReplicatedOutput {
    fn open(targets: &[PathBuf; 2]) -> Result<Self> {
        Ok(Self([
            BufWriter::new(tempfile::NamedTempFile::new_in(&targets[0])?),
            BufWriter::new(tempfile::NamedTempFile::new_in(&targets[1])?),
        ]))
    }

    fn publish(self, targets: &[PathBuf; 2], name: &str) -> Result<Artifact> {
        let mut expected = None;
        for (write, directory) in self.0.into_iter().zip(targets) {
            let staged = write.into_inner().map_err(|error| error.into_error())?;
            staged.as_file().sync_all()?;
            let (sha256, bytes) = hash_stream(staged.reopen()?)?;
            let artifact = Artifact {
                name: name.into(),
                sha256,
                bytes,
            };
            if expected.as_ref().is_some_and(|prior| prior != &artifact) {
                return Err(invalid("streamed reducer artifacts differ across replicas"));
            }
            staged
                .persist_noclobber(directory.join(name))
                .map_err(|error| error.error)?;
            sync_directory(directory)?;
            expected = Some(artifact);
        }
        expected.ok_or_else(|| invalid("reducer output could not be verified"))
    }
}

impl Write for ReplicatedOutput {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for writer in &mut self.0 {
            writer.write_all(data)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        for writer in &mut self.0 {
            writer.flush()?;
        }
        Ok(())
    }
}
