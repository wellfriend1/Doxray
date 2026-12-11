//! Typed workflow plans. Only local, deterministic operators are expressible.

use std::collections::BTreeMap;
#[cfg(feature = "providers")]
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
#[cfg(feature = "providers")]
use serde_json::{Value, json};

use crate::RunError;
use crate::extraction::{Field, FieldType};
use crate::store::Result;

mod instruction;
pub use instruction::compile_instruction;

const RECORDS: &str = "records";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub nodes: Vec<Node>,
    pub output: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub input: String,
    pub step: Step,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Filter {
        field: String,
        comparison: Comparison,
        value: String,
    },
    Calculate {
        column: String,
        operation: Calculation,
        left: String,
        right: String,
    },
    Verify {
        column: String,
        left: String,
        right: String,
        /// Absolute tolerance, in the same unit as the operands.
        tolerance: Option<String>,
    },
    Join {
        right: String,
        left_key: String,
        right_key: String,
        columns: Vec<Projection>,
    },
    Aggregate {
        group_by: Vec<String>,
        measures: Vec<Measure>,
    },
    Select {
        columns: Vec<Projection>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    Greater,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Calculation {
    Add,
    Subtract,
    Multiply,
    Divide,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Projection {
    pub field: String,
    pub column: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Measure {
    Count { column: String },
    Sum { field: String, column: String },
}

type Columns = BTreeMap<String, FieldType>;

impl Workflow {
    pub fn validate(&self, fields: &[Field]) -> Result<()> {
        self.schemas(fields).map(|_| ())
    }

    fn schemas(&self, fields: &[Field]) -> Result<BTreeMap<String, Columns>> {
        if self.nodes.len() > 16 {
            return Err(invalid("workflow has more than 16 operators"));
        }
        let mut relations = BTreeMap::from([(
            RECORDS.into(),
            fields
                .iter()
                .map(|field| (field.id.clone(), field.kind))
                .collect::<Columns>(),
        )]);
        for node in &self.nodes {
            let input = relations
                .get(&node.input)
                .ok_or_else(|| invalid("workflow input is not an earlier relation"))?;
            let mut output = input.clone();
            match &node.step {
                Step::Filter {
                    field,
                    comparison,
                    value,
                } => {
                    let kind = required_column(input, field)?;
                    let Some(literal) = parse_value(value, kind) else {
                        return Err(invalid(
                            "filter value has the wrong type or no explicit currency",
                        ));
                    };
                    if !matches!(comparison, Comparison::Equal | Comparison::NotEqual)
                        && matches!(literal, Scalar::Text(_))
                    {
                        return Err(invalid(
                            "ordered filters require a number, date or money field",
                        ));
                    }
                }
                Step::Calculate {
                    column,
                    operation,
                    left,
                    right,
                } => {
                    use FieldType::{Money, Number};
                    let kinds = (
                        required_column(input, left)?,
                        required_column(input, right)?,
                    );
                    let result = match (*operation, kinds) {
                        (_, (Number, Number)) => Number,
                        (Calculation::Add | Calculation::Subtract, (Money, Money)) => Money,
                        (Calculation::Multiply, (Money, Number) | (Number, Money))
                        | (Calculation::Divide, (Money, Number)) => Money,
                        _ => return Err(invalid("calculation has incompatible operand types")),
                    };
                    insert_column(&mut output, column, result)?;
                }
                Step::Verify {
                    column,
                    left,
                    right,
                    tolerance,
                } => {
                    let kind = required_column(input, left)?;
                    if kind != required_column(input, right)?
                        || tolerance.as_ref().is_some_and(|value| {
                            !matches!(kind, FieldType::Number | FieldType::Money)
                                || parse_value(value, kind).is_none_or(
                                    |tolerance| match tolerance {
                                        Scalar::Number(amount) | Scalar::Money { amount, .. } => {
                                            amount.starts_with('-')
                                        }
                                        _ => true,
                                    },
                                )
                        })
                    {
                        return Err(invalid(
                            "verification requires compatible operands and a nonnegative tolerance",
                        ));
                    }
                    insert_column(&mut output, column, FieldType::Text)?;
                }
                Step::Join {
                    right,
                    left_key,
                    right_key,
                    columns,
                } => {
                    let source = relations
                        .get(right)
                        .ok_or_else(|| invalid("join input is not an earlier relation"))?;
                    if required_column(input, left_key)? != required_column(source, right_key)? {
                        return Err(invalid("join keys have different types"));
                    }
                    project(&mut output, source, columns)?;
                }
                Step::Aggregate { group_by, measures } => {
                    if group_by.len() > 8 || measures.is_empty() || measures.len() > 8 {
                        return Err(invalid("invalid number of grouping fields or measures"));
                    }
                    output.clear();
                    for field in group_by {
                        insert_column(&mut output, field, required_column(input, field)?)?;
                    }
                    for measure in measures {
                        match measure {
                            Measure::Count { column } => {
                                insert_column(&mut output, column, FieldType::Number)?
                            }
                            Measure::Sum { field, column } => {
                                let kind = required_column(input, field)?;
                                if !matches!(kind, FieldType::Number | FieldType::Money) {
                                    return Err(invalid("sum requires a number or money field"));
                                }
                                insert_column(&mut output, column, kind)?;
                            }
                        }
                    }
                }
                Step::Select { columns } => {
                    output.clear();
                    project(&mut output, input, columns)?;
                }
            }
            if !identifier(&node.id)
                || output.len() > 32
                || relations.insert(node.id.clone(), output).is_some()
            {
                return Err(invalid(
                    "invalid workflow relation name, duplicate relation or too many columns",
                ));
            }
        }
        if !relations.contains_key(&self.output) {
            return Err(invalid("workflow output does not identify a relation"));
        }
        Ok(relations)
    }
}

fn required_column(columns: &Columns, name: &str) -> Result<FieldType> {
    columns
        .get(name)
        .copied()
        .ok_or_else(|| invalid("workflow references an unknown column"))
}

fn insert_column(columns: &mut Columns, name: &str, kind: FieldType) -> Result<()> {
    if !identifier(name) || columns.insert(name.to_owned(), kind).is_some() {
        return Err(invalid("invalid or duplicate workflow column"));
    }
    Ok(())
}

fn project(target: &mut Columns, input: &Columns, options: &[Projection]) -> Result<()> {
    if options.is_empty() || options.len() > 32 {
        return Err(invalid("projection must select 1–32 columns"));
    }
    for mapping in options {
        insert_column(
            target,
            &mapping.column,
            required_column(input, &mapping.field)?,
        )?;
    }
    Ok(())
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum Scalar {
    Text(String),
    Date(String),
    Number(String),
    Money { currency: String, amount: String },
}

impl Scalar {
    #[cfg(feature = "providers")]
    pub(crate) fn display(&self) -> String {
        match self {
            Self::Text(text) | Self::Date(text) | Self::Number(text) => text.clone(),
            Self::Money { currency, amount } => format!("{amount} {currency}"),
        }
    }
}

const SCALE: u32 = 6;

fn parse_value(raw: &str, kind: FieldType) -> Option<Scalar> {
    use crate::money::{self, Decimal};
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 512 || raw.chars().any(char::is_control) {
        return None;
    }
    Some(match kind {
        FieldType::Text => Scalar::Text(raw.into()),
        FieldType::Date => {
            let (year, rest) = raw.split_once('-')?;
            let (month, day) = rest.split_once('-')?;
            if [year.len(), month.len(), day.len()] != [4, 2, 2]
                || ![year, month, day]
                    .iter()
                    .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            let (year, month, day) = (
                year.parse::<u32>().ok()?,
                month.parse::<u32>().ok()?,
                day.parse::<u32>().ok()?,
            );
            let limit = match month {
                1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                4 | 6 | 9 | 11 => 30,
                2 => 28 + u32::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)),
                _ => return None,
            };
            if year == 0 || !(1..=limit).contains(&day) {
                return None;
            }
            Scalar::Date(raw.into())
        }
        FieldType::Number => Scalar::Number(money::format(
            Decimal::parse(raw, SCALE)?.minor_units(SCALE)?,
            SCALE,
        )),
        FieldType::Money => {
            let mut items = raw.split_whitespace();
            let (left, right) = (items.next()?, items.next()?);
            if items.next().is_some() {
                return None;
            }
            let (currency, amount) = if money::scale(left).is_some() {
                (left, right)
            } else {
                (right, left)
            };
            let scale = money::scale(currency)?;
            let amount = money::format(Decimal::parse(amount, scale)?.minor_units(scale)?, scale);
            Scalar::Money {
                currency: currency.into(),
                amount,
            }
        }
    })
}

#[cfg(feature = "providers")]
pub(crate) fn schema() -> Value {
    fn object(properties: Value) -> Value {
        let required: Vec<_> = properties
            .as_object()
            .expect("schema object")
            .keys()
            .cloned()
            .collect();
        json!({"type":"object","additionalProperties":false,"properties":properties,"required":required})
    }
    let string = json!({"type":"string"});
    let key = |names: &[&str]| json!({"type":"string","enum":names});
    let projection =
        json!({"type":"array","items":object(json!({"field":string,"column":string}))});
    let measures = json!({"type":"array","items":{"anyOf":[
        object(json!({"op":key(&["count"]),"column":string})),
        object(json!({"op":key(&["sum"]),"column":string,"field":string})),
    ]}});
    let step = json!({"anyOf":[
        object(json!({"op":key(&["filter"]),"field":string,"comparison":key(&["equal","not_equal","less","greater"]),"value":string})),
        object(json!({"op":key(&["calculate"]),"column":string,"operation":key(&["add","subtract","multiply","divide"]),"left":string,"right":string})),
        object(json!({"op":key(&["verify"]),"column":string,"left":string,"right":string,"tolerance":{"type":["string","null"]}})),
        object(json!({"op":key(&["join"]),"right":string,"left_key":string,"right_key":string,"columns":projection})),
        object(json!({"op":key(&["aggregate"]),"group_by":{"type":"array","items":string},"measures":measures})),
        object(json!({"op":key(&["select"]),"columns":projection})),
    ]});
    json!({"anyOf":[{"type":"null"},object(json!({
        "nodes":{"type":"array","items":object(json!({"id":string,"input":string,"step":step}))},
        "output":string
    }))]})
}

#[cfg(feature = "providers")]
mod execution;
#[cfg(feature = "providers")]
pub(crate) use execution::WorkflowReport;
#[cfg(feature = "spill")]
pub(crate) use execution::spill;
