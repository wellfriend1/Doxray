//! A complete-match planner for the supported offline instruction vocabulary.

use super::*;
use crate::extraction::{Format, Plan, Template};

/// Returns `None` when a clause needs a planner or a manually edited plan.
/// No part of an unsupported instruction is silently dropped.
pub fn compile_instruction(instruction: &str, selected: Option<Template>) -> Option<Plan> {
    if instruction.len() > 2048 || instruction.chars().any(char::is_control) {
        return None;
    }
    let text = instruction.trim().trim_end_matches('.');
    let lower = text.to_ascii_lowercase();
    let (text, lower, formats) = match lower.rfind(" and export ") {
        Some(index) => {
            let formats = lower[index + " and export ".len()..].replace(" and ", ",");
            let formats = formats
                .split(',')
                .map(|format| export(format.trim()))
                .collect::<Option<Vec<_>>>()?;
            (&text[..index], &lower[..index], formats)
        }
        None => (text, lower.as_str(), vec![Format::Json]),
    };
    let (verb, phrase) = lower.split_once(' ')?;
    let mut plan = match verb {
        "extract" | "find" | "list" => {
            let (preset, condition) =
                phrase
                    .split_once(" where ")
                    .map_or((phrase, None), |(preset, _)| {
                        let condition =
                            &text[text.len() - phrase.len() + preset.len() + " where ".len()..];
                        (preset, Some(condition))
                    });
            let mut plan = match preset {
                "employee details" => Template::EmployeeDetails,
                "key details" => Template::KeyDetails,
                "records" => selected?,
                _ => return None,
            }
            .prefill();
            if let Some(condition) = condition {
                let (field, literal) = condition.split_once(' ')?;
                let (comparison, literal) = if let Some(value) = literal.strip_prefix("is ") {
                    (Comparison::Equal, value.strip_prefix('"')?.strip_suffix('"')?)
                } else if let Some(value) = literal.strip_prefix("before ") {
                    (Comparison::Less, value)
                } else {
                    (Comparison::Greater, literal.strip_prefix("after ")?)
                };
                if literal.contains('"') {
                    return None;
                }
                plan.workflow = Some(single(Step::Filter {
                    field: field.to_ascii_lowercase(),
                    comparison,
                    value: literal.into(),
                }));
            }
            plan
        }
        "count" | "sum" => {
            let mut plan = selected.unwrap_or(Template::KeyDetails).prefill();
            let (value, group) = phrase
                .split_once(" by ")
                .map_or((phrase, None), |(field, group)| (field, Some(group)));
            let measure = match verb {
                "count" if value == "records" => Measure::Count {
                    column: "record_count".into(),
                },
                "sum" => Measure::Sum {
                    field: value.into(),
                    column: "total".into(),
                },
                _ => return None,
            };
            plan.workflow = Some(single(Step::Aggregate {
                group_by: group.into_iter().map(str::to_owned).collect(),
                measures: vec![measure],
            }));
            plan
        }
        _ => return None,
    };
    plan.formats = formats;
    plan.validate().ok()?;
    Some(plan)
}

fn single(step: Step) -> Workflow {
    Workflow {
        nodes: vec![Node {
            id: "result".into(),
            input: RECORDS.into(),
            step,
        }],
        output: "result".into(),
    }
}

fn export(text: &str) -> Option<Format> {
    Some(match text {
        "json" => Format::Json,
        "jsonl" => Format::Jsonl,
        "md" | "markdown" => Format::Md,
        "txt" | "plain text" => Format::Txt,
        "csv" => Format::Csv,
        "tsv" => Format::Tsv,
        "pdf" => Format::Pdf,
        "docx" | "word" => Format::Docx,
        "xlsx" | "excel" => Format::Xlsx,
        "html" => Format::Html,
        "parquet" => Format::Parquet,
        "zip" => Format::Zip,
        "per-document zip" => Format::DocumentZip,
        _ => return None,
    })
}
