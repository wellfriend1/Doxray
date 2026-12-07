//! Shared base layer for the Wellfriend Rust core.
//!
//! Every module is a port of the current TypeScript behaviour named in its
//! documentation. Product crates depend on this crate; they do not reach into
//! sessions, tenancy or policy tables directly.

pub mod admin_tx;
pub mod approval_rules;
pub mod audit_note;
pub mod audit_view;
pub mod avatars;
pub mod body;
pub mod brand_domains;
pub mod branding;
pub mod cache;
pub mod canonical_evidence;
pub mod canonical_object;
pub mod config;
pub mod credits;
// QF-9272: one formula-safe CSV writer for customer exports.
pub mod csv_export;
pub mod custom_plan;
pub mod developer_keys;
// QF-7160/QF-7410: PDF editing sessions, shared by the editor and the Admin view and reset.
pub mod editor_sessions;
pub mod email;
pub mod envelope;
pub mod error_events;
pub mod errors;
pub mod hash_gate;
pub mod heavy;
pub mod http;
pub mod human_check;
pub mod identity;
pub mod ids;
pub mod js;
pub mod js_regex;
pub mod legal;
pub mod like;
pub mod mail;
pub mod mask;
pub mod moderation;
pub mod names;
pub mod multipart;
pub mod next_cache;
pub mod org_billing;
pub mod origins;
pub mod paths;
pub mod pdf;
pub mod plan;
// QF-9271: plan features (shared/plan-features.json), the effective tier and the one refusal.
pub mod plan_features;
pub mod policy;
pub mod policy_context;
pub mod rbac;
pub mod realtime;
pub mod relation;
pub mod request;
pub mod request_units;
pub mod session;
pub mod sign_in_factors;
pub mod state;
pub mod storage;
pub mod stream_slots;
pub mod studio_guest;
pub mod team_plan;
pub mod tenancy;
pub mod pdf_pages;
pub mod connector_revocation;
pub mod time;
pub mod tool_aliases;
pub mod tool_retention;
pub mod transport;
pub mod upload_limits;
pub mod url_safety;
pub mod user_content;
pub mod writable_dirs;

pub use errors::{ApiError, ApiResult};
pub use request::Ctx;
pub use state::AppState;
