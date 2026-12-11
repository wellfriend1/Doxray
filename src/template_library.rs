//! Workspace-owned, versioned extraction and layout templates.

use crate::extraction::Plan;
use crate::research::templates::{Anchor, Index, Recipe};
use crate::store::{Result, check_key, read_optional_json, replace_json, sync_directory};
use crate::{RunError, Workspace};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Draft,
    Approved,
    Retired,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub anchors: Vec<Anchor>,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Version {
    pub version: u64,
    pub state: State,
    pub plan: Plan,
    pub layout: Option<Layout>,
}

pub type Catalog = BTreeMap<String, Vec<Version>>;

#[cfg(all(unix, feature = "quorum", feature = "providers"))]
pub(crate) fn pinned_layouts(path: &std::path::Path, plan: &Plan) -> Result<Catalog> {
    if !path.is_absolute() || fs::metadata(path)?.len() > 2 << 20 {
        return Err(invalid(
            "approved template catalog is outside its configuration profile",
        ));
    }
    let catalog: Catalog = crate::store::read_json(path)?;
    if catalog.len() > 64 {
        return Err(invalid("template catalog exceeds its cohort budget"));
    }
    let mut pinned = Catalog::new();
    for (name, history) in catalog {
        check_key(&name)?;
        if history.len() > 32
            || history
                .iter()
                .enumerate()
                .any(|(index, version)| version.version != index as u64 + 1)
        {
            return Err(invalid("template catalog history is inconsistent"));
        }
        let after = history
            .iter()
            .rposition(|version| version.state == State::Retired)
            .map_or(0, |index| index + 1);
        if let Some(version) = history[after..]
            .iter()
            .rev()
            .find(|version| version.state == State::Approved)
            && version.plan.fields == plan.fields
            && version.plan.record_instructions == plan.record_instructions
            && let Some(layout) = &version.layout
        {
            version.plan.validate()?;
            validate_layout(&name, &version.plan, layout)?;
            pinned.insert(name, vec![version.clone()]);
        }
    }
    if serde_json::to_vec(&pinned)?.len() > 384 << 10 {
        return Err(invalid(
            "approved matching layouts exceed the batch metadata budget",
        ));
    }
    Ok(pinned)
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Update {
    Draft {
        name: String,
        expected_head: u64,
        plan: Plan,
        layout: Option<Layout>,
    },
    Approve {
        name: String,
        expected_head: u64,
    },
    Retire {
        name: String,
        expected_head: u64,
    },
}

pub fn catalog(workspace: &Workspace) -> Result<Catalog> {
    workspace.check_storage()?;
    workspace.check_erased()?;
    let path = workspace.root().join("workflow-templates/catalog.json");
    if path.try_exists()? && fs::metadata(&path)?.len() > 2 << 20 {
        return Err(invalid("template catalog exceeds its storage budget"));
    }
    Ok(read_optional_json(&path)?.unwrap_or_default())
}

pub fn update(workspace: &Workspace, operation: Update) -> Result<Version> {
    workspace.check_storage()?;
    let directory = workspace.root().join("workflow-templates");
    fs::create_dir_all(&directory)?;
    sync_directory(workspace.root())?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("catalog.lock"))?;
    lock.lock()?;
    let mut entries = catalog(workspace)?;
    let (name, expected) = match &operation {
        Update::Draft {
            name,
            expected_head,
            ..
        }
        | Update::Approve {
            name,
            expected_head,
        }
        | Update::Retire {
            name,
            expected_head,
        } => (name.clone(), *expected_head),
    };
    check_key(&name)?;
    if !entries.contains_key(&name) && entries.len() == 64 {
        return Err(invalid("template catalog is full"));
    }
    let versions = entries.entry(name.clone()).or_default();
    let head = versions.last();
    if head.map_or(0, |version| version.version) != expected {
        return Err(RunError::Conflict("template head changed".into()));
    }
    if versions.len() == 32 {
        return Err(invalid("template version limit reached"));
    }
    let version = match operation {
        Update::Draft { plan, layout, .. } => {
            plan.validate()?;
            if let Some(layout) = &layout {
                validate_layout(&name, &plan, layout)?;
            }
            Version {
                version: expected + 1,
                plan,
                layout,
                state: State::Draft,
            }
        }
        Update::Approve { .. } => {
            let Some(head) = head.filter(|version| version.state == State::Draft) else {
                return Err(RunError::Conflict(
                    "approval requires the expected draft".into(),
                ));
            };
            Version {
                version: expected + 1,
                state: State::Approved,
                ..head.clone()
            }
        }
        Update::Retire { .. } => {
            let Some(head) = head.filter(|version| version.state != State::Retired) else {
                return Err(RunError::Conflict(
                    "template is missing or already retired".into(),
                ));
            };
            Version {
                version: expected + 1,
                state: State::Retired,
                ..head.clone()
            }
        }
    };
    versions.push(version.clone());
    if serde_json::to_vec_pretty(&entries)?.len() >= 2 << 20 {
        return Err(invalid("template catalog exceeds its storage budget"));
    }
    replace_json(&directory.join("catalog.json"), &entries)?;
    Ok(version)
}

