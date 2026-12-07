//! Deterministic model for tests and the golden-set dry run. Replies come
//! from in-memory fixtures keyed by (role, request hash), then per-role
//! defaults, then a fallback closure. Every call is recorded. Replies go
//! through the same output check as real adapters.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::{ModelError, ModelErrorKind};
use crate::model::{RawReply, VisionModel, assemble, check_request};
use crate::types::{
    BatchHandle, BatchPoll, CustomId, Effort, ModelDescriptor, ModelRequest, ModelResult,
    ProviderKind, Role, StopKind, Thinking, TokenUsage,
};

#[derive(Clone, Debug, PartialEq)]
pub struct MockReply {
    pub text: String,
    pub stop: StopKind,
    pub usage: TokenUsage,
}

impl MockReply {
    pub fn text(text: impl Into<String>) -> Self {
        MockReply {
            text: text.into(),
            stop: StopKind::Complete,
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 10,
                ..Default::default()
            },
        }
    }
    pub fn json(value: serde_json::Value) -> Self {
        Self::text(value.to_string())
    }
    pub fn truncated(text: impl Into<String>) -> Self {
        MockReply {
            stop: StopKind::Truncated,
            ..Self::text(text)
        }
    }
    pub fn refused() -> Self {
        MockReply {
            stop: StopKind::Refused,
            ..Self::text("")
        }
    }
    pub fn with_usage(mut self, input: u64, output: u64) -> Self {
        self.usage = TokenUsage {
            input_tokens: input,
            output_tokens: output,
            ..Default::default()
        };
        self
    }
}

pub type MockOutcome = Result<MockReply, ModelError>;
type Fallback = Box<dyn Fn(&ModelRequest, usize) -> MockOutcome + Send + Sync>;

/// What the mock saw, for assertions. No image bytes, only counts and hashes.
#[derive(Clone, Debug, PartialEq)]
pub struct MockCall {
    pub role: Role,
    pub request_hash: String,
    pub prompt_version: String,
    pub max_output_tokens: u32,
    pub effort: Effort,
    pub thinking: Thinking,
    pub text: String,
    pub image_count: usize,
    pub image_long_edges: Vec<u32>,
}

#[derive(Default)]
struct State {
    fixtures: HashMap<(Role, String), VecDeque<MockOutcome>>,
    role_defaults: HashMap<Role, VecDeque<MockOutcome>>,
    calls: Vec<MockCall>,
    batches: HashMap<String, Vec<(CustomId, ModelRequest)>>,
}

pub struct MockModel {
    desc: ModelDescriptor,
    state: Mutex<State>,
    fallback: Option<Fallback>,
}

/// Pops the next outcome; the last one repeats.
fn next(queue: &mut VecDeque<MockOutcome>) -> Option<MockOutcome> {
    if queue.len() > 1 {
        queue.pop_front()
    } else {
        queue.front().cloned()
    }
}

impl MockModel {
    pub fn new(desc: ModelDescriptor) -> Self {
        MockModel {
            desc,
            state: Mutex::new(State::default()),
            fallback: None,
        }
    }

    /// A mock that looks like Claude Haiku 5.5 (same limits and prices) under the key `mock/haiku`.
    pub fn haiku_like() -> Self {
        let mut desc = ModelDescriptor::claude_haiku_5_5();
        desc.key = "mock/haiku".into();
        desc.provider = ProviderKind::Mock;
        Self::new(desc)
    }

    pub fn with_fallback(
        mut self,
        f: impl Fn(&ModelRequest, usize) -> MockOutcome + Send + Sync + 'static,
    ) -> Self {
        self.fallback = Some(Box::new(f));
        self
    }

    /// Queues outcomes for an exact request (role + request hash).
    pub fn fixture(&self, req: &ModelRequest, outcomes: Vec<MockOutcome>) -> &Self {
        self.state
            .lock()
            .unwrap()
            .fixtures
            .insert((req.role, req.hash()), outcomes.into());
        self
    }

    pub fn fixture_by_hash(
        &self,
        role: Role,
        request_hash: &str,
        outcomes: Vec<MockOutcome>,
    ) -> &Self {
        self.state
            .lock()
            .unwrap()
            .fixtures
            .insert((role, request_hash.to_owned()), outcomes.into());
        self
    }

    /// Queues outcomes for any request of `role` without its own fixture.
    pub fn role_default(&self, role: Role, outcomes: Vec<MockOutcome>) -> &Self {
        self.state
            .lock()
            .unwrap()
            .role_defaults
            .insert(role, outcomes.into());
        self
    }

    pub fn calls(&self) -> Vec<MockCall> {
        self.state.lock().unwrap().calls.clone()
    }

    fn outcome(&self, req: &ModelRequest) -> MockOutcome {
        let hash = req.hash();
        let (found, index) = {
            let mut st = self.state.lock().unwrap();
            let index = st.calls.len();
            st.calls.push(MockCall {
                role: req.role,
                request_hash: hash.clone(),
                prompt_version: req.prompt_version.clone(),
                max_output_tokens: req.max_output_tokens,
                effort: req.effort,
                thinking: req.thinking,
                text: req.joined_text(),
                image_count: req.images().count(),
                image_long_edges: req.images().map(|i| i.long_edge()).collect(),
            });
            let found = match st.fixtures.get_mut(&(req.role, hash)) {
                Some(q) => next(q),
                None => st.role_defaults.get_mut(&req.role).and_then(next),
            };
            (found, index)
        };
        match (found, &self.fallback) {
            (Some(o), _) => o,
            (None, Some(f)) => f(req, index),
            (None, None) => Err(ModelError::new(
                ModelErrorKind::NotFound,
                "mock: no fixture for this request",
            )),
        }
    }

    fn reply(&self, req: &ModelRequest, batch: bool) -> Result<ModelResult, ModelError> {
        check_request(&self.desc, req)?;
        let reply = self.outcome(req)?;
        assemble(
            &self.desc,
            req,
            RawReply {
                text: reply.text,
                stop: reply.stop,
                usage: reply.usage,
                refusal_category: None,
                latency: Duration::from_millis(1),
                rate_limit: None,
            },
            batch,
        )
    }
}

#[async_trait]
impl VisionModel for MockModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        self.reply(&req, false)
    }

    async fn submit_batch(
        &self,
        reqs: Vec<(CustomId, ModelRequest)>,
    ) -> Result<BatchHandle, ModelError> {
        let mut st = self.state.lock().unwrap();
        let id = format!("mockbatch_{}", st.batches.len());
        let submitted = reqs.iter().map(|(c, _)| c.clone()).collect();
        let schemas = reqs
            .iter()
            .filter_map(|(c, r)| {
                r.schema.as_ref().map(|s| {
                    (
                        c.clone(),
                        serde_json::json!({"name": s.name, "schema": s.schema}),
                    )
                })
            })
            .collect();
        st.batches.insert(id.clone(), reqs);
        Ok(BatchHandle {
            id,
            provider: ProviderKind::Mock,
            model_key: self.desc.key.clone(),
            submitted,
            schemas,
        })
    }

    async fn poll_batch(&self, handle: &BatchHandle) -> Result<BatchPoll, ModelError> {
        let reqs = self
            .state
            .lock()
            .unwrap()
            .batches
            .get(&handle.id)
            .cloned()
            .ok_or_else(|| ModelError::new(ModelErrorKind::NotFound, "mock: unknown batch"))?;
        let mut out = BTreeMap::new();
        for (custom_id, req) in reqs {
            out.insert(custom_id, self.reply(&req, true));
        }
        Ok(BatchPoll::Ended(out))
    }
}
