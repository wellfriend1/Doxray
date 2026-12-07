//! Review-screen corrections of extracted values (architecture §12.1, §14.2).
//!
//! A correction is stored as `edited_value` next to the field's original
//! `value`, which is never overwritten, so the result always shows what the
//! engine read and what the reviewer changed. Downloads use the edited value:
//! the renderers draw from [`effective`], where every `value` is replaced by
//! its `edited_value`.
//!
//! The wf-ocr API applies edits ([`apply`]) to the stored canonical document;
//! the OCR worker re-renders the other formats from [`effective`].

use serde_json::{Map, Value};

use crate::model::{ExtractedDocument, OcrDocument};

/// The key a correction is stored under, next to `value`.
pub const EDITED_VALUE: &str = "edited_value";
/// The longest corrected value.
pub const MAX_EDIT_CHARS: usize = 4_000;

/// One correction: `Some(value)` sets it, `None` removes it (back to the
/// value the engine read).
pub type Edit = Option<Value>;

/// The corrections of one extracted document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocumentEdits {
    /// Field name → correction.
    pub fields: Vec<(String, Edit)>,
    /// (line item index, column) → correction.
    pub line_items: Vec<(usize, String, Edit)>,
}

impl DocumentEdits {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.line_items.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("the result has no extracted document {0}")]
    NoDocument(usize),
    #[error("the document has no field {0:?}")]
    UnknownField(String),
    #[error("the document has no line item {0}")]
    NoLineItem(usize),
    #[error("line item {0} has no column {1:?}")]
    UnknownColumn(usize, String),
    #[error("a corrected value is text of at most {MAX_EDIT_CHARS} characters, true or false")]
    BadValue,
}

fn check_value(value: &Value) -> Result<(), EditError> {
    match value {
        Value::String(text) if text.chars().count() <= MAX_EDIT_CHARS => Ok(()),
        Value::Bool(_) => Ok(()),
        _ => Err(EditError::BadValue),
    }
}

/// Sets or clears the correction of one field slot. A bare value (not an
/// object) becomes `{ "value": … }` before a correction is added.
fn edit_slot(slot: &mut Value, edit: &Edit) {
    match edit {
        Some(value) => {
            if !slot.is_object() {
                let original = slot.take();
                let mut object = Map::new();
                object.insert("value".into(), original);
                *slot = Value::Object(object);
            }
            if let Some(object) = slot.as_object_mut() {
                object.insert(EDITED_VALUE.into(), value.clone());
            }
        }
        None => {
            if let Some(object) = slot.as_object_mut() {
                object.remove(EDITED_VALUE);
            }
        }
    }
}

/// Applies every correction to document `index`, or none of them: each is
/// checked (the field or column exists, the value is allowed) first.
/// Returns how many slots changed.
pub fn apply(
    doc: &mut OcrDocument,
    index: usize,
    edits: &DocumentEdits,
) -> Result<usize, EditError> {
    let document = doc
        .documents
        .get_mut(index)
        .ok_or(EditError::NoDocument(index))?;
    for (name, edit) in &edits.fields {
        if !document.fields.contains_key(name) {
            return Err(EditError::UnknownField(name.clone()));
        }
        if let Some(value) = edit {
            check_value(value)?;
        }
    }
    for (row, column, edit) in &edits.line_items {
        let item = document
            .line_items
            .get(*row)
            .ok_or(EditError::NoLineItem(*row))?;
        if !item.contains_key(column) {
            return Err(EditError::UnknownColumn(*row, column.clone()));
        }
        if let Some(value) = edit {
            check_value(value)?;
        }
    }
    let mut changed = 0;
    for (name, edit) in &edits.fields {
        if let Some(slot) = document.fields.get_mut(name) {
            let before = slot.clone();
            edit_slot(slot, edit);
            changed += usize::from(*slot != before);
        }
    }
    for (row, column, edit) in &edits.line_items {
        if let Some(slot) = document
            .line_items
            .get_mut(*row)
            .and_then(|item| item.get_mut(column))
        {
            let before = slot.clone();
            edit_slot(slot, edit);
            changed += usize::from(*slot != before);
        }
    }
    Ok(changed)
}

/// The value a download shows for a slot: the correction when there is one.
pub fn effective_value(slot: &Value) -> &Value {
    match slot {
        Value::Object(object) => object
            .get(EDITED_VALUE)
            .or_else(|| object.get("value"))
            .unwrap_or(slot),
        other => other,
    }
}

fn effective_slot(slot: &mut Value) {
    if let Value::Object(object) = slot
        && let Some(edited) = object.remove(EDITED_VALUE)
    {
        object.insert("value".into(), edited);
    }
}

fn effective_document(document: &mut ExtractedDocument) {
    document.fields.values_mut().for_each(effective_slot);
    for item in &mut document.line_items {
        item.values_mut().for_each(effective_slot);
    }
}

