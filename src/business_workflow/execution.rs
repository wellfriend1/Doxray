use super::*;
use crate::contracts::digest;
use crate::extraction::{Citation, Results, SourceResult};
use crate::money::{self, Decimal};

#[cfg(feature = "spill")]
pub(crate) mod spill;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Dependency {
    occurrence: u64,
    record: usize,
    field: String,
    evidence_version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reviewer_assertion: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Cell {
    pub value: Scalar,
    pub inputs: BTreeSet<Dependency>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Row {
    key: String,
    pub cells: BTreeMap<String, Cell>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    condition_inputs: BTreeSet<Dependency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_version: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Stage {
    fingerprint: String,
    #[serde(default)]
    rule: String,
    rows: Vec<Row>,
    excluded: usize,
    #[serde(default)]
    unresolved: usize,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct WorkflowReport {
    output: String,
    pub columns: Vec<String>,
    stages: BTreeMap<String, Stage>,
}

impl WorkflowReport {
    pub(crate) fn rows(&self) -> &[Row] {
        &self.stages[&self.output].rows
    }

    pub(crate) fn exceptions(&self) -> impl Iterator<Item = (&str, usize, usize)> {
        self.stages
            .iter()
            .filter(|(_, stage)| stage.excluded != 0 || stage.unresolved != 0)
            .map(|(name, stage)| (name.as_str(), stage.excluded, stage.unresolved))
    }
}

impl Workflow {
    pub(crate) fn output_types(&self, fields: &[Field]) -> Result<Columns> {
        self.schemas(fields)?
            .remove(&self.output)
            .ok_or_else(|| invalid("missing workflow output type"))
    }
}

impl Results {
    pub(crate) fn execute_workflow(&mut self) -> Result<()> {
        let Some(workflow) = &self.plan.workflow else {
            return Ok(());
        };
        let schemas = workflow.schemas(&self.plan.fields)?;
        let prior = self.workflow_result.take();
        let mut stages = BTreeMap::new();
        let mut raw = Vec::new();
        let mut pending = 0;
        for source in &self.sources {
            let (rows, unresolved) = source_rows(source, source.occurrence, &schemas[RECORDS])?;
            raw.extend(rows);
            pending += unresolved;
        }
        stages.insert(
            RECORDS.into(),
            Stage {
                fingerprint: digest(serde_json::to_vec(&raw)?),
                rule: String::new(),
                rows: raw,
                excluded: 0,
                unresolved: pending,
            },
        );
        for node in &workflow.nodes {
            let left = &stages[&node.input];
            let right = match &node.step {
                Step::Join { right, .. } => Some(&stages[right]),
                _ => None,
            };
            let fingerprint = digest(serde_json::to_vec(&(
                "doxray-workflow-v2",
                node,
                &left.fingerprint,
                right.map(|stage| &stage.fingerprint),
            ))?);
            let rule = digest(serde_json::to_vec(&node.step)?);
            let old = prior
                .as_ref()
                .and_then(|report| report.stages.get(&node.id));
            let stage = match old.filter(|stage| stage.fingerprint == fingerprint) {
                Some(stage) => stage.clone(),
                None => {
                    let (rows, excluded, unresolved) = execute(
                        &node.step,
                        left,
                        right,
                        &schemas[&node.input],
                        old.filter(|old| old.rule == rule),
                    )?;
                    Stage {
                        fingerprint,
                        rule,
                        rows,
                        excluded,
                        unresolved,
                    }
                }
            };
            stages.insert(node.id.clone(), stage);
        }
        self.workflow_result = Some(WorkflowReport {
            output: workflow.output.clone(),
            columns: schemas[&workflow.output].keys().cloned().collect(),
            stages,
        });
        Ok(())
    }
}

fn source_rows(
    source: &SourceResult,
    occurrence: u64,
    schema: &Columns,
) -> Result<(Vec<Row>, usize)> {
    let mut rows = Vec::new();
    let mut unresolved = 0;
    let allow_source = source.allows_unreviewed_fields();
    for (index, candidate) in source.records.iter().enumerate() {
        if !source.document_scope_resolved(candidate.logical_document) {
            unresolved += 1;
            continue;
        }
        let mut row = Row {
            key: format!("{occurrence:020}:{index:010}"),
            ..Row::default()
        };
        let allow_unreviewed = allow_source && !candidate.needs_source_review();
        for (field, value) in &candidate.fields {
            let Some(value_type) = schema.get(field) else {
                continue;
            };
            let accepted = source.field_review_accepted(index, candidate, field, value);
            if !accepted && (!allow_unreviewed || !matches!(value.evidence, Citation::Native { .. }))
            {
                row.findings
                    .push(format!("{field}:evidence_requires_review"));
                continue;
            }
            let Some(parsed) = parse_value(&value.value, *value_type) else {
                row.findings.push(format!("{field}:unresolved_typed_value"));
                continue;
            };
            row.cells.insert(
                field.clone(),
                Cell {
                    value: parsed,
                    inputs: BTreeSet::from([Dependency {
                        occurrence,
                        record: index,
                        field: field.clone(),
                        evidence_version: digest(serde_json::to_vec(&(value, accepted))?),
                        reviewer_assertion: matches!(value.evidence, Citation::Reviewer { .. }),
                    }]),
                },
            );
        }
        if row.cells.is_empty() {
            unresolved += 1;
            continue;
        }
        rows.push(row);
    }
    Ok((rows, unresolved))
}

fn execute(
    step: &Step,
    left: &Stage,
    right: Option<&Stage>,
    schema: &Columns,
    prior: Option<&Stage>,
) -> Result<(Vec<Row>, usize, usize)> {
    let mut rows = Vec::new();
    let mut excluded = 0;
    let mut unresolved = 0;
    match step {
        Step::Filter {
            field,
            comparison,
            value,
        } => {
            let literal = parse_value(value, schema[field])
                .ok_or_else(|| invalid("invalid filter operand"))?;
            for row in &left.rows {
                let Some(cell) = row.cells.get(field) else {
                    unresolved += 1;
                    continue;
                };
                match compare(&cell.value, &literal, *comparison) {
                    Some(true) => {
                        let mut row = row.clone();
                        row.condition_inputs.extend(cell.inputs.iter().cloned());
                        rows.push(row);
                    }
                    Some(false) => excluded += 1,
                    None => unresolved += 1,
                }
            }
        }
        Step::Calculate {
            column,
            operation,
            left: a,
            right: b,
        } => {
            let old: BTreeMap<_, _> = prior
                .into_iter()
                .flat_map(|stage| &stage.rows)
                .map(|row| (row.key.as_str(), row))
                .collect();
            for source in &left.rows {
                let mut row = source.clone();
                let cell =
                    source
                        .cells
                        .get(a)
                        .zip(source.cells.get(b))
                        .and_then(|(a_cell, b_cell)| {
                            if let Some(previous) = old.get(source.key.as_str())
                                && previous.cells.get(a) == Some(a_cell)
                                && previous.cells.get(b) == Some(b_cell)
                            {
                                return previous.cells.get(column).cloned();
                            }
                            Some(Cell {
                                value: calculate(&a_cell.value, &b_cell.value, *operation)?,
                                inputs: a_cell.inputs.union(&b_cell.inputs).cloned().collect(),
                            })
                        });
                if let Some(cell) = cell {
                    row.cells.insert(column.clone(), cell);
                } else {
                    row.findings
                        .push(format!("{column}:unresolved_calculation"));
                }
                rows.push(row);
            }
        }
        Step::Verify {
            column,
            left: a,
            right: b,
            tolerance,
        } => {
            let tolerance = tolerance
                .as_ref()
                .and_then(|value| parse_value(value, schema[a]));
            for source in &left.rows {
                let mut row = source.clone();
                let val = source
                    .cells
                    .get(a)
                    .zip(source.cells.get(b))
                    .and_then(|(a, b)| {
                        let matches = if let Some(tolerance) = &tolerance {
                            let (left, left_scale, left_unit) = units(&a.value)?;
                            let (right, right_scale, right_unit) = units(&b.value)?;
                            let (limit, scale, unit) = units(tolerance)?;
                            if left_scale != scale
                                || right_scale != scale
                                || left_unit != unit
                                || right_unit != unit
                            {
                                return None;
                            }
                            left.abs_diff(right) <= u128::try_from(limit).ok()?
                        } else {
                            compare(&a.value, &b.value, Comparison::Equal)?
                        };
                        Some(Cell {
                            value: Scalar::Text(if matches { "pass" } else { "fail" }.into()),
                            inputs: a.inputs.union(&b.inputs).cloned().collect(),
                        })
                    });
                match val {
                    Some(value) => {
                        row.cells.insert(column.clone(), value);
                    }
                    None => row
                        .findings
                        .push(format!("{column}:verification_unresolved")),
                }
                rows.push(row);
            }
        }
        Step::Join {
            left_key,
            right_key,
            columns,
            ..
        } => {
            let mut lookup: BTreeMap<&Scalar, Option<(&Row, &Cell)>> = BTreeMap::new();
            for row in &right
                .ok_or_else(|| invalid("missing validated join relation"))?
                .rows
            {
                if let Some(cell) = row.cells.get(right_key) {
                    lookup
                        .entry(&cell.value)
                        .and_modify(|value| *value = None)
                        .or_insert(Some((row, cell)));
                }
            }
            for source in &left.rows {
                let mut row = source.clone();
                match source
                    .cells
                    .get(left_key)
                    .and_then(|key| lookup.get(&key.value).map(|right| (key, right)))
                {
                    Some((key, Some((matched, right_key)))) => {
                        for mapping in columns {
                            if let Some(cell) = matched.cells.get(&mapping.field) {
                                let mut cell = cell.clone();
                                cell.inputs
                                    .extend(key.inputs.iter().chain(&right_key.inputs).cloned());
                                row.cells.insert(mapping.column.clone(), cell);
                            }
                        }
                    }
                    Some((_, None)) => row.findings.push("ambiguous_join_key".into()),
                    None => row.findings.push("unmatched_join_key".into()),
                }
                rows.push(row);
            }
        }
        Step::Aggregate { group_by, measures } => {
            return aggregate(left, schema, group_by, measures, prior);
        }
        Step::Select { columns } => {
            rows.extend(left.rows.iter().map(|source| {
                Row {
                    key: source.key.clone(),
                    cells: columns
                        .iter()
                        .filter_map(|mapping| {
                            Some((
                                mapping.column.clone(),
                                source.cells.get(&mapping.field)?.clone(),
                            ))
                        })
                        .collect(),
                    findings: source.findings.clone(),
                    condition_inputs: source.condition_inputs.clone(),
                    group_version: None,
                }
            }));
        }
    }
    Ok((rows, excluded, unresolved))
}

fn compare(value: &Scalar, literal: &Scalar, comparison: Comparison) -> Option<bool> {
    use std::cmp::Ordering;
    let ordering = match (value, literal) {
        (Scalar::Text(a), Scalar::Text(b)) | (Scalar::Date(a), Scalar::Date(b)) => a.cmp(b),
        _ => {
            let (a, a_scale, a_unit) = units(value)?;
            let (b, b_scale, b_unit) = units(literal)?;
            if a_scale != b_scale || a_unit != b_unit {
                return None;
            }
            a.cmp(&b)
        }
    };
    Some(match comparison {
        Comparison::Equal => ordering == Ordering::Equal,
        Comparison::NotEqual => ordering != Ordering::Equal,
        Comparison::Less => ordering == Ordering::Less,
        Comparison::Greater => ordering == Ordering::Greater,
    })
}

fn units(value: &Scalar) -> Option<(i128, u32, Option<&str>)> {
    let (amount, scale, currency) = match value {
        Scalar::Number(amount) => (amount, SCALE, None),
        Scalar::Money { amount, currency } => {
            (amount, money::scale(currency)?, Some(currency.as_str()))
        }
        _ => return None,
    };
    // Internal numbers are fixed-scale canonical values. Parsing their exact
    // coefficient keeps a large derived value within i128 despite the tighter
    // input lexeme limit.
    let coefficient = if scale == 0 {
        amount.parse().ok()?
    } else {
        let (whole, fraction) = amount.split_once('.')?;
        if fraction.len() != scale as usize {
            return None;
        }
        format!("{whole}{fraction}").parse().ok()?
    };
    Some((coefficient, scale, currency))
}

fn calculate(left: &Scalar, right: &Scalar, operation: Calculation) -> Option<Scalar> {
    let (a, a_scale, currency) = units(left)?;
    let (b, b_scale, right_currency) = units(right)?;
    let (value, scale, currency) = match operation {
        Calculation::Add | Calculation::Subtract
            if currency == right_currency && a_scale == b_scale =>
        {
            let result = if operation == Calculation::Add {
                a.checked_add(b)?
            } else {
                a.checked_sub(b)?
            };
            (result, a_scale, currency)
        }
        Calculation::Multiply if currency.is_none() || right_currency.is_none() => {
            let scale = currency
                .or(right_currency)
                .and_then(money::scale)
                .unwrap_or(SCALE);
            let product = Decimal::from_minor_units(a, a_scale)
                .product_rounded(Decimal::from_minor_units(b, b_scale), scale)?;
            (product, scale, currency.or(right_currency))
        }
        Calculation::Divide if right_currency.is_none() => {
            let numerator = a.checked_mul(10_i128.pow(b_scale))?;
            let truncated = numerator.checked_div(b)?;
            let remainder = numerator.checked_rem(b)?.unsigned_abs();
            let divisor = b.unsigned_abs();
            let rounded = if remainder >= divisor.div_ceil(2) {
                truncated.checked_add(numerator.signum() * b.signum())?
            } else {
                truncated
            };
            (rounded, a_scale, currency)
        }
        _ => return None,
    };
    let amount = money::format(value, scale);
    Some(match currency {
        Some(currency) => Scalar::Money {
            currency: currency.to_owned(),
            amount,
        },
        None => Scalar::Number(amount),
    })
}

fn aggregate(
    stage: &Stage,
    schema: &Columns,
    group_by: &[String],
    measures: &[Measure],
    prior: Option<&Stage>,
) -> Result<(Vec<Row>, usize, usize)> {
    let currency_fields = currency_fields(measures, schema);
    let mut bins = BTreeMap::new();
    let mut excluded = 0;
    for row in &stage.rows {
        let Some(key) = group_key(row, group_by, &currency_fields)? else {
            excluded += 1;
            continue;
        };
        bins.entry(key).or_insert_with(Vec::new).push(row);
    }
    let cached: BTreeMap<_, _> = prior
        .into_iter()
        .flat_map(|prior| &prior.rows)
        .map(|row| (row.key.as_str(), row))
        .collect();
    let mut output = Vec::new();
    for (key, mut members) in bins {
        members.sort_unstable_by(|left, right| left.key.cmp(&right.key));
        let key = digest(key);
        let group_version = digest(serde_json::to_vec(&members)?);
        if let Some(row) = cached.get(key.as_str())
            && row.group_version.as_ref() == Some(&group_version)
        {
            output.push((**row).clone());
            continue;
        }
        let mut row = Row {
            key,
            group_version: Some(group_version),
            condition_inputs: members
                .iter()
                .flat_map(|member| member.condition_inputs.iter().cloned())
                .collect(),
            ..Row::default()
        };
        for group in group_by {
            let mut cell = members[0].cells[group].clone();
            cell.inputs = members
                .iter()
                .flat_map(|member| member.cells[group].inputs.iter().cloned())
                .collect();
            row.cells.insert(group.clone(), cell);
        }
        for measure in measures {
            match measure {
                Measure::Count { column } => {
                    let inputs = members
                        .iter()
                        .flat_map(|member| member.cells.values())
                        .flat_map(|cell| cell.inputs.iter().cloned())
                        .collect();
                    row.cells.insert(
                        column.clone(),
                        Cell {
                            value: Scalar::Number(money::format(
                                members.len() as i128 * 10_i128.pow(SCALE),
                                SCALE,
                            )),
                            inputs,
                        },
                    );
                }
                Measure::Sum { field, column } => {
                    let mut values = members.iter().map(|member| member.cells.get(field));
                    let sum = values.next().flatten().cloned().and_then(|initial| {
                        values.try_fold(initial, |mut total, next| {
                            let next = next?;
                            total.value = calculate(&total.value, &next.value, Calculation::Add)?;
                            total.inputs.extend(next.inputs.iter().cloned());
                            Some(total)
                        })
                    });
                    if let Some(sum) = sum {
                        row.cells.insert(column.clone(), sum);
                    } else {
                        row.findings.push(format!("{column}:unresolved_sum"));
                    }
                }
            }
        }
        output.push(row);
    }
    Ok((output, 0, excluded))
}

fn currency_fields<'a>(measures: &'a [Measure], schema: &Columns) -> Vec<&'a String> {
    measures
        .iter()
        .filter_map(|measure| match measure {
            Measure::Sum { field, .. } if schema[field] == FieldType::Money => Some(field),
            _ => None,
        })
        .collect()
}

fn group_key(row: &Row, fields: &[String], currencies: &[&String]) -> Result<Option<Vec<u8>>> {
    let key = fields
        .iter()
        .map(|field| row.cells.get(field).map(|cell| &cell.value))
        .collect::<Option<Vec<_>>>();
    let units = currencies
        .iter()
        .map(
            |field| match row.cells.get(*field).map(|cell| &cell.value) {
                Some(Scalar::Money { currency, .. }) => Some(currency),
                _ => None,
            },
        )
        .collect::<Option<Vec<_>>>();
    // Grouping must never combine different currencies or count an unknown
    // amount in a known unit group.
    Ok(key
        .zip(units)
        .map(|parts| serde_json::to_vec(&parts))
        .transpose()?)
}
