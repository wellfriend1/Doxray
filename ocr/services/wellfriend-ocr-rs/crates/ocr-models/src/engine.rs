//! The engine: the one entry point stages use. It owns the registered
//! models (more can be registered while it runs: the AI model registry,
//! QF-6400), the route table (hot-swappable), and per-model scheduling state
//! (token buckets, AIMD limiter, circuit breaker), and applies the retry
//! policy, the job cost guard and the response cache around every call.
//!
//! **Which routes a call runs:** a saved route table when one is set
//! ([`Engine::replace_routes`]: the private Admin route editor, or the table
//! an engine was built with); otherwise the default table on the call's
//! model ([`CallContext::model`]: the model the job was admitted on, which
//! Admin's AI model switch chooses). A call with neither is refused as
//! unavailable, never sent to a model the code picked.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::error::{ModelError, ModelErrorKind};
use crate::model::{VisionModel, check_request};
use crate::routing::{RouteModels, RoutePlan, RouteStep, RouteTable};
use crate::scheduler::{
    AimdLimiter, BreakerConfig, BreakerState, CacheKey, CircuitBreaker, CostGuard, RateBuckets,
    ResponseCache, RetryPolicy, jitter_unit, repair_note,
};
use crate::types::{
    BatchHandle, BatchPoll, ContentPart, CustomId, ModelDescriptor, ModelKey, ModelRequest,
    ModelResult, QualityTier, Role, StopKind, TokenUsage,
};

/// Waits between retries and for rate limits, and tells the time the
/// scheduler uses. Tests use [`RecordingSleeper`], whose clock advances by
/// the waits it records instead of waiting.
#[async_trait]
pub trait Sleeper: Send + Sync {
    async fn sleep(&self, d: Duration);
    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d).await;
    }
}

/// Records requested waits without waiting; its clock runs ahead by the
/// total recorded wait, so rate-limit pauses expire as they would.
#[derive(Default)]
pub struct RecordingSleeper {
    slept: Mutex<Vec<Duration>>,
}

impl RecordingSleeper {
    pub fn slept(&self) -> Vec<Duration> {
        self.slept.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sleeper for RecordingSleeper {
    async fn sleep(&self, d: Duration) {
        self.slept.lock().unwrap().push(d);
        tokio::task::yield_now().await;
    }
    fn now(&self) -> Instant {
        let ahead: Duration = self.slept.lock().unwrap().iter().sum();
        Instant::now() + ahead
    }
}

/// Receives shadow-step outcomes for scoring. Shadow output is never
/// returned to the caller and never charged to the job.
pub trait ShadowSink: Send + Sync {
    fn record(
        &self,
        role: Role,
        step: &RouteStep,
        request_hash: &str,
        outcome: &Result<ModelResult, ModelError>,
    );
}

#[derive(Clone, Copy, Debug)]
pub struct EngineConfig {
    pub retry: RetryPolicy,
    pub breaker: BreakerConfig,
    /// Longest total wait for local rate-limit buckets before giving up.
    pub max_rate_wait: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            retry: RetryPolicy::default(),
            breaker: BreakerConfig::default(),
            max_rate_wait: Duration::from_secs(120),
        }
    }
}

/// Per-call context: who asked, at what tier, against which budget, and on
/// which model (the job's model, pinned when it was admitted).
#[derive(Clone, Copy, Default)]
pub struct CallContext<'a> {
    pub tenant: Option<&'a str>,
    pub tier: Option<QualityTier>,
    pub budget: Option<&'a CostGuard>,
    /// The model whose default routes serve the call when no route table
    /// is saved ([`Engine::default_routes`]).
    pub model: Option<&'a ModelKey>,
}

impl<'a> CallContext<'a> {
    pub fn tier(&self) -> QualityTier {
        self.tier.unwrap_or(QualityTier::Standard)
    }
}

/// The outcome of one cascade step.
#[derive(Debug)]
pub struct RoleOutcome {
    pub result: ModelResult,
    pub step: RouteStep,
    pub escalation: usize,
    /// Whether the caller can escalate to another step.
    pub has_next: bool,
}

struct ModelSlot {
    model: Arc<dyn VisionModel>,
    limiter: AimdLimiter,
    buckets: Mutex<RateBuckets>,
    breaker: Mutex<CircuitBreaker>,
}

fn new_slot(model: Arc<dyn VisionModel>, breaker: BreakerConfig, now: Instant) -> ModelSlot {
    let d = model.descriptor().clone();
    ModelSlot {
        limiter: AimdLimiter::new(d.limits.max_concurrency, 1, d.limits.max_concurrency),
        buckets: Mutex::new(RateBuckets::new(
            d.limits.requests_per_minute,
            d.limits.input_tokens_per_minute,
            d.limits.output_tokens_per_minute,
            now,
        )),
        breaker: Mutex::new(CircuitBreaker::new(breaker)),
        model,
    }
}