#[cfg(feature = "providers")]
pub(crate) fn approved<'a>(catalog: &'a Catalog, name: &str, revision: u64) -> Result<&'a Version> {
    let versions = catalog
        .get(name)
        .ok_or_else(|| invalid("unknown saved template"))?;
    let after = versions
        .iter()
        .rposition(|version| version.state == State::Retired)
        .map_or(0, |index| index + 1);
    versions[after..]
        .iter()
        .find(|version| version.version == revision && version.state == State::Approved)
        .ok_or_else(|| {
            RunError::Conflict("template revision is not approved or has been retired".into())
        })
}

fn validate_layout(name: &str, plan: &Plan, layout: &Layout) -> Result<()> {
    let fields: BTreeSet<_> = plan.fields.iter().map(|field| field.id.as_str()).collect();
    let bindings: BTreeSet<_> = layout.labels.values().map(String::as_str).collect();
    if fields != bindings
        || bindings.len() != layout.labels.len()
        || layout.labels.keys().any(|label| {
            label.is_empty()
                || label.len() > 80
                || label != &label.trim().to_lowercase()
                || !layout.anchors.iter().any(|anchor| {
                    anchor.required && anchor.role == "label" && anchor.label == *label
                })
        })
    {
        return Err(invalid(
            "layout must bind each field once to a required static label",
        ));
    }
    Index::build(vec![Recipe {
        id: format!("{name}:32"),
        anchors: layout.anchors.clone(),
    }])?;
    Ok(())
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}

#[cfg(feature = "providers")]
pub(crate) struct Cohort {
    index: Index,
    layouts: BTreeMap<String, Layout>,
}

#[cfg(feature = "providers")]
impl Cohort {
    pub(crate) fn build(catalog: Catalog, plan: &Plan) -> Result<Option<Self>> {
        let schema = |plan: &Plan| {
            plan.fields
                .iter()
                .map(|field| (field.id.clone(), field.kind))
                .collect::<BTreeMap<_, _>>()
        };
        let expected = schema(plan);
        let mut layouts = BTreeMap::new();
        for (name, versions) in catalog {
            let after = versions
                .iter()
                .rposition(|version| version.state == State::Retired)
                .map_or(0, |index| index + 1);
            if let Some(version) = versions[after..]
                .iter()
                .rev()
                .find(|version| version.state == State::Approved)
                && schema(&version.plan) == expected
                && version.plan.fields == plan.fields
                && version.plan.record_instructions == plan.record_instructions
                && let Some(layout) = &version.layout
            {
                layouts.insert(format!("{name}:{}", version.version), layout.clone());
            }
        }
        if layouts.is_empty() {
            return Ok(None);
        }
        let index = Index::build(
            layouts
                .iter()
                .map(|(id, layout)| Recipe {
                    id: id.clone(),
                    anchors: layout.anchors.clone(),
                })
                .collect(),
        )?;
        Ok(Some(Self { index, layouts }))
    }

    pub(crate) fn find(&self, observed: Vec<Anchor>) -> Result<Option<(String, &Layout)>> {
        self.find_with_policy(observed, true)
    }

