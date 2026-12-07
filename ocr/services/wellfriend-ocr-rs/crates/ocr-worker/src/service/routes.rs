//! Model routes from the table (architecture §7.1): the worker reads the
//! active `OcrModelRoute` rows every [`wf_ocr::model_routes::RELOAD_SECONDS`]
//! and runs them once the engine has checked them against its models. It
//! runs its built-in table while the table is empty, and goes back to it
//! whenever the stored table is invalid (a row that is not a route, a
//! structural problem, or a model the engine does not have): an invalid
//! route never runs. Each change is logged (`ocr_routes`; an invalid table
//! as an error for the on-call alert) and reported on the worker's
//! `OcrEngineStatus` row, which the private Admin route editor shows.

use wf_ocr::model_routes::{self, BUILTIN, Loaded};

use crate::service::worker::Worker;

/// What a reload left running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutesRunning {
    /// The stored revision read (`builtin` for an empty table).
    pub read: String,
    /// The revision running: `read`, or `builtin` when it was refused.
    pub running: String,
    /// Why the stored table is not running, when it is not.
    pub note: Option<String>,
}

impl Worker {
    /// Reads the table and, when its revision differs from `last`, runs it
    /// (or the built-in table) and reports what runs. `None` when the table
    /// could not be read: whatever runs keeps running.
    pub async fn reload_routes(&self, last: Option<&RoutesRunning>) -> Option<RoutesRunning> {
        let loaded = match model_routes::load(self.pool()).await {
            Ok(loaded) => loaded,
            Err(error) => {
                tracing::warn!(target: "ocr_routes", error = %error, "the route table could not be read; the current routes keep running");
                return None;
            }
        };
        let read = match &loaded {
            Loaded::Builtin => BUILTIN.to_owned(),
            Loaded::Table { revision, .. } | Loaded::Invalid { revision, .. } => revision.clone(),
        };
        if let Some(last) = last.filter(|last| last.read == read) {
            return Some(last.clone());
        }
        let outcome = match loaded {
            Loaded::Builtin => match self.engine.use_routes(None) {
                Ok(()) => RoutesRunning {
                    read: read.clone(),
                    running: BUILTIN.to_owned(),
                    note: None,
                },
                Err(error) => RoutesRunning {
                    read: read.clone(),
                    running: BUILTIN.to_owned(),
                    note: Some(format!("the built-in routes were refused: {error}")),
                },
            },
            Loaded::Table { revision, table } => match self.engine.use_routes(Some(table)) {
                Ok(()) => RoutesRunning {
                    read: read.clone(),
                    running: revision,
                    note: None,
                },
                Err(error) => RoutesRunning {
                    read: read.clone(),
                    running: BUILTIN.to_owned(),
                    note: Some(format!(
                        "revision {revision} refused by the engine: {error}"
                    )),
                },
            },
            Loaded::Invalid { revision, problems } => {
                let _ = self.engine.use_routes(None);
                RoutesRunning {
                    read: read.clone(),
                    running: BUILTIN.to_owned(),
                    note: Some(format!(
                        "revision {revision} is not a valid route table: {}",
                        problems.join("; ")
                    )),
                }
            }
        };
        match &outcome.note {
            Some(note) => {
                tracing::error!(target: "ocr_routes", stored = %outcome.read, running = %outcome.running, note = %note, "the stored route table was refused; the built-in routes run")
            }
            None => {
                tracing::info!(target: "ocr_routes", running = %outcome.running, "model routes changed")
            }
        }
        if let Err(error) = model_routes::report_status(
            self.pool(),
            &self.settings.worker_id,
            &outcome.running,
            outcome.note.as_deref(),
        )
        .await
        {
            tracing::error!(target: "ocr_worker", error = %error, "route status not reported");
        }
        Some(outcome)
    }
}
