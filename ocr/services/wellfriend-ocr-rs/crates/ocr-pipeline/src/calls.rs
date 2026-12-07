//! Every model call a stage makes goes through here: the role's route step
//! comes from [`Engine::plan`], the system prompt from the prompt library by
//! the step's prompt version, and the call itself from [`Engine::run_role`]
//! (or [`Engine::run_step`] for ensemble members). Nothing in this crate
//! names a model or a provider.

use std::collections::BTreeMap;
use std::sync::Arc;

use ocr_models::{
    CallContext, Engine, ModelError, ModelErrorKind, ModelRequest, Role, RouteMode, RouteStep,
    StopKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::prompts::{self, Prompt};

/// What a page's model calls cost and did; internal only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CallStats {
    pub calls: u32,
    pub cost_micro_usd: u64,
    /// Calls per role, by role name.
    pub by_role: BTreeMap<String, u32>,
    /// Prompt versions used, by id.
    pub prompts: Vec<String>,
    pub escalations: u32,
    /// A call was refused by the job's cost guard.
    pub budget_refused: bool,
    /// The longest wait a failing provider asked for (`retry-after`), so
    /// the worker can hold off that long before retrying the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

impl CallStats {
    pub fn add(&mut self, other: &CallStats) {
        self.calls += other.calls;
        self.cost_micro_usd += other.cost_micro_usd;
        for (k, v) in &other.by_role {
            *self.by_role.entry(k.clone()).or_default() += v;
        }
        for p in &other.prompts {
            if !self.prompts.contains(p) {
                self.prompts.push(p.clone());
            }
        }
        self.escalations += other.escalations;
        self.budget_refused |= other.budget_refused;
        self.retry_after_ms = self.retry_after_ms.max(other.retry_after_ms);
    }
}

/// A finished call.
pub struct CallResult {
    pub json: Option<Value>,
    pub text: Option<String>,
    pub stop: StopKind,
    pub model_key: String,
    pub escalation: usize,
    pub has_next: bool,
}

pub struct Caller<'a> {
    pub engine: &'a Arc<Engine>,
    pub ctx: &'a CallContext<'a>,
    /// Deterministic per page; used for shadow sampling in plans.
    pub seed: String,
    pub stats: CallStats,
    /// The job's language hints (sanitized BCP-47 tags), passed to the
    /// transcription prompts as hints only.
    pub language_hints: Vec<String>,
}

pub fn prompt_for(role: Role, step: &RouteStep) -> Result<Prompt, ModelError> {
    prompts::lookup(role, &step.prompt_version).ok_or_else(|| {
        ModelError::config(format!("no prompt {} for role {role}", step.prompt_version))
    })
}

impl<'a> Caller<'a> {
    pub fn new(engine: &'a Arc<Engine>, ctx: &'a CallContext<'a>, seed: impl Into<String>) -> Self {
        Caller {
            engine,
            ctx,
            seed: seed.into(),
            stats: CallStats::default(),
            language_hints: Vec::new(),
        }
    }

    /// The cascade step for `role` at `escalation`, and whether a next one exists.
    pub fn step(&self, role: Role, escalation: usize) -> Result<(RouteStep, bool), ModelError> {
        let plan = self.engine.plan(role, self.ctx, &self.seed, escalation)?;
        let step = plan
            .primary
            .first()
            .cloned()
            .ok_or_else(|| ModelError::config(format!("{role}: empty plan")))?;
        Ok((step, plan.has_next))
    }

    /// The ensemble steps for `role`, when its route is an ensemble.
    pub fn ensemble_steps(&self, role: Role) -> Result<Option<Vec<RouteStep>>, ModelError> {
        let plan = self.engine.plan(role, self.ctx, &self.seed, 0)?;
        Ok((plan.mode == RouteMode::Ensemble).then_some(plan.primary))
    }

    fn record(&mut self, role: Role, prompt: &Prompt, cost: u64, escalation: usize) {
        self.stats.calls += 1;
        self.stats.cost_micro_usd += cost;
        *self
            .stats
            .by_role
            .entry(role.as_str().to_owned())
            .or_default() += 1;
        if !self.stats.prompts.iter().any(|p| p == prompt.id) {
            self.stats.prompts.push(prompt.id.to_owned());
        }
        if escalation > 0 {
            self.stats.escalations += 1;
        }
    }