    pub(crate) fn native_anchors(
        &self,
        workspace: &Workspace,
        occurrence: u64,
        page: u32,
        include_table_headers: bool,
    ) -> Result<Vec<Anchor>> {
        let headers: BTreeSet<_> = self.layouts.values().flat_map(|layout| &layout.anchors)
            .filter(|anchor| anchor.role == crate::coverage::TABLE_HEADER_ROLE)
            .map(|anchor| crate::research::templates::normalize_label(&anchor.label))
            .collect();
        crate::coverage::pdf_layout_anchors(
            workspace, occurrence, page, None, include_table_headers && !headers.is_empty(),
            Some(&headers),
        )
    }

    pub(crate) fn verifies(
        &self,
        observed: Vec<Anchor>,
        pinned: &str,
        expected_sha256: Option<&str>,
    ) -> Result<bool> {
        let Some((id, layout)) = self.find(observed)? else {
            return Ok(false);
        };
        Ok(id == pinned
            && match expected_sha256 {
                Some(expected) => crate::contracts::digest(serde_json::to_vec(layout)?) == expected,
                None => true,
            })
    }

    pub(crate) fn find_with_policy(
        &self,
        observed: Vec<Anchor>,
        strict_bindings: bool,
    ) -> Result<Option<(String, &Layout)>> {
        use crate::research::templates::{Thresholds, normalize_label};

        // Structural matching folds whitespace, but value extraction looks up
        // the literal binding across the page. Require both to identify the
        // same unique landmark, including when another spelling is in another zone.
        let mut unique_labels = BTreeMap::new();
        if strict_bindings {
            for anchor in observed.iter().filter(|anchor| anchor.role == "label") {
                unique_labels
                    .entry(normalize_label(&anchor.label))
                    .and_modify(|label| *label = None)
                    .or_insert_with(|| Some(anchor.label.clone()));
            }
        }
        let found = self.index.suggest(
            observed,
            Thresholds {
                max_residual: 220,
                max_mean_cost: 160,
                min_margin: 60,
            },
        )?;
        Ok(found.suggested.and_then(|id| {
            let layout = self.layouts.get(&id)?;
            (!strict_bindings
                || layout.labels.keys().all(|label| {
                    unique_labels
                        .get(&normalize_label(label))
                        .and_then(Option::as_ref)
                        == Some(label)
                }))
            .then_some((id, layout))
        }))
    }
}

#[cfg(all(test, feature = "providers"))]
mod tests {
    use super::*;
    use crate::research::templates::Thresholds;

    #[test]
    fn layout_reuse_abstains_when_a_literal_binding_could_read_a_different_landmark() {
        let anchor = |label: &str, y, required| Anchor {
            label: label.into(),
            role: "label".into(),
            zone: (y / 2500) as u8,
            x: 100,
            y,
            required,
        };
        let mut anchors = vec![
            anchor("document id", 100, true),
            anchor("date", 200, true),
            anchor("amount due", 300, true),
        ];
        let id = "invoice:2";
        let cohort = |anchors: Vec<Anchor>| Cohort {
            index: Index::build(vec![Recipe {
                id: id.into(),
                anchors: anchors.clone(),
            }])
            .unwrap(),
            layouts: BTreeMap::from([(
                id.into(),
                Layout {
                    anchors,
                    labels: BTreeMap::from([("amount due".into(), "amount".into())]),
                },
            )]),
        };
        assert!(
            cohort(anchors.clone())
                .find(anchors.clone())
                .unwrap()
                .is_some()
        );

        anchors.push(anchor("amount  due", 3000, false));
        let mut observed = anchors.clone();
        observed[2].label = "amount  due".into();
        observed[3].label = "amount due".into();
        let cohort = cohort(anchors);
        let structural = cohort
            .index
            .suggest(
                observed.clone(),
                Thresholds {
                    max_residual: 220,
                    max_mean_cost: 160,
                    min_margin: 60,
                },
            )
            .unwrap();
        assert_eq!(structural.suggested.as_deref(), Some(id));
        assert!(
            cohort
                .find_with_policy(observed.clone(), false)
                .unwrap()
                .is_some()
        );
        assert!(cohort.find(observed).unwrap().is_none());
    }
}
