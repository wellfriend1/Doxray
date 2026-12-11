//! Distributed native page observations against a single sealed PDF source.

use wellfriendpdf_engine::ContentEngine;

use super::*;
use crate::checkpoints;
use crate::contracts::{SourceFormat, windowed_analysis_reader};

const ARTIFACT: &str = "pdf-window.json";

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct PdfPlan {
    partition: u64,
    occurrence: u64,
    source_sha256: String,
    pages: usize,
    windows: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    protected: bool,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct PdfWindow {
    attempt: String,
    page_range: (usize, usize),
    artifact: Artifact,
}

#[derive(Serialize)]
pub struct PdfProgress {
    plan: PdfPlan,
    committed: Vec<usize>,
    next_window: Option<usize>,
}

impl Coordinator {
    pub fn pdf_password_scope(&self) -> Result<String> {
        self.seal()?;
        Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-pdf-password-v1",
            &self.config.cluster_id,
            &self.config.namespace,
        ))?))
    }

    pub fn plan_pdf_windows(&self, partition: u64, occurrence: u64) -> Result<PdfPlan> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let shard = self.shard(partition)?;
        let key = self.pdf_plan_key(partition, occurrence);
        if let Some(plan) = self.store.get(&key)? {
            return Ok(plan);
        }
        if self.committed(partition)?.is_some() {
            return Err(conflict(
                "PDF window planning requires an unpublished native partition",
            ));
        }
        let _lane = self.compute_lane()?;
        let (receipt, engine) = self.open_window_pdf(&shard, occurrence)?;
        let pages = engine.page_count().map_err(pdf_error)?;
        if pages == 0 {
            return Err(invalid("empty PDF has no pageable work"));
        }
        let source = receipt.source.expect("verified PDF has a source");
        let plan = PdfPlan {
            partition,
            occurrence,
            source_sha256: source.sha256,
            pages,
            windows: checkpoints::pdf_windows(pages).collect(),
            protected: engine.is_encrypted(),
        };
        // Native work must see a separate page plan before claiming the
        // shard. A plan cannot race a claim or change an existing cutoff.
        let written = self.store.txn(
            &[
                self.retained()?,
                Store::absent(&key),
                Store::absent(&self.partition_key(partition, "owner")),
                Store::absent(&self.partition_key(partition, "published")),
            ],
            &[Store::put(&key, &plan, None)?],
        );
        if matches!(written, Ok(true)) || self.store.get::<PdfPlan>(&key)?.as_ref() == Some(&plan) {
            return Ok(plan);
        }
        Err(conflict("PDF window plan lost its native partition fence"))
    }

    pub fn work_pdf_window(
        &self,
        partition: u64,
        occurrence: u64,
        window: usize,
    ) -> Result<PdfWindow> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let shard = self.shard(partition)?;
        let plan = self.pdf_plan(partition, occurrence)?;
        let range = plan.range(window)?;
        let task = Self::pdf_window_task(partition, occurrence, window);
        self.replicated_task(&task, |lease, stage| {
            let (receipt, engine) = self.open_window_pdf(&shard, occurrence)?;
            plan.check(&shard, &receipt)?;
            if engine.is_encrypted() != plan.protected
                || engine.page_count().map_err(pdf_error)? != plan.pages
            {
                return Err(invalid(
                    "PDF page tree differs from its committed window plan",
                ));
            }
            let path = stage.join(ARTIFACT);
            checkpoints::write_pdf_window(
                &path,
                &shard.manifest,
                &receipt,
                &engine,
                plan.pages,
                range,
            )?;
            let (sha256, bytes) = hash_stream(File::open(&path)?)?;
            let artifact = Artifact {
                name: ARTIFACT.into(),
                sha256,
                bytes,
            };
            let attempt = lease.attempt()?;
            self.copy_index(
                &format!("pdf/window-data/{attempt}"),
                &artifact,
                &mut File::open(path)?,
            )?;
            Ok(PdfWindow {
                attempt,
                artifact,
                page_range: range,
            })
        })
    }

    pub fn pdf_window_status(&self, partition: u64, occurrence: u64) -> Result<PdfProgress> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let plan = self.pdf_plan(partition, occurrence)?;
        let mut committed = Vec::new();
        let mut next_window = None;
        for first in (1..=plan.windows.len()).step_by(16) {
            let keys: Vec<_> = (first..=plan.windows.len().min(first + 15))
                .map(|window| {
                    let task = Self::pdf_window_task(partition, occurrence, window);
                    self.key(&format!("{task}/commit"))
                })
                .collect();
            for (offset, window) in self
                .store
                .get_many::<PdfWindow>(&keys)?
                .into_iter()
                .enumerate()
            {
                let index = first + offset;
                match window {
                    Some(window)
                        if window.page_range == plan.range(index)?
                            && window.artifact.name == ARTIFACT =>
                    {
                        committed.push(index)
                    }
                    Some(_) => {
                        return Err(invalid("PDF window publication does not match its plan"));
                    }
                    None if next_window.is_none() => next_window = Some(index),
                    None => {}
                }
            }
        }
        Ok(PdfProgress {
            plan,
            committed,
            next_window,
        })
    }

    pub fn export_pdf_window(
        &self,
        partition: u64,
        occurrence: u64,
        window: usize,
        mut output: impl Write,
    ) -> Result<u64> {
        Ok(io::copy(
            &mut self.open_pdf_window(partition, occurrence, window)?,
            &mut output,
        )?)
    }

    pub(super) fn open_pdf_window(
        &self,
        partition: u64,
        occurrence: u64,
        window: usize,
    ) -> Result<File> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let plan = self.pdf_plan(partition, occurrence)?;
        self.window_file(&plan, window)
    }

    pub(super) fn preload_pdf_windows(
        &self,
        shard: &Shard,
        workspace: &Workspace,
        mut heartbeat: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        for receipt in workspace.receipts()? {
            if receipt
                .source
                .as_ref()
                .is_none_or(|source| source.format != SourceFormat::Pdf)
            {
                continue;
            }
            let key = self.pdf_plan_key(shard.partition, receipt.occurrence);
            let Some(plan) = self.store.get::<PdfPlan>(&key)? else {
                continue;
            };
            plan.check(shard, &receipt)?;
            for (index, &range) in plan.windows.iter().enumerate() {
                heartbeat()?;
                let file = self.window_file(&plan, index + 1)?;
                checkpoints::restore_pdf_window(
                    workspace.root(),
                    &shard.manifest,
                    &receipt,
                    plan.pages,
                    range,
                    file,
                )?;
            }
            checkpoints::finish_pdf_import(
                workspace.root(),
                &shard.manifest,
                &receipt,
                plan.pages,
            )?;
        }
        Ok(())
    }

    fn window_file(&self, plan: &PdfPlan, window: usize) -> Result<File> {
        let result = self.pdf_window_commit(plan, window)?;
        self.open_index_replica(
            &format!("pdf/window-data/{}", result.attempt),
            &result.artifact,
        )
    }

    pub fn maintain_pdf_window(
        &self,
        partition: u64,
        occurrence: u64,
        window: usize,
    ) -> Result<PdfWindow> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let plan = self.pdf_plan(partition, occurrence)?;
        let result = self.pdf_window_commit(&plan, window)?;
        self.maintain_index(
            &format!("pdf/window-data/{}", result.attempt),
            &result.artifact,
        )?;
        Ok(result)
    }

    fn pdf_window_commit(&self, plan: &PdfPlan, window: usize) -> Result<PdfWindow> {
        let task = Self::pdf_window_task(plan.partition, plan.occurrence, window);
        let result = self
            .store
            .get::<PdfWindow>(&self.key(&format!("{task}/commit")))?
            .ok_or_else(|| conflict("a planned PDF page window has not committed"))?;
        if result.page_range != plan.range(window)?
            || result.artifact.name != ARTIFACT
            || !hash(&result.attempt)
        {
            return Err(invalid("PDF window publication does not match its plan"));
        }
        Ok(result)
    }

    fn open_window_pdf(&self, shard: &Shard, occurrence: u64) -> Result<(Receipt, ContentEngine)> {
        if !windowed_analysis_reader(&shard.manifest.reader)
            || !(1..=shard.manifest.cutoff).contains(&occurrence)
        {
            return Err(invalid(
                "PDF window is outside the sealed native reader profile",
            ));
        }
        let scope = self.pdf_password_scope()?;
        let mut failure = None;
        for workspace in self.input_candidates(shard) {
            let opened = (|| -> Result<_> {
                let receipt = workspace
                    .receipts()?
                    .into_iter()
                    .find(|receipt| receipt.occurrence == occurrence)
                    .ok_or_else(|| invalid("PDF is absent from its shard"))?;
                let source = receipt
                    .source
                    .as_ref()
                    .filter(|source| source.format == SourceFormat::Pdf)
                    .ok_or_else(|| invalid("occurrence is not a readable PDF"))?;
                let (file, offset) = if pack::exists(&workspace)? {
                    pack::open_verified_object(&workspace, source)?
                } else {
                    let (_, path) = workspace.open_source(occurrence)?;
                    (File::open(path)?, 0)
                };
                let password = crate::source_password::read_scoped(
                    "DOXRAY_QUORUM_PDF_PASSWORD_DIR",
                    &scope,
                    &source.sha256,
                )?;
                let engine = ContentEngine::open_file_range(
                    file,
                    &source.sha256,
                    offset,
                    source.bytes,
                    password.as_deref().unwrap_or_default(),
                )
                .map_err(pdf_error)?;
                if engine.is_encrypted() && password.is_none() {
                    return Err(invalid(
                        "protected PDF requires an explicitly supplied namespace-scoped password file",
                    ));
                }
                Ok((receipt, engine))
            })();
            match opened {
                Ok(result) => return Ok(result),
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or_else(|| conflict("no verified PDF source replica is available")))
    }

    fn pdf_plan(&self, partition: u64, occurrence: u64) -> Result<PdfPlan> {
        let plan = self
            .store
            .get::<PdfPlan>(&self.pdf_plan_key(partition, occurrence))?
            .ok_or_else(|| conflict("PDF windows have not been planned"))?;
        if plan.partition != partition
            || plan.occurrence != occurrence
            || !hash(&plan.source_sha256)
            || plan.pages == 0
            || plan
                .windows
                .iter()
                .copied()
                .ne(checkpoints::pdf_windows(plan.pages))
        {
            return Err(invalid("invalid committed PDF window plan"));
        }
        Ok(plan)
    }

    fn pdf_plan_key(&self, partition: u64, occurrence: u64) -> String {
        self.partition_key(partition, &format!("pdf/{occurrence:020}/plan"))
    }

    fn pdf_window_task(partition: u64, occurrence: u64, window: usize) -> String {
        format!("shards/{partition:08}/pdf/{occurrence:020}/window/{window:05}")
    }
}

impl PdfPlan {
    fn range(&self, window: usize) -> Result<(usize, usize)> {
        window
            .checked_sub(1)
            .and_then(|index| self.windows.get(index))
            .copied()
            .ok_or_else(|| invalid("PDF window number is outside the committed plan"))
    }

    fn check(&self, shard: &Shard, receipt: &Receipt) -> Result<()> {
        if self.partition != shard.partition
            || self.occurrence != receipt.occurrence
            || receipt.source.as_ref().is_none_or(|source| {
                source.sha256 != self.source_sha256 || source.format != SourceFormat::Pdf
            })
            || self.pages == 0
            || self
                .windows
                .iter()
                .copied()
                .ne(checkpoints::pdf_windows(self.pages))
        {
            return Err(invalid("PDF window plan differs from the sealed source"));
        }
        Ok(())
    }
}

fn pdf_error(error: impl std::fmt::Display) -> RunError {
    RunError::Invalid(format!("sealable PDF page tree is unavailable: {error}"))
}