pub struct Engine {
    models: RwLock<HashMap<ModelKey, Arc<ModelSlot>>>,
    /// The saved route table, when one is set; `None`: each call's model's
    /// default routes.
    routes: RwLock<Option<Arc<RouteTable>>>,
    /// Each registered model's default routes, built on first use.
    defaults: Mutex<HashMap<ModelKey, Arc<RouteTable>>>,
    cache: Option<Arc<dyn ResponseCache>>,
    sleeper: Arc<dyn Sleeper>,
    shadow_sink: Option<Arc<dyn ShadowSink>>,
    config: EngineConfig,
}

pub struct EngineBuilder {
    models: Vec<Arc<dyn VisionModel>>,
    routes: Option<RouteTable>,
    cache: Option<Arc<dyn ResponseCache>>,
    sleeper: Arc<dyn Sleeper>,
    shadow_sink: Option<Arc<dyn ShadowSink>>,
    config: EngineConfig,
}

impl Default for EngineBuilder {
    fn default() -> Self {
        EngineBuilder {
            models: Vec::new(),
            routes: None,
            cache: None,
            sleeper: Arc::new(TokioSleeper),
            shadow_sink: None,
            config: EngineConfig::default(),
        }
    }
}

impl EngineBuilder {
    pub fn model(mut self, model: Arc<dyn VisionModel>) -> Self {
        self.models.push(model);
        self
    }
    pub fn routes(mut self, routes: RouteTable) -> Self {
        self.routes = Some(routes);
        self
    }
    pub fn cache(mut self, cache: Arc<dyn ResponseCache>) -> Self {
        self.cache = Some(cache);
        self
    }
    pub fn sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }
    pub fn shadow_sink(mut self, sink: Arc<dyn ShadowSink>) -> Self {
        self.shadow_sink = Some(sink);
        self
    }
    pub fn config(mut self, config: EngineConfig) -> Self {
        self.config = config;
        self
    }

    /// Registers the models and validates the route table (when one is
    /// given) against them. Without a table every call runs its model's
    /// default routes ([`CallContext::model`]).
    pub fn build(self) -> Result<Engine, ModelError> {
        let now = self.sleeper.now();
        let mut models = HashMap::new();
        for model in self.models {
            let key = model.descriptor().key.clone();
            let slot = new_slot(model, self.config.breaker, now);
            if models.insert(key.clone(), Arc::new(slot)).is_some() {
                return Err(ModelError::config(format!(
                    "model {key} is registered twice"
                )));
            }
        }
        if let Some(routes) = &self.routes {
            routes.validate_models(|k| models.get(k).map(|s| s.model.descriptor()))?;
        }
        Ok(Engine {
            models: RwLock::new(models),
            routes: RwLock::new(self.routes.map(Arc::new)),
            defaults: Mutex::new(HashMap::new()),
            cache: self.cache,
            sleeper: self.sleeper,
            shadow_sink: self.shadow_sink,
            config: self.config,
        })
    }
}

impl Engine {
    pub fn builder() -> EngineBuilder {
        EngineBuilder::default()
    }

    /// The saved route table, when one is set.
    pub fn routes(&self) -> Option<Arc<RouteTable>> {
        self.routes.read().unwrap().clone()
    }

    /// Hot reload: validates against the registered models, then swaps.
    pub fn replace_routes(&self, routes: RouteTable) -> Result<(), ModelError> {
        {
            let models = self.models.read().unwrap();
            routes.validate_models(|k| models.get(k).map(|s| s.model.descriptor()))?;
        }
        *self.routes.write().unwrap() = Some(Arc::new(routes));
        Ok(())
    }

    /// Drops the saved route table: every call runs its model's default routes.
    pub fn clear_routes(&self) {
        *self.routes.write().unwrap() = None;
    }

    /// Registers a model while the engine runs (the AI model registry). A
    /// model already registered with the same descriptor is kept (with its
    /// scheduling state); a changed descriptor (new prices or limits)
    /// replaces it. Returns whether anything changed.
    pub fn register(&self, model: Arc<dyn VisionModel>) -> bool {
        let key = model.descriptor().key.clone();
        {
            let models = self.models.read().unwrap();
            if models
                .get(&key)
                .is_some_and(|slot| slot.model.descriptor() == model.descriptor())
            {
                return false;
            }
        }
        let slot = Arc::new(new_slot(model, self.config.breaker, self.sleeper.now()));
        self.models.write().unwrap().insert(key.clone(), slot);
        self.defaults.lock().unwrap().remove(&key);
        true
    }

