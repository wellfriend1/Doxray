//! The deprecated ids of merged tools (batch 11, owner decision of
//! 2026-11-13): html-to-pdf, url-to-pdf and html-to-image are
//! web-capture; pdfa-validation, pdfua-validation and
//! pdf-signature-validation are check-pdf (each asking for its own report);
//! linearize-pdf is compress-pdf with fast web view. An alias is rewritten
//! to its tool before admission, so a request with an old id is admitted,
//! queued, billed and reported as the tool it now is, and an API, SDK or MCP
//! caller sees no breaking change. The rules live in
//! shared/contracts/platform-v2/tool-aliases.json, which the MCP server and
//! the tools service read too. QF-3663: the free-tool job route
//! (`POST /api/tools/{tool}/jobs`, wf-documents) reads them as well; they
//! live here so every Rust reader shares one implementation.

use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const ALIASES_JSON: &str =
    include_str!("../../../../../shared/contracts/platform-v2/tool-aliases.json");

/// One alias and how its options become the tool's.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alias {
    pub tool_id: String,
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
    #[serde(default)]
    pub values: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default)]
    pub drop: Vec<String>,
    #[serde(default)]
    pub set: Map<String, Value>,
    #[serde(default)]
    pub defaults: Map<String, Value>,
}

#[derive(Deserialize)]
struct AliasFile {
    aliases: BTreeMap<String, Alias>,
}

fn aliases() -> &'static BTreeMap<String, Alias> {
    static FILE: OnceLock<BTreeMap<String, Alias>> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str::<AliasFile>(ALIASES_JSON)
            .expect("tool-aliases.json is a valid alias file")
            .aliases
    })
}

/// The alias of a deprecated tool id.
pub fn alias(tool_id: &str) -> Option<&'static Alias> {
    aliases().get(tool_id)
}

/// Every deprecated id.
pub fn ids() -> impl Iterator<Item = &'static str> {
    aliases().keys().map(String::as_str)
}

/// The tool and options a request means: an alias becomes its tool with its
/// options rewritten (rename, values, drop, set, defaults, in that order);
/// any other id is returned unchanged.
pub fn resolve(
    tool_id: &str,
    parameters: Option<Map<String, Value>>,
) -> (String, Option<Map<String, Value>>) {
    let Some(alias) = alias(tool_id) else {
        return (tool_id.to_owned(), parameters);
    };
    let mut options = parameters.unwrap_or_default();
    for (from, to) in &alias.rename {
        if let Some(value) = options.remove(from) {
            options.entry(to.clone()).or_insert(value);
        }
    }
    for (name, spellings) in &alias.values {
        if let Some(Value::String(text)) = options.get(name)
            && let Some(mapped) = spellings.get(&text.trim().to_lowercase())
        {
            options.insert(name.clone(), mapped.clone());
        }
    }
    for name in &alias.drop {
        options.remove(name);
    }
    for (name, value) in &alias.set {
        options.insert(name.clone(), value.clone());
    }
    for (name, value) in &alias.defaults {
        options.entry(name.clone()).or_insert_with(|| value.clone());
    }
    (alias.tool_id.clone(), Some(options))
}