    /// Runs one cascade step. `build` gets the step (for its image long
    /// edge) and the prompt, and returns the request with content and
    /// schema; the system prompt is set from the prompt library.
    pub async fn run(
        &mut self,
        role: Role,
        escalation: usize,
        build: impl FnOnce(&RouteStep, &Prompt) -> Result<ModelRequest, ModelError>,
    ) -> Result<CallResult, ModelError> {
        self.run_prompt(role, escalation, None, build).await
    }

    /// [`Caller::run`] with a prompt chosen by the stage (`None`: the
    /// step's prompt version), for a targeted variant such as the
    /// copy-not-translate re-read. The prompt must serve the role.
    pub async fn run_prompt(
        &mut self,
        role: Role,
        escalation: usize,
        prompt: Option<Prompt>,
        build: impl FnOnce(&RouteStep, &Prompt) -> Result<ModelRequest, ModelError>,
    ) -> Result<CallResult, ModelError> {
        let (step, _) = self.step(role, escalation)?;
        let prompt = match prompt {
            Some(p) if p.role == role => p,
            Some(p) => {
                return Err(ModelError::config(format!(
                    "prompt {} does not serve role {role}",
                    p.id
                )));
            }
            None => prompt_for(role, &step)?,
        };
        let req = build(&step, &prompt)?;
        match self.engine.run_role(req, self.ctx, escalation).await {
            Ok(out) => {
                self.record(role, &prompt, out.result.cost_micro_usd, escalation);
                Ok(CallResult {
                    json: out.result.output.as_json().cloned(),
                    text: out.result.output.as_text().map(str::to_owned),
                    stop: out.result.stop,
                    model_key: out.result.model_key.to_string(),
                    escalation,
                    has_next: out.has_next,
                })
            }
            Err(e) => {
                self.on_error(role, &prompt, &e, escalation);
                Err(e)
            }
        }
    }

    /// Runs one explicit step (an ensemble member).
    pub async fn run_step(
        &self,
        role: Role,
        step: &RouteStep,
        build: impl FnOnce(&RouteStep, &Prompt) -> Result<ModelRequest, ModelError>,
    ) -> (Result<CallResult, ModelError>, Option<(Prompt, u64)>) {
        let prompt = match prompt_for(role, step) {
            Ok(p) => p,
            Err(e) => return (Err(e), None),
        };
        let req = match build(step, &prompt) {
            Ok(r) => r,
            Err(e) => return (Err(e), None),
        };
        let outcome = self.engine.run_step(step, req, self.ctx).await;
        ocr_models::call_log::record(role, step, 0, &outcome);
        match outcome {
            Ok(r) => {
                let cost = r.cost_micro_usd;
                (
                    Ok(CallResult {
                        json: r.output.as_json().cloned(),
                        text: r.output.as_text().map(str::to_owned),
                        stop: r.stop,
                        model_key: r.model_key.to_string(),
                        escalation: 0,
                        has_next: false,
                    }),
                    Some((prompt, cost)),
                )
            }
            Err(e) => {
                let cost = e.cost_micro_usd;
                (Err(e), Some((prompt, cost)))
            }
        }
    }

    /// Books an ensemble member's call.
    pub fn book(&mut self, role: Role, booked: Option<(Prompt, u64)>, err: Option<&ModelError>) {
        if let Some((p, cost)) = booked {
            self.record(role, &p, cost, 0);
        }
        if err.is_some_and(|e| e.kind == ModelErrorKind::BudgetExceeded) {
            self.stats.budget_refused = true;
        }
    }

    fn on_error(&mut self, role: Role, prompt: &Prompt, e: &ModelError, escalation: usize) {
        if let Some(wait) = e.retry_after {
            self.stats.retry_after_ms =
                self.stats.retry_after_ms.max(Some(wait.as_millis() as u64));
        }
        if e.kind == ModelErrorKind::BudgetExceeded {
            self.stats.budget_refused = true;
            return;
        }
        // A failed call that reached the model still cost something; a call
        // deferred to a provider batch has not been made yet.
        if e.cost_micro_usd > 0
            || !matches!(
                e.kind,
                ModelErrorKind::Config | ModelErrorKind::ImageTooLarge | ModelErrorKind::Deferred
            )
        {
            self.record(role, prompt, e.cost_micro_usd, escalation);
        }
    }
}

/// A request with the library's system prompt and no prompt version (the
/// engine fills in the step's).
pub fn request(role: Role, prompt: &Prompt) -> ModelRequest {
    ModelRequest::new(role, prompt.system, "")
}
