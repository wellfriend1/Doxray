//! Roles and routing (plan §5.3). The route table and its structural rules
//! are the shared contract in [`ocr_core::routing`] (the private Admin route
//! editor and the worker's table loader check them too, architecture §7.1);
//! this module adds the second check, against the registered model
//! descriptors, which only the engine can make
//! ([`RouteModels::validate_models`]).

pub use ocr_core::routing::{
    ROUTE_CONFIG_VERSION, Route, RouteConfig, RouteError, RouteMode, RoutePlan, RouteStep,
    RouteTable, ShadowSpec, shadow_sampled,
};

use crate::model::check_thinking;
use crate::types::{ModelDescriptor, ModelKey, ModelRequest};

impl From<RouteError> for crate::ModelError {
    fn from(e: RouteError) -> Self {
        crate::ModelError::config(e.to_string())
    }
}

/// The engine's check of a route table against the models it has.
pub trait RouteModels {
    /// Cross-checks every step against the registered models.
    fn validate_models<'a>(
        &self,
        lookup: impl Fn(&ModelKey) -> Option<&'a ModelDescriptor>,
    ) -> Result<(), RouteError>;
}

impl RouteModels for RouteTable {
    fn validate_models<'a>(
        &self,
        lookup: impl Fn(&ModelKey) -> Option<&'a ModelDescriptor>,
    ) -> Result<(), RouteError> {
        let mut problems = Vec::new();
        for route in self.routes() {
            for (i, step) in route.steps.iter().enumerate() {
                let label = format!(
                    "{}/{:?}/{} step {i}",
                    route.role,
                    route.tier,
                    route.tenant.as_deref().unwrap_or("*")
                );
                let Some(desc) = lookup(&step.model) else {
                    problems.push(format!("{label}: model {} is not registered", step.model));
                    continue;
                };
                if step.max_output_tokens > desc.max_output_tokens {
                    problems.push(format!(
                        "{label}: max_output_tokens exceeds {}",
                        desc.max_output_tokens
                    ));
                }
                if step.image_long_edge > desc.max_image_long_edge {
                    problems.push(format!(
                        "{label}: image_long_edge exceeds {}",
                        desc.max_image_long_edge
                    ));
                }
                let probe = ModelRequest {
                    effort: step.effort,
                    thinking: step.thinking,
                    ..ModelRequest::new(route.role, "", "")
                };
                if let Err(e) = check_thinking(desc, &probe) {
                    problems.push(format!("{label}: {}", e.detail));
                }
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(RouteError { problems })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Effort, QualityTier, Role, Thinking};
    use serde_json::json;

    fn haiku() -> ModelDescriptor {
        ModelDescriptor::claude_haiku_5_5()
    }

    #[test]
    fn default_table_covers_every_role_and_validates_against_haiku() {
        let t = crate::fixtures::haiku_routes();
        let d = haiku();
        t.validate_models(|k| (k == &d.key).then_some(&d)).unwrap();
        for role in Role::ALL {
            let r = t.resolve(role, QualityTier::Fast, None).unwrap();
            assert_eq!(r.steps[0].model.as_str(), "anthropic/claude-haiku-5-5");
        }
        let tr = &t
            .resolve(Role::Transcribe, QualityTier::Standard, None)
            .unwrap()
            .steps[0];
        assert_eq!((tr.effort, tr.thinking), (Effort::Low, Thinking::Off));
        let ex = &t
            .resolve(Role::Extract, QualityTier::Standard, None)
            .unwrap()
            .steps[0];
        assert_eq!(
            (ex.effort, ex.thinking),
            (Effort::Medium, Thinking::Adaptive)
        );
        // JSON round trip.
        assert_eq!(RouteTable::from_json(&t.to_json()).unwrap(), t);
    }

    #[test]
    fn rejects_structural_problems() {
        let bad = json!({
            "version": 1,
            "routes": [
                {"role": "transcribe", "tier": "standard", "steps": []},
                {"role": "classify", "tier": "standard", "mode": "ensemble", "steps": [
                    {"model": "anthropic/claude-haiku-5-5", "effort": "low", "thinking": "off", "max_output_tokens": 0, "image_long_edge": 10, "tile_min_text_height_px": 2.0, "prompt_version": ""}
                ]},
                {"role": "classify", "tier": "standard", "steps": [
                    {"model": "nomodel", "effort": "low", "thinking": "off", "max_output_tokens": 5, "image_long_edge": 1568, "prompt_version": "v", "shadow": {"sample_rate": 1.5}}
                ]},
                {"role": "extract", "tier": "high", "tenant": "bad tenant!", "steps": [
                    {"model": "a/b", "effort": "low", "thinking": "off", "max_output_tokens": 5, "image_long_edge": 1568, "prompt_version": "v"}
                ]}
            ]
        });
        let err = RouteTable::from_json(&bad.to_string()).unwrap_err();
        let all = err.problems.join("\n");
        for needle in [
            "transcribe/Standard/*: needs at least one non-shadow step",
            "ensemble needs at least two",
            "max_output_tokens must be positive",
            "image_long_edge must be 64-8192",
            "tile_min_text_height_px must be 4-64",
            "prompt_version must be 1-128",
            "provider/model",
            "sample_rate must be in (0, 1]",
            "duplicate route",
            "tenant id",
            "reread: missing the standard-tier default route",
        ] {
            assert!(all.contains(needle), "missing {needle:?} in\n{all}");
        }
        assert!(RouteTable::from_json("{\"version\": 2, \"routes\": []}").is_err());
        assert!(RouteTable::from_json("not json").is_err());
    }

    #[test]
    fn model_validation_catches_limits_and_thinking_rules() {
        let mut cfg = crate::fixtures::haiku_routes().to_config();
        cfg.routes[0].steps[0].max_output_tokens = 200_000;
        cfg.routes[1].steps[0].image_long_edge = 4000;
        cfg.routes[2].steps[0].effort = Effort::Max; // thinking off at max effort
        cfg.routes[3].steps[0].model = ModelKey::new("x/unknown");
        let t = RouteTable::from_config(cfg).unwrap();
        let d = haiku();
        let err = t
            .validate_models(|k| (k == &d.key).then_some(&d))
            .unwrap_err();
        assert_eq!(err.problems.len(), 4, "{err}");
    }

    #[test]
    fn cascade_tenant_override_and_ensemble_plans() {
        let mut cfg = crate::fixtures::haiku_routes().to_config();
        let strong = RouteStep {
            model: ModelKey::new("anthropic/claude-opus-5-5"),
            effort: Effort::Low,
            thinking: Thinking::Adaptive,
            max_output_tokens: 4_000,
            image_long_edge: 1568,
            tile_min_text_height_px: None,
            prompt_version: "transcribe-v1".into(),
            shadow: None,
        };
        let i = cfg
            .routes
            .iter()
            .position(|r| r.role == Role::Transcribe && r.tier == QualityTier::Standard)
            .unwrap();
        cfg.routes[i].steps.push(strong.clone());
        cfg.routes.push(Route {
            role: Role::Transcribe,
            tier: QualityTier::Standard,
            tenant: Some("tenant_a".into()),
            mode: RouteMode::Cascade,
            steps: vec![strong.clone()],
        });
        let t = RouteTable::from_config(cfg).unwrap();
        let p0 = t
            .plan(Role::Transcribe, QualityTier::Standard, None, "h", 0)
            .unwrap();
        assert_eq!(p0.primary[0].model.as_str(), "anthropic/claude-haiku-5-5");
        assert!(p0.has_next);
        let p1 = t
            .plan(Role::Transcribe, QualityTier::Standard, None, "h", 1)
            .unwrap();
        assert_eq!(p1.primary[0], strong);
        assert!(!p1.has_next);
        assert!(
            t.plan(Role::Transcribe, QualityTier::Standard, None, "h", 2)
                .is_err()
        );
        let pt = t
            .plan(
                Role::Transcribe,
                QualityTier::Standard,
                Some("tenant_a"),
                "h",
                0,
            )
            .unwrap();
        assert_eq!(pt.primary[0], strong);
        let pb = t
            .plan(
                Role::Transcribe,
                QualityTier::Standard,
                Some("tenant_b"),
                "h",
                0,
            )
            .unwrap();
        assert_eq!(pb.primary[0].model.as_str(), "anthropic/claude-haiku-5-5");
        let pe = t
            .plan(Role::ConsensusRead, QualityTier::High, None, "h", 0)
            .unwrap();
        assert_eq!(pe.mode, RouteMode::Ensemble);
        assert_eq!(pe.primary.len(), 2);
        assert!(
            t.plan(Role::ConsensusRead, QualityTier::High, None, "h", 1)
                .is_err()
        );
    }

    #[test]
    fn shadow_sampling_is_deterministic_and_close_to_the_rate() {
        let step = RouteStep {
            model: ModelKey::new("candidate/model"),
            effort: Effort::Low,
            thinking: Thinking::Off,
            max_output_tokens: 100,
            image_long_edge: 1568,
            tile_min_text_height_px: None,
            prompt_version: "transcribe-v1".into(),
            shadow: Some(ShadowSpec { sample_rate: 0.1 }),
        };
        let hashes: Vec<String> = (0..20_000)
            .map(|i| ocr_core::sha256_hex(format!("req{i}").as_bytes()))
            .collect();
        let picked: Vec<bool> = hashes.iter().map(|h| shadow_sampled(h, &step)).collect();
        let again: Vec<bool> = hashes.iter().map(|h| shadow_sampled(h, &step)).collect();
        assert_eq!(picked, again, "deterministic by request hash");
        let rate = picked.iter().filter(|p| **p).count() as f64 / hashes.len() as f64;
        assert!((rate - 0.1).abs() < 0.01, "rate {rate}");
        let full = RouteStep {
            shadow: Some(ShadowSpec { sample_rate: 1.0 }),
            ..step.clone()
        };
        assert!(hashes.iter().all(|h| shadow_sampled(h, &full)));
        let none = RouteStep {
            shadow: None,
            ..step
        };
        assert!(!shadow_sampled(&hashes[0], &none));

        // Shadows ride on the plan only for sampled requests, first pass only.
        let mut cfg = crate::fixtures::haiku_routes().to_config();
        let i = cfg
            .routes
            .iter()
            .position(|r| r.role == Role::Transcribe)
            .unwrap();
        cfg.routes[i].steps.push(full);
        let t = RouteTable::from_config(cfg).unwrap();
        let p = t
            .plan(Role::Transcribe, QualityTier::Standard, None, &hashes[0], 0)
            .unwrap();
        assert_eq!(p.shadows.len(), 1);
        assert_eq!(p.primary.len(), 1);
        assert!(!p.has_next, "shadow steps are not part of the cascade");
    }
}