/// The document as downloads show it: every corrected `value` replaced by its
/// `edited_value` (the corrections themselves are not repeated).
pub fn effective(doc: &OcrDocument) -> OcrDocument {
    let mut out = doc.clone();
    out.documents.iter_mut().for_each(effective_document);
    out
}

/// Whether any value of the result has been corrected.
pub fn has_edits(doc: &OcrDocument) -> bool {
    let edited = |slot: &Value| slot.get(EDITED_VALUE).is_some();
    doc.documents.iter().any(|d| {
        d.fields.values().any(edited) || d.line_items.iter().any(|i| i.values().any(edited))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::EngineVersion;
    use serde_json::json;

    fn doc() -> OcrDocument {
        let mut fields = Map::new();
        fields.insert(
            "invoice_number".into(),
            json!({"value": "INV-2041", "confidence": 0.62}),
        );
        fields.insert("currency".into(), json!("INR"));
        let mut item = Map::new();
        item.insert("amount".into(), json!({"value": "10000.00"}));
        OcrDocument {
            job_id: "ocrjob_a".into(),
            engine: EngineVersion::ExtractV1,
            pages: Vec::new(),
            documents: vec![ExtractedDocument {
                doc_type: "invoice".into(),
                type_confidence: 0.9,
                pages: vec![1],
                fields,
                line_items: vec![item],
                checks: Vec::new(),
                document_inconsistent: false,
                flags: Vec::new(),
            }],
            failed_pages: Vec::new(),
            usage: Default::default(),
            shaping: None,
        }
    }

    #[test]
    fn a_correction_sits_next_to_the_original_and_downloads_use_it() {
        let mut d = doc();
        let edits = DocumentEdits {
            fields: vec![
                ("invoice_number".into(), Some(json!("INV-2042"))),
                ("currency".into(), Some(json!("USD"))),
            ],
            line_items: vec![(0, "amount".into(), Some(json!("10500.00")))],
        };
        assert_eq!(apply(&mut d, 0, &edits), Ok(3));
        let fields = &d.documents[0].fields;
        assert_eq!(
            fields["invoice_number"],
            json!({"value": "INV-2041", "confidence": 0.62, "edited_value": "INV-2042"})
        );
        assert_eq!(
            fields["currency"],
            json!({"value": "INR", "edited_value": "USD"})
        );
        assert!(has_edits(&d));
        let shown = effective(&d);
        assert_eq!(
            shown.documents[0].fields["invoice_number"],
            json!({"value": "INV-2042", "confidence": 0.62})
        );
        assert_eq!(
            shown.documents[0].line_items[0]["amount"],
            json!({"value": "10500.00"})
        );
        assert_eq!(
            effective_value(&d.documents[0].fields["currency"]),
            &json!("USD")
        );
        // Clearing goes back to what the engine read; a replay changes nothing.
        let clear = DocumentEdits {
            fields: vec![("invoice_number".into(), None)],
            line_items: Vec::new(),
        };
        assert_eq!(apply(&mut d, 0, &clear), Ok(1));
        assert_eq!(apply(&mut d, 0, &clear), Ok(0));
        assert_eq!(d.documents[0].fields["invoice_number"]["value"], "INV-2041");
    }

    #[test]
    fn unknown_targets_and_bad_values_change_nothing() {
        let original = doc();
        for (edits, error) in [
            (
                DocumentEdits {
                    fields: vec![("total".into(), Some(json!("1")))],
                    ..Default::default()
                },
                EditError::UnknownField("total".into()),
            ),
            (
                DocumentEdits {
                    line_items: vec![(3, "amount".into(), Some(json!("1")))],
                    ..Default::default()
                },
                EditError::NoLineItem(3),
            ),
            (
                DocumentEdits {
                    line_items: vec![(0, "qty".into(), Some(json!("1")))],
                    ..Default::default()
                },
                EditError::UnknownColumn(0, "qty".into()),
            ),
            (
                DocumentEdits {
                    fields: vec![
                        ("currency".into(), Some(json!("USD"))),
                        ("invoice_number".into(), Some(json!(7))),
                    ],
                    ..Default::default()
                },
                EditError::BadValue,
            ),
            (
                DocumentEdits {
                    fields: vec![(
                        "currency".into(),
                        Some(json!("x".repeat(MAX_EDIT_CHARS + 1))),
                    )],
                    ..Default::default()
                },
                EditError::BadValue,
            ),
        ] {
            let mut d = original.clone();
            assert_eq!(apply(&mut d, 0, &edits), Err(error));
            assert_eq!(d, original, "all or nothing");
        }
        let mut d = original.clone();
        assert_eq!(
            apply(&mut d, 1, &DocumentEdits::default()),
            Err(EditError::NoDocument(1))
        );
        assert!(!has_edits(&original));
    }
}