    pub fn has_model(&self, key: &ModelKey) -> bool {
        self.models.read().unwrap().contains_key(key)
    }

    pub fn descriptor(&self, key: &ModelKey) -> Option<ModelDescriptor> {
        self.models
            .read()
            .unwrap()
            .get(key)
            .map(|s| s.model.descriptor().clone())
    }

    /// Every registered model's descriptor, by key.
    pub fn registered(&self) -> Vec<ModelDescriptor> {
        let mut models: Vec<ModelDescriptor> = self
            .models
            .read()
            .unwrap()
            .values()
            .map(|s| s.model.descriptor().clone())
            .collect();
        models.sort_by(|a, b| a.key.cmp(&b.key));
        models
    }

    /// The default route table on `key` (`RouteTable::default_for_model`:
    /// the same shape, prompts and caps on every model; a model whose
    /// thinking cannot be turned off runs those steps with adaptive
    /// thinking), checked against the model's descriptor.
    pub fn default_routes(&self, key: &ModelKey) -> Result<Arc<RouteTable>, ModelError> {
        if let Some(table) = self.defaults.lock().unwrap().get(key) {
            return Ok(table.clone());
        }
        let desc = self
            .descriptor(key)
            .ok_or_else(|| ModelError::config(format!("model {key} is not registered")))?;
        let table = RouteTable::default_for_model(key, desc.thinking.can_turn_off());
        table.validate_models(|k| (k == &desc.key).then_some(&desc))?;
        let table = Arc::new(table);
        self.defaults
            .lock()
            .unwrap()
            .insert(key.clone(), table.clone());
        Ok(table)
    }

    /// The routes that serve a call: the saved table, else the call's
    /// model's default routes.
    pub fn routes_for(&self, ctx: &CallContext<'_>) -> Result<Arc<RouteTable>, ModelError> {
        if let Some(table) = self.routes() {
            return Ok(table);
        }
        match ctx.model {
            Some(key) => self.default_routes(key),
            None => Err(ModelError::config(
                "no model is chosen for this call (no saved route table and no job model)",
            )),
        }
    }

    /// How many registered models have their circuit breaker open or
    /// half-open now (failing, or being probed after failing): above zero,
    /// the engine is degraded (architecture §15.4).
    pub fn open_circuits(&self) -> usize {
        let now = self.sleeper.now();
        self.models
            .read()
            .unwrap()
            .values()
            .filter(|slot| slot.breaker.lock().unwrap().state(now) != BreakerState::Closed)
            .count()
    }

    pub fn concurrency_limit(&self, key: &ModelKey) -> Option<u32> {
        self.models
            .read()
            .unwrap()
            .get(key)
            .map(|s| s.limiter.snapshot().limit)
    }

