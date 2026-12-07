//! Roles and routing (docs/ocr/rust-engine-plan.md §5.3): the route table
//! contract shared by the engine (`ocr-models`, which runs it), the worker
//! (which loads it from the `OcrModelRoute` table) and the private Admin
//! route editor (which checks it before saving; architecture §7.1). A route
//! maps (role, quality tier, optional tenant) to an ordered chain of steps.
//!
//! The table is validated twice: on its own here ([`RouteTable::from_config`],
//! the structural rules every editor and loader applies), and against the
//! registered model descriptors when the engine takes it
//! (`ocr_models::routing::RouteModels::validate_models`).
//!
//! - **Cascade:** step `escalation` of the chain; the caller asks for the
//!   next level when verification fails or the model refuses.
//! - **Ensemble:** every non-shadow step, for parallel consensus reads.
//! - **Shadow:** steps marked `shadow` run on a deterministic sample of
//!   requests (by request hash); their output is scored, never returned.
use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Internal model identifier, `provider/model` (`anthropic/<provider model id>`;
/// the ids come from the AI model registry, `wf_ocr::ai_models`).
/// Never returned to users (architecture §7.2 white-label rule).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelKey(pub String);

impl ModelKey {
    pub fn new(key: impl Into<String>) -> Self {
        ModelKey(key.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for ModelKey {
    fn from(value: &str) -> Self {
        ModelKey(value.to_owned())
    }
}

/// What a stage asks for (plan §5.3). Stages name a role, never a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Transcribe,
    TranscribeRegion,
    Reread,
    ConsensusRead,
    LayoutHint,
    TableStructure,
    Classify,
    Extract,
    Repair,
    BuildSchema,
    Verify,
}

impl Role {
    pub const ALL: [Role; 11] = [
        Role::Transcribe,
        Role::TranscribeRegion,
        Role::Reread,
        Role::ConsensusRead,
        Role::LayoutHint,
        Role::TableStructure,
        Role::Classify,
        Role::Extract,
        Role::Repair,
        Role::BuildSchema,
        Role::Verify,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Transcribe => "transcribe",
            Role::TranscribeRegion => "transcribe_region",
            Role::Reread => "reread",
            Role::ConsensusRead => "consensus_read",
            Role::LayoutHint => "layout_hint",
            Role::TableStructure => "table_structure",
            Role::Classify => "classify",
            Role::Extract => "extract",
            Role::Repair => "repair",
            Role::BuildSchema => "build_schema",
            Role::Verify => "verify",
        }
    }

    /// Re-reads and repairs draw on the capped second-pass budget
    /// (architecture §11.4); everything else is first-pass spend.
    pub fn spend_class(self) -> SpendClass {
        match self {
            Role::Reread | Role::Repair => SpendClass::Repair,
            _ => SpendClass::FirstPass,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendClass {
    FirstPass,
    Repair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityTier {
    Fast,
    Standard,
    High,
}

/// Provider effort level. Ordered, so `effort <= Effort::High` reads naturally.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thinking {
    Off,
    Adaptive,
}

pub const ROUTE_CONFIG_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowSpec {
    /// Share of requests that also run this step, in (0, 1].
    pub sample_rate: f64,
}

/// One step of a route. Unknown fields are refused, so a misspelt optional
/// setting in an edited table is an error rather than silently ignored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteStep {
    pub model: ModelKey,
    pub effort: Effort,
    pub thinking: Thinking,
    pub max_output_tokens: u32,
    /// Long edge the raster stage scales images to for this step.
    pub image_long_edge: u32,
    /// Transcription steps: cut the page into tiles when its median letter
    /// height at this step's image size is under this many pixels (`None`:
    /// the pipeline's default, 12). Tuned per step and tier on the golden
    /// set (docs/ocr/quality.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_min_text_height_px: Option<f64>,
    pub prompt_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowSpec>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMode {
    #[default]
    Cascade,
    Ensemble,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub role: Role,
    pub tier: QualityTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    #[serde(default)]
    pub mode: RouteMode,
    pub steps: Vec<RouteStep>,
}

impl Route {
    /// The non-shadow steps, in order.
    pub fn chain(&self) -> impl Iterator<Item = &RouteStep> {
        self.steps.iter().filter(|s| s.shadow.is_none())
    }

    pub fn shadows(&self) -> impl Iterator<Item = &RouteStep> {
        self.steps.iter().filter(|s| s.shadow.is_some())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConfig {
    pub version: u32,
    pub routes: Vec<Route>,
}

/// A route's chain as one `OcrModelRoute` row stores it (`chain`): its mode
/// and steps. A bare array of steps reads as a cascade.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteChain {
    #[serde(default)]
    pub mode: RouteMode,
    pub steps: Vec<RouteStep>,
}

impl RouteChain {
    pub fn of(route: &Route) -> Self {
        RouteChain {
            mode: route.mode,
            steps: route.steps.clone(),
        }
    }

    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    pub fn from_value(value: &serde_json::Value) -> Result<Self, serde_json::Error> {
        match value {
            serde_json::Value::Array(_) => Ok(RouteChain {
                mode: RouteMode::Cascade,
                steps: serde_json::from_value(value.clone())?,
            }),
            other => serde_json::from_value(other.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid route table: {}", problems.join("; "))]
pub struct RouteError {
    pub problems: Vec<String>,
}

impl RouteError {
    fn one(problem: impl Into<String>) -> Self {
        RouteError {
            problems: vec![problem.into()],
        }
    }
}

/// One problem of a route table and the place it names: a route (`role`,
/// `tier`, `tenant`), one of its `steps` by index, and a field (a step's
/// `model`, `prompt_version`, `max_output_tokens`, `image_long_edge`,
/// `tile_min_text_height_px` or `shadow`; a route's `tenant`, `mode`, `steps`
/// or `tier`; the table's `version`). A role without its standard-tier route
/// names only the role; a table that is not a route config names nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RouteProblem {
    pub text: String,
    pub role: Option<Role>,
    pub tier: Option<QualityTier>,
    pub tenant: Option<String>,
    pub step: Option<usize>,
    pub field: Option<&'static str>,
}

impl RouteProblem {
    /// A problem that names no place.
    pub fn general(text: impl Into<String>) -> Self {
        RouteProblem {
            text: text.into(),
            role: None,
            tier: None,
            tenant: None,
            step: None,
            field: None,
        }
    }
}

/// A model a worker engine can run, with the limits a route step must stay
/// within: what the private Admin route form offers. Production models are
/// the tested entries of the AI model registry (`wf_ocr::ai_models`, edited
/// from Admin; no model id is fixed in code, QF-6400); staging
/// (`WELLFRIEND_OCR_ENGINE=mock`) has the one [`MOCK_MODEL_KEY`]. The engine
/// still checks every table against its own descriptors
/// (`ocr_models::RouteModels::validate_models`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EngineModel {
    pub key: String,
    /// The `WELLFRIEND_OCR_ENGINE` value whose workers register it.
    pub engine: String,
    pub max_output_tokens: u32,
    pub max_image_long_edge: u32,
}

/// The staging engine's one model (`WELLFRIEND_OCR_ENGINE=mock`): no provider.
pub const MOCK_MODEL_KEY: &str = "mock/haiku";

/// What to run for one request.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutePlan {
    pub role: Role,
    pub mode: RouteMode,
    /// One step for a cascade, every chain step for an ensemble.
    pub primary: Vec<RouteStep>,
    /// Shadow steps sampled for this request (first pass only).
    pub shadows: Vec<RouteStep>,
    pub escalation: usize,
    /// Whether a cascade has another step after this one.
    pub has_next: bool,
}

type RouteKey = (Role, QualityTier, Option<String>);

#[derive(Clone, Debug, PartialEq)]
pub struct RouteTable {
    routes: BTreeMap<RouteKey, Route>,
}

fn valid_tenant(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 128
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Deterministic sampling: the same request and step always decide alike.
pub fn shadow_sampled(request_hash: &str, step: &RouteStep) -> bool {
    let Some(spec) = step.shadow else {
        return false;
    };
    if spec.sample_rate >= 1.0 {
        return true;
    }
    let mut h = Sha256::new();
    h.update(request_hash.as_bytes());
    h.update(b"\0");
    h.update(step.model.as_str().as_bytes());
    h.update(b"\0");
    h.update(step.prompt_version.as_bytes());
    let digest = h.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    let unit = (u64::from_be_bytes(first) >> 11) as f64 / (1u64 << 53) as f64;
    unit < spec.sample_rate
}

impl RouteTable {
    pub fn from_json(text: &str) -> Result<Self, RouteError> {
        let config: RouteConfig = serde_json::from_str(text)
            .map_err(|e| RouteError::one(format!("not a route config: {e}")))?;
        Self::from_config(config)
    }

    /// Structural validation: version, a standard-tier default for every
    /// role, no duplicates, sane steps.
    pub fn from_config(config: RouteConfig) -> Result<Self, RouteError> {
        Self::check(config).map_err(|problems| RouteError {
            problems: problems.into_iter().map(|p| p.text).collect(),
        })
    }

    /// [`Self::from_config`] with each problem's place: the route, step and
    /// field it names (the private Admin route form shows it next to that
    /// field). The texts are exactly [`RouteError::problems`].
    pub fn check(config: RouteConfig) -> Result<Self, Vec<RouteProblem>> {
        let mut problems = Vec::new();
        if config.version != ROUTE_CONFIG_VERSION {
            problems.push(RouteProblem {
                field: Some("version"),
                ..RouteProblem::general(format!("version must be {ROUTE_CONFIG_VERSION}"))
            });
        }
        let mut routes = BTreeMap::new();
        for route in config.routes {
            let label = format!(
                "{}/{:?}/{}",
                route.role,
                route.tier,
                route.tenant.as_deref().unwrap_or("*")
            );
            let at = |step: Option<usize>, field: &'static str, text: String| RouteProblem {
                text,
                role: Some(route.role),
                tier: Some(route.tier),
                tenant: route.tenant.clone(),
                step,
                field: Some(field),
            };
            if let Some(t) = &route.tenant
                && !valid_tenant(t)
            {
                problems.push(at(
                    None,
                    "tenant",
                    format!("{label}: tenant id must be 1-128 of [A-Za-z0-9_-]"),
                ));
            }
            let chain = route.chain().count();
            if chain == 0 {
                problems.push(at(
                    None,
                    "steps",
                    format!("{label}: needs at least one non-shadow step"),
                ));
            }
            if route.mode == RouteMode::Ensemble && chain < 2 {
                problems.push(at(
                    None,
                    "mode",
                    format!("{label}: an ensemble needs at least two non-shadow steps"),
                ));
            }
            for (i, step) in route.steps.iter().enumerate() {
                let mut problem = |field: &'static str, text: String| {
                    problems.push(at(Some(i), field, format!("{label} step {i}: {text}")))
                };
                if !step.model.as_str().contains('/') || step.model.as_str().len() > 200 {
                    problem("model", "model key must look like provider/model".into());
                }
                if step.prompt_version.is_empty() || step.prompt_version.len() > 128 {
                    problem(
                        "prompt_version",
                        "prompt_version must be 1-128 characters".into(),
                    );
                }
                if step.max_output_tokens == 0 {
                    problem(
                        "max_output_tokens",
                        "max_output_tokens must be positive".into(),
                    );
                }
                if !(64..=8192).contains(&step.image_long_edge) {
                    problem("image_long_edge", "image_long_edge must be 64-8192".into());
                }
                if let Some(t) = step.tile_min_text_height_px
                    && !(t.is_finite() && (4.0..=64.0).contains(&t))
                {
                    problem(
                        "tile_min_text_height_px",
                        "tile_min_text_height_px must be 4-64".into(),
                    );
                }
                if let Some(s) = step.shadow
                    && !(s.sample_rate.is_finite() && s.sample_rate > 0.0 && s.sample_rate <= 1.0)
                {
                    problem("shadow", "shadow sample_rate must be in (0, 1]".into());
                }
            }
            let key = (route.role, route.tier, route.tenant.clone());
            let duplicate = at(None, "tier", format!("{label}: duplicate route"));
            if routes.insert(key, route).is_some() {
                problems.push(duplicate);
            }
        }
        for role in Role::ALL {
            if !routes.contains_key(&(role, QualityTier::Standard, None)) {
                problems.push(RouteProblem {
                    role: Some(role),
                    ..RouteProblem::general(format!(
                        "{role}: missing the standard-tier default route"
                    ))
                });
            }
        }
        if problems.is_empty() {
            Ok(RouteTable { routes })
        } else {
            Err(problems)
        }
    }

    /// Every route, in key order.
    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.routes.values()
    }

    pub fn to_config(&self) -> RouteConfig {
        RouteConfig {
            version: ROUTE_CONFIG_VERSION,
            routes: self.routes.values().cloned().collect(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_config()).unwrap_or_default()
    }

    /// Tenant override, then the tier default, then the standard default.
    pub fn resolve(&self, role: Role, tier: QualityTier, tenant: Option<&str>) -> Option<&Route> {
        tenant
            .and_then(|t| self.routes.get(&(role, tier, Some(t.to_owned()))))
            .or_else(|| self.routes.get(&(role, tier, None)))
            .or_else(|| self.routes.get(&(role, QualityTier::Standard, None)))
    }

    pub fn plan(
        &self,
        role: Role,
        tier: QualityTier,
        tenant: Option<&str>,
        request_hash: &str,
        escalation: usize,
    ) -> Result<RoutePlan, RouteError> {
        let route = self
            .resolve(role, tier, tenant)
            .ok_or_else(|| RouteError::one(format!("{role}: no route")))?;
        let chain: Vec<RouteStep> = route.chain().cloned().collect();
        let (primary, has_next) = match route.mode {
            RouteMode::Cascade => {
                let step = chain.get(escalation).cloned().ok_or_else(|| {
                    RouteError::one(format!("{role}: the cascade has no step {escalation}"))
                })?;
                (vec![step], escalation + 1 < chain.len())
            }
            RouteMode::Ensemble => {
                if escalation > 0 {
                    return Err(RouteError::one(format!(
                        "{role}: an ensemble does not escalate"
                    )));
                }
                (chain, false)
            }
        };
        let shadows = if escalation == 0 {
            route
                .shadows()
                .filter(|s| shadow_sampled(request_hash, s))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Ok(RoutePlan {
            role,
            mode: route.mode,
            primary,
            shadows,
            escalation,
            has_next,
        })
    }

    /// The default shape on one model (the AI model switch: Admin picks the
    /// model, `wf_ocr::ai_models`; the route shape never changes with it).
    /// Copying and labelling roles run at low effort with thinking off;
    /// extract, repair and build_schema run at medium effort with adaptive
    /// thinking. The high tier reads consensus as a two-scale ensemble. Caps
    /// follow architecture §7.1; repair and build_schema get 4,000 because
    /// their thinking counts toward the cap.
    pub fn default_for(model: &ModelKey) -> Self {
        Self::default_for_model(model, true)
    }

    /// [`Self::default_for`] for a model that can (`thinking_off`) or cannot
    /// run with thinking off: one whose thinking is always on runs the
    /// thinking-off steps with adaptive thinking at the same low effort.
    /// Prompts, caps, image sizes and the route shape stay the same.
    pub fn default_for_model(model: &ModelKey, thinking_off: bool) -> Self {
        let mut table = Self::default_shape(model);
        if !thinking_off {
            for route in table.routes.values_mut() {
                for step in &mut route.steps {
                    step.thinking = Thinking::Adaptive;
                }
            }
        }
        table
    }

    fn default_shape(model: &ModelKey) -> Self {
        let step = |role: Role, effort: Effort, thinking: Thinking, max: u32| RouteStep {
            model: model.clone(),
            effort,
            thinking,
            max_output_tokens: max,
            image_long_edge: 1568,
            tile_min_text_height_px: None,
            // QF-9607: transcription defaults to `transcribe-v2` (questions never as tables).
            prompt_version: if role == Role::Transcribe {
                "transcribe-v2".to_owned()
            } else {
                format!("{}-v1", role.as_str())
            },
            shadow: None,
        };
        let (low, off) = (Effort::Low, Thinking::Off);
        let mut routes: Vec<Route> = Role::ALL
            .iter()
            .map(|&role| {
                let s = match role {
                    Role::Transcribe => step(role, low, off, 4_000),
                    Role::TranscribeRegion => step(role, low, off, 2_000),
                    Role::Reread => step(role, low, off, 2_000),
                    Role::ConsensusRead => step(role, low, off, 4_000),
                    Role::LayoutHint => step(role, low, off, 1_500),
                    Role::TableStructure => step(role, low, off, 4_000),
                    Role::Classify => step(role, low, off, 300),
                    Role::Extract => step(role, Effort::Medium, Thinking::Adaptive, 8_000),
                    Role::Repair => step(role, Effort::Medium, Thinking::Adaptive, 4_000),
                    Role::BuildSchema => step(role, Effort::Medium, Thinking::Adaptive, 4_000),
                    Role::Verify => step(role, low, off, 1_000),
                };
                Route {
                    role,
                    tier: QualityTier::Standard,
                    tenant: None,
                    mode: RouteMode::Cascade,
                    steps: vec![s],
                }
            })
            .collect();
        let full = step(Role::ConsensusRead, low, off, 4_000);
        let smaller = RouteStep {
            image_long_edge: 1_280,
            ..full.clone()
        };
        routes.push(Route {
            role: Role::ConsensusRead,
            tier: QualityTier::High,
            tenant: None,
            mode: RouteMode::Ensemble,
            steps: vec![full, smaller],
        });
        Self::from_config(RouteConfig {
            version: ROUTE_CONFIG_VERSION,
            routes,
        })
        .expect("the default route table is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture table (tests may name a model; production code never does, QF-6400).
    fn haiku() -> RouteTable {
        RouteTable::default_for(&ModelKey::new("anthropic/claude-haiku-5-5"))
    }

    #[test]
    fn an_edited_table_refuses_unknown_fields_and_chains_read_both_shapes() {
        let mut config = serde_json::to_value(haiku().to_config()).unwrap();
        assert!(RouteTable::from_json(&config.to_string()).is_ok());
        config["routes"][0]["steps"][0]["shadw"] = serde_json::json!({ "sample_rate": 0.1 });
        let error = RouteTable::from_json(&config.to_string()).unwrap_err();
        assert!(
            error.problems[0].contains("unknown field `shadw`"),
            "{error}"
        );

        let route = haiku().routes().next().unwrap().clone();
        let chain = RouteChain::of(&route);
        assert_eq!(RouteChain::from_value(&chain.to_value()).unwrap(), chain);
        let bare = serde_json::to_value(&route.steps).unwrap();
        assert_eq!(
            RouteChain::from_value(&bare).unwrap().mode,
            RouteMode::Cascade
        );
        assert!(RouteChain::from_value(&serde_json::json!({ "steps": [], "extra": 1 })).is_err());
    }

    #[test]
    fn each_problem_names_the_route_step_and_field_it_is_about() {
        let mut config = haiku().to_config();
        config.version = 2;
        let transcribe = config
            .routes
            .iter()
            .position(|r| r.role == Role::Transcribe)
            .unwrap();
        let step = &mut config.routes[transcribe].steps[0];
        step.max_output_tokens = 0;
        step.image_long_edge = 10;
        step.tile_min_text_height_px = Some(2.0);
        step.prompt_version = String::new();
        step.model = ModelKey::new("nomodel");
        let mut shadow = step.clone();
        shadow.shadow = Some(ShadowSpec { sample_rate: 2.0 });
        config.routes[transcribe].steps.push(shadow);
        config.routes[transcribe].tenant = Some("bad tenant".into());
        let verify = config
            .routes
            .iter()
            .position(|r| r.role == Role::Verify)
            .unwrap();
        config.routes[verify].mode = RouteMode::Ensemble;
        config.routes.retain(|r| r.role != Role::Classify);
        let problems = RouteTable::check(config.clone()).unwrap_err();
        // The texts are the RouteError's, in the same order.
        assert_eq!(
            RouteTable::from_config(config).unwrap_err().problems,
            problems.iter().map(|p| p.text.clone()).collect::<Vec<_>>()
        );
        let place = |p: &RouteProblem| (p.role, p.tier, p.tenant.clone(), p.step, p.field);
        let tenant = Some("bad tenant".to_owned());
        let t = (Some(Role::Transcribe), Some(QualityTier::Standard));
        for (expected, starts) in [
            (
                (None, None, None, None, Some("version")),
                "version must be 1",
            ),
            (
                (t.0, t.1, tenant.clone(), None, Some("tenant")),
                "transcribe/Standard/bad tenant: tenant id",
            ),
            (
                (t.0, t.1, tenant.clone(), Some(0), Some("model")),
                "transcribe/Standard/bad tenant step 0: model key",
            ),
            (
                (t.0, t.1, tenant.clone(), Some(0), Some("prompt_version")),
                "transcribe/Standard/bad tenant step 0: prompt_version",
            ),
            (
                (t.0, t.1, tenant.clone(), Some(0), Some("max_output_tokens")),
                "transcribe/Standard/bad tenant step 0: max_output_tokens",
            ),
            (
                (t.0, t.1, tenant.clone(), Some(0), Some("image_long_edge")),
                "transcribe/Standard/bad tenant step 0: image_long_edge",
            ),
            (
                (
                    t.0,
                    t.1,
                    tenant.clone(),
                    Some(0),
                    Some("tile_min_text_height_px"),
                ),
                "transcribe/Standard/bad tenant step 0: tile_min_text_height_px",
            ),
            (
                (t.0, t.1, tenant.clone(), Some(1), Some("shadow")),
                "transcribe/Standard/bad tenant step 1: shadow sample_rate",
            ),
            (
                (Some(Role::Verify), t.1, None, None, Some("mode")),
                "verify/Standard/*: an ensemble",
            ),
            (
                (Some(Role::Transcribe), None, None, None, None),
                "transcribe: missing the standard-tier default",
            ),
            (
                (Some(Role::Classify), None, None, None, None),
                "classify: missing the standard-tier default",
            ),
        ] {
            let found = problems.iter().find(|p| p.text.starts_with(starts));
            assert_eq!(found.map(place), Some(expected), "{starts}: {problems:?}");
        }
        let mut twice = haiku().to_config();
        twice.routes.push(twice.routes[0].clone());
        let duplicate = RouteTable::check(twice).unwrap_err();
        assert_eq!(duplicate.len(), 1);
        assert_eq!(
            (duplicate[0].step, duplicate[0].field),
            (None, Some("tier"))
        );
        let json = serde_json::to_value(&duplicate[0]).unwrap();
        assert_eq!(json["role"], "transcribe");
        assert_eq!(json["tier"], "standard");
        assert_eq!(json["tenant"], serde_json::Value::Null);
    }

    #[test]
    fn a_model_without_thinking_off_runs_the_same_shape_with_adaptive_thinking() {
        let key = ModelKey::new("anthropic/any-model");
        let off = RouteTable::default_for_model(&key, true);
        let on = RouteTable::default_for_model(&key, false);
        assert_eq!(off, RouteTable::default_for(&key));
        assert_eq!(off.routes().count(), on.routes().count());
        for (a, b) in off.routes().zip(on.routes()) {
            assert_eq!((a.role, a.tier, a.mode), (b.role, b.tier, b.mode));
            for (x, y) in a.steps.iter().zip(&b.steps) {
                assert_eq!(y.thinking, Thinking::Adaptive);
                assert_eq!(
                    (
                        x.effort,
                        x.max_output_tokens,
                        x.image_long_edge,
                        &x.prompt_version,
                        &x.model
                    ),
                    (
                        y.effort,
                        y.max_output_tokens,
                        y.image_long_edge,
                        &y.prompt_version,
                        &y.model
                    )
                );
            }
        }
        assert!(
            off.routes()
                .flat_map(|r| r.steps.iter())
                .any(|s| s.thinking == Thinking::Off)
        );
    }
}
