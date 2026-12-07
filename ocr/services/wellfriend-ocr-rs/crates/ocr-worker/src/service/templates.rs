//! Templates built from plain English (architecture §9.4): the API saves a
//! `building` template; the worker leases it (`wf_ocr::templates`), makes
//! the one `build_schema` call through the engine seam
//! ([`crate::engine::PageEngine::build_schema`]), and hands the answer back
//! to `wf_ocr::templates::finish_build`, which checks it with the API's
//! schema rules and stores it. The worker writes no template SQL itself.
//!
//! | The call | Handed back as |
//! |---|---|
//! | a schema | `Built` (the API's rules decide `ready` or `failed schema_invalid`) |
//! | the provider is down or slow | `Retry` after its `retry-after` (else the outage backoff) |
//! | anything else | `Failed` with the engine code (the API maps it to its catalogue) |

use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDateTime;
use ocr_models::scheduler::CostGuard;
use wf_ocr::templates::{self, BuildOutcome, SchemaBuild};

use crate::engine::{PageFailure, RunContext};
use crate::service::worker::Worker;

/// Builds leased per pass.
pub const BUILDS_PER_PASS: i64 = 4;
/// The lease of one build (one model call).
pub const BUILD_LEASE: Duration = Duration::from_secs(120);

impl Worker {
    /// One pass: lease up to [`BUILDS_PER_PASS`] waiting template builds at
    /// `at` (all people's, or `user_id`'s only) and settle each. Returns
    /// (template id, status afterwards) of every build this worker settled.
    pub async fn build_templates(
        &self,
        user_id: Option<&str>,
        at: NaiveDateTime,
    ) -> Vec<(String, &'static str)> {
        if !self.ocr.enabled || self.paused() {
            return Vec::new();
        }
        let leased = templates::lease_builds_for(
            &self.state.pool,
            &self.ocr,
            &self.settings.worker_id,
            user_id,
            BUILDS_PER_PASS,
            BUILD_LEASE,
            at,
        )
        .await;
        let builds = match leased {
            Ok(builds) => builds,
            Err(error) => {
                tracing::error!(target: "ocr_worker", stage = "template", error = %error.detail.as_deref().unwrap_or(&error.message), "template lease failed");
                return Vec::new();
            }
        };
        let mut settled = Vec::new();
        for build in builds {
            let outcome = self.build_one(&build).await;
            match templates::finish_build(
                &self.state.pool,
                &build,
                &self.settings.worker_id,
                outcome,
                at,
            )
            .await
            {
                Ok(Some(status)) => {
                    tracing::info!(target: "ocr_worker", stage = "template", template = %build.id, attempt = build.attempts, status, "template build");
                    settled.push((build.id.clone(), status));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(target: "ocr_worker", stage = "template", template = %build.id, error = %error.detail.as_deref().unwrap_or(&error.message), "template build not saved");
                }
            }
        }
        settled
    }

    async fn build_one(&self, build: &SchemaBuild) -> BuildOutcome {
        // QF-6400: a build runs on the model OCR is switched to; while OCR is
        // off (or the model is not registered yet) it waits like an outage.
        let model = match self.job_model(None).await {
            Ok(model) => model,
            Err(detail) => {
                tracing::warn!(target: "ocr_worker", stage = "template", template = %build.id, detail = %detail.detail(), "no AI model for the template build; it waits");
                return BuildOutcome::Retry {
                    code: ocr_core::OcrErrorCode::EngineUnavailable,
                    after: self.settings.outage_retry,
                };
            }
        };
        let cx = RunContext {
            job_id: build.id.clone(),
            user_id: Some(build.user_id.clone()),
            budget: Some(Arc::new(CostGuard::new(self.page_budget(model.as_ref())))),
            model,
            ..RunContext::default()
        };
        let log = ocr_models::call_log::CallLog::new();
        let built = ocr_models::call_log::logged(
            log.clone(),
            self.engine.build_schema(&build.description, &cx),
        )
        .await;
        // QF-4743 (WF-89): the build's calls are recorded under the
        // template's id, which the daily build quota counts.
        self.record_calls(&build.user_id, Some(&build.id), None, &log, None)
            .await;
        match built {
            Ok(schema) => BuildOutcome::Built(schema),
            Err(PageFailure::Unavailable { retry_after, .. }) => BuildOutcome::Retry {
                code: ocr_core::OcrErrorCode::EngineUnavailable,
                after: retry_after.unwrap_or(self.settings.outage_retry),
            },
            Err(PageFailure::Final { code, .. }) => BuildOutcome::Failed { code },
        }
    }
}