    fn slot(&self, key: &ModelKey) -> Result<Arc<ModelSlot>, ModelError> {
        self.models
            .read()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| ModelError::config(format!("model {key} is not registered")))
    }

    /// Which step(s) serve this request. Stages call this first to learn
    /// the image long edge and prompt version, then [`Self::run_step`].
    pub fn plan(
        &self,
        role: Role,
        ctx: &CallContext<'_>,
        request_hash: &str,
        escalation: usize,
    ) -> Result<RoutePlan, ModelError> {
        Ok(self
            .routes_for(ctx)?
            .plan(role, ctx.tier(), ctx.tenant, request_hash, escalation)?)
    }

    /// Applies a step's settings to a request and checks it fits.
    pub fn prepare(
        &self,
        step: &RouteStep,
        mut req: ModelRequest,
    ) -> Result<ModelRequest, ModelError> {
        if req.prompt_version.is_empty() {
            req.prompt_version = step.prompt_version.clone();
        } else if req.prompt_version != step.prompt_version {
            return Err(ModelError::config(format!(
                "request prompt version {} does not match the route step's {}",
                req.prompt_version, step.prompt_version
            )));
        }
        req.effort = step.effort;
        req.thinking = step.thinking;
        req.max_output_tokens = step.max_output_tokens;
        if let Some(img) = req.images().find(|i| i.long_edge() > step.image_long_edge) {
            return Err(ModelError::new(
                ModelErrorKind::ImageTooLarge,
                format!(
                    "image long edge {} exceeds the route step's {}",
                    img.long_edge(),
                    step.image_long_edge
                ),
            ));
        }
        let slot = self.slot(&step.model)?;
        check_request(slot.model.descriptor(), &req)?;
        Ok(req)
    }

    /// Runs one cascade step for `req.role`, then samples shadows.
    pub async fn run_role(
        self: &Arc<Self>,
        req: ModelRequest,
        ctx: &CallContext<'_>,
        escalation: usize,
    ) -> Result<RoleOutcome, ModelError> {
        let request_hash = req.hash();
        let plan = self.plan(req.role, ctx, &request_hash, escalation)?;
        if plan.mode == crate::routing::RouteMode::Ensemble {
            return Err(ModelError::config(format!(
                "{} is an ensemble route: use run_ensemble",
                req.role
            )));
        }
        let step = plan.primary[0].clone();
        self.spawn_shadows(&plan, &req, &request_hash);
        let role = req.role;
        let outcome = self.run_step(&step, req, ctx).await;
        crate::call_log::record(role, &step, escalation, &outcome);
        let result = outcome?;
        Ok(RoleOutcome {
            result,
            step,
            escalation,
            has_next: plan.has_next,
        })
    }

    /// Runs every step of an ensemble route in parallel (consensus reads).
    pub async fn run_ensemble(
        self: &Arc<Self>,
        req: ModelRequest,
        ctx: &CallContext<'_>,
    ) -> Result<Vec<(RouteStep, Result<ModelResult, ModelError>)>, ModelError> {
        let request_hash = req.hash();
        let plan = self.plan(req.role, ctx, &request_hash, 0)?;
        self.spawn_shadows(&plan, &req, &request_hash);
        let runs = plan.primary.iter().map(|step| {
            let req = req.clone();
            async move {
                let role = req.role;
                let outcome = self.run_step(step, req, ctx).await;
                crate::call_log::record(role, step, 0, &outcome);
                (step.clone(), outcome)
            }
        });
        Ok(futures_util::future::join_all(runs).await)
    }

    fn spawn_shadows(self: &Arc<Self>, plan: &RoutePlan, req: &ModelRequest, request_hash: &str) {
        let Some(sink) = self.shadow_sink.clone() else {
            return;
        };
        for step in &plan.shadows {
            let step = step.clone();
            let engine = Arc::clone(self);
            let sink = sink.clone();
            let mut req = req.clone();
            req.prompt_version = String::new();
            let hash = request_hash.to_owned();
            tokio::spawn(async move {
                let outcome = engine
                    .run_step(&step, req.clone(), &CallContext::default())
                    .await;
                sink.record(req.role, &step, &hash, &outcome);
            });
        }
    }

    /// One step with the full reliability stack.
    pub async fn run_step(
        &self,
        step: &RouteStep,
        req: ModelRequest,
        ctx: &CallContext<'_>,
    ) -> Result<ModelResult, ModelError> {
        let slot = self.slot(&step.model)?;
        let desc = slot.model.descriptor();
        let mut req = self.prepare(step, req)?;
        let policy = self.config.retry;
        let cache_key = CacheKey::new(&desc.key, &req.prompt_version, &req.canonical_bytes());
        let use_cache = req.cache.response_cache && self.cache.is_some();
        if use_cache
            && let Some(cache) = &self.cache
            && let Some(mut hit) = cache.get(&cache_key).await
        {
            hit.cached = true;
            hit.cost_micro_usd = 0;
            return Ok(hit);
        }
        let class = req.role.spend_class();
        // The batch path: answered from an earlier batch, or deferred to the next.
        if let Some(batch) = crate::deferral::current() {
            if let Some(result) = batch.result(&cache_key).await {
                if let Some(guard) = ctx.budget {
                    guard.record(class, result.cost_micro_usd);
                }
                return Ok(result);
            }
            batch.defer(step, &cache_key, &req);
            return Err(ModelError::new(
                ModelErrorKind::Deferred,
                "deferred to a provider batch",
            ));
        }
        let mut total_usage = TokenUsage::default();
        let mut total_cost = 0u64;
        let (mut attempts, mut transient, mut repairs, mut truncations) = (0u32, 0u32, 0u32, 0u32);
        let mut last_truncated: Option<ModelResult> = None;
        let finish = |mut r: ModelResult, usage: TokenUsage, cost: u64, attempts: u32| {
            r.usage = usage;
            r.cost_micro_usd = cost;
            r.attempts = attempts;
            r
        };
        loop {
            let est_in = req.estimate_input_tokens();
            let est_out = u64::from(req.max_output_tokens);
            if let Some(guard) = ctx.budget
                && let Err(e) = guard.check(class, desc.price.estimate(est_in, est_out))
            {
                // A truncation retry the budget cannot afford returns what we have.
                if let Some(r) = last_truncated.take() {
                    return Ok(finish(r, total_usage, total_cost, attempts));
                }
                return Err(e.with_spend(total_usage, total_cost));
            }
            if !slot.breaker.lock().unwrap().allow(self.sleeper.now()) {
                return Err(ModelError::new(
                    ModelErrorKind::CircuitOpen,
                    format!("{} is failing; the circuit is open", desc.key),
                )
                .with_spend(total_usage, total_cost));
            }
            let mut waited = Duration::ZERO;
            let reservation = loop {
                let attempt =
                    slot.buckets
                        .lock()
                        .unwrap()
                        .try_reserve(est_in, est_out, self.sleeper.now());
                match attempt {
                    Ok(r) => break r,
                    Err(wait) if waited + wait <= self.config.max_rate_wait => {
                        waited += wait;
                        self.sleeper.sleep(wait).await;
                    }
                    Err(_) => {
                        slot.breaker.lock().unwrap().on_neutral();
                        return Err(ModelError::new(
                            ModelErrorKind::RateLimited,
                            "local rate limit wait too long",
                        )
                        .with_spend(total_usage, total_cost));
                    }
                }
            };
            let outcome = {
                let _permit = slot.limiter.acquire().await;
                attempts += 1;
                slot.model.run(req.clone()).await
            };
            let now = self.sleeper.now();
            {
                let (usage, observed) = match &outcome {
                    Ok(r) => (r.usage, r.rate_limit),
                    Err(e) => (e.usage, e.rate_limit.as_deref().copied()),
                };
                let mut buckets = slot.buckets.lock().unwrap();
                buckets.settle(reservation, usage.prompt_tokens(), usage.output_tokens, now);
                if let Some(obs) = observed {
                    buckets.observe(&obs, now);
                }
            }
            let (spent_usage, spent_cost) = match &outcome {
                Ok(r) => (r.usage, r.cost_micro_usd),
                Err(e) => (e.usage, e.cost_micro_usd),
            };
            total_usage.add(&spent_usage);
            total_cost += spent_cost;
            if let Some(guard) = ctx.budget {
                guard.record(class, spent_cost);
            }
            match outcome {
                Ok(r) => {
                    slot.limiter.on_success();
                    slot.breaker.lock().unwrap().on_success();
                    if r.stop == StopKind::Truncated
                        && truncations < policy.truncation_retries
                        && req.max_output_tokens < desc.max_output_tokens
                    {
                        truncations += 1;
                        req.max_output_tokens = req
                            .max_output_tokens
                            .saturating_mul(2)
                            .min(desc.max_output_tokens);
                        last_truncated = Some(r);
                        continue;
                    }
                    let r = finish(r, total_usage, total_cost, attempts);
                    if use_cache
                        && r.stop == StopKind::Complete
                        && let Some(cache) = &self.cache
                    {
                        cache.put(&cache_key, &r).await;
                    }
                    return Ok(r);
                }
                Err(e) => {
                    if e.kind.overload_signal() {
                        slot.limiter.on_overload();
                    }
                    {
                        let mut breaker = slot.breaker.lock().unwrap();
                        if e.kind.breaker_failure() {
                            breaker.on_failure(now);
                        } else if e.kind.output_shape() {
                            breaker.on_success();
                        } else {
                            breaker.on_neutral();
                        }
                    }
                    if e.kind.output_shape() {
                        slot.limiter.on_success();
                    }
                    if e.transient() && transient < policy.max_transient_retries {
                        let wait = policy.backoff(transient, e.retry_after, jitter_unit());
                        transient += 1;
                        self.sleeper.sleep(wait).await;
                        continue;
                    }
                    if e.kind.output_shape()
                        && repairs < policy.output_repair_retries
                        && req.schema.is_some()
                    {
                        repairs += 1;
                        req.content.push(ContentPart::Text(repair_note(&e.detail)));
                        continue;
                    }
                    return Err(e.with_spend(total_usage, total_cost));
                }
            }
        }
    }

    /// Submits a provider batch for one step (half price, asynchronous).
    pub async fn submit_batch(
        &self,
        step: &RouteStep,
        reqs: Vec<(CustomId, ModelRequest)>,
    ) -> Result<BatchHandle, ModelError> {
        let slot = self.slot(&step.model)?;
        let prepared = reqs
            .into_iter()
            .map(|(id, r)| self.prepare(step, r).map(|r| (id, r)))
            .collect::<Result<Vec<_>, _>>()?;
        slot.model.submit_batch(prepared).await
    }

    pub async fn poll_batch(&self, handle: &BatchHandle) -> Result<BatchPoll, ModelError> {
        self.slot(&handle.model_key)?.model.poll_batch(handle).await
    }
}
