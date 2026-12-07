//! Extraction schemas: the built-in document types (architecture §9.2),
//! custom schemas (§9.4, validated in code) and queries (questions as a
//! built-in schema shape), and the strict JSON output schema the extract
//! call must satisfy.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Money,
    Date,
    Boolean,
    TaxId,
    Enum,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub name: String,
    pub kind: FieldKind,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
}

/// What one document is extracted into.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocSchema {
    pub doc_type: String,
    pub fields: Vec<FieldSpec>,
    /// The repeating rows (line items, transactions, form pairs).
    pub items: Vec<FieldSpec>,
}

fn f(name: &str, kind: FieldKind, description: &str) -> FieldSpec {
    FieldSpec {
        name: name.into(),
        kind,
        description: description.into(),
        enum_values: vec![],
    }
}

/// Every type `classify` may return.
pub const DOC_TYPES: [&str; 10] = [
    "invoice",
    "receipt",
    "bank_statement",
    "purchase_order",
    "payslip",
    "id_document",
    "resume",
    "utility_bill",
    "form",
    "generic",
];

/// The built-in schema for a type; types without one use `generic`.
pub fn builtin(doc_type: &str) -> DocSchema {
    use FieldKind::*;
    let (fields, items) = match doc_type {
        "invoice" => (
            vec![
                f(
                    "vendor_name",
                    Text,
                    "Seller's name, usually in the letterhead at the top",
                ),
                f(
                    "vendor_address",
                    Text,
                    "Seller's address under the letterhead",
                ),
                f("buyer_name", Text, "Customer's name, in the bill-to block"),
                f("invoice_number", Text, "Invoice number near the title"),
                f("invoice_date", Date, "Issue date near the invoice number"),
                f("due_date", Date, "Payment due date"),
                f("vendor_tax_id", TaxId, "Seller's GSTIN, VAT number or EIN"),
                f("buyer_tax_id", TaxId, "Customer's GSTIN, VAT number or EIN"),
                f("currency", Text, "ISO 4217 code of the amounts"),
                f("subtotal", Money, "Sum of the line items before tax"),
                f("tax_total", Money, "Total tax (GST, VAT, sales tax)"),
                f("discount_total", Money, "Total discount, if any"),
                f("total", Money, "Grand total payable"),
                f("bank_details", Text, "Bank account details for payment"),
            ],
            vec![
                f("description", Text, "Item description"),
                f("hsn_sac", Text, "HSN or SAC code, if printed"),
                f("quantity", Number, "Quantity"),
                f("unit", Text, "Unit of measure"),
                f("rate", Money, "Unit price"),
                f("discount", Money, "Row discount, if any"),
                f("tax", Money, "Row tax, if any"),
                f("amount", Money, "Row amount"),
                f(
                    "currency",
                    Text,
                    "ISO 4217 code of the row amount when the invoice mixes currencies",
                ),
            ],
        ),
        "receipt" => (
            vec![
                f("merchant_name", Text, "Shop name at the top"),
                f("date", Date, "Purchase date"),
                f("time", Text, "Purchase time"),
                f("payment_method", Text, "Card, cash or other"),
                f("currency", Text, "ISO 4217 code of the amounts"),
                f("subtotal", Money, "Sum before tax"),
                f("tax_total", Money, "Tax"),
                f("total", Money, "Total paid"),
            ],
            vec![
                f("item", Text, "Item name"),
                f("quantity", Number, "Quantity"),
                f("price", Money, "Line price"),
            ],
        ),
        "bank_statement" => (
            vec![
                f("bank_name", Text, "Bank name in the letterhead"),
                f("account_holder", Text, "Account holder's name"),
                f("account_number", Text, "Account number"),
                f("period_start", Date, "First day of the statement period"),
                f("period_end", Date, "Last day of the statement period"),
                f("currency", Text, "ISO 4217 code of the amounts"),
                f(
                    "opening_balance",
                    Money,
                    "Balance at the start of the period",
                ),
                f("closing_balance", Money, "Balance at the end of the period"),
            ],
            vec![
                f("date", Date, "Transaction date"),
                f("description", Text, "Transaction description"),
                f("debit", Money, "Amount out"),
                f("credit", Money, "Amount in"),
                f("balance", Money, "Balance after the transaction"),
            ],
        ),
        "purchase_order" => (
            vec![
                f("buyer_name", Text, "Ordering company"),
                f("supplier_name", Text, "Supplier"),
                f("po_number", Text, "Purchase order number"),
                f("order_date", Date, "Order date"),
                f("delivery_date", Date, "Requested delivery date"),
                f("terms", Text, "Payment or delivery terms"),
                f("currency", Text, "ISO 4217 code of the amounts"),
                f("subtotal", Money, "Sum of the lines"),
                f("total", Money, "Order total"),
            ],
            vec![
                f("item", Text, "Item"),
                f("quantity", Number, "Quantity"),
                f("rate", Money, "Unit price"),
                f("amount", Money, "Line amount"),
            ],
        ),
        "form" => (
            vec![
                f("title", Text, "The form's title"),
                f("date", Date, "The date filled in, if any"),
            ],
            vec![
                f("label", Text, "A printed field label"),
                f(
                    "value",
                    Text,
                    "What was filled in; checkboxes as true or false",
                ),
            ],
        ),
        _ => (
            vec![
                f("title", Text, "The document's title"),
                f("document_date", Date, "The main date of the document"),
                f("reference_number", Text, "Its reference or document number"),
                f(
                    "parties",
                    Text,
                    "The people or organizations named as parties",
                ),
                f("total_amount", Money, "The main amount, if any"),
                f("currency", Text, "ISO 4217 code of the amount"),
            ],
            vec![
                f("label", Text, "A printed label"),
                f("value", Text, "Its value"),
            ],
        ),
    };
    let doc_type = if matches!(
        doc_type,
        "invoice" | "receipt" | "bank_statement" | "purchase_order" | "form"
    ) {
        doc_type
    } else {
        "generic"
    };
    DocSchema {
        doc_type: doc_type.into(),
        fields,
        items,
    }
}

/// Questions as a schema: one field per question (`q1`, `q2`, ...).
pub fn queries(doc_type: &str, questions: &[String]) -> DocSchema {
    DocSchema {
        doc_type: doc_type.into(),
        fields: questions
            .iter()
            .enumerate()
            .map(|(i, q)| f(&format!("q{}", i + 1), FieldKind::Text, q))
            .collect(),
        items: vec![],
    }
}

fn field_value_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["value", "source", "page", "confidence"],
        "properties": {
            "value": {"type": ["string", "null"]},
            "source": {"type": ["string", "null"]},
            "page": {"type": ["integer", "null"]},
            "confidence": {"type": "number"}
        }
    })
}

fn object_of(fields: &[FieldSpec]) -> Value {
    let mut props = Map::new();
    for fs in fields {
        props.insert(fs.name.clone(), field_value_schema());
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        "properties": props
    })
}

/// The strict output schema for an extract call.
pub fn output_schema(s: &DocSchema) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["fields", "line_items"],
        "properties": {
            "fields": object_of(&s.fields),
            "line_items": {"type": "array", "items": object_of(&s.items)}
        }
    })
}

/// The field list sent in the user message.
pub fn describe(s: &DocSchema) -> String {
    let mut out = String::from("Fields:\n");
    for f in &s.fields {
        out.push_str(&format!("- {} ({:?}): {}\n", f.name, f.kind, f.description));
    }
    if !s.items.is_empty() {
        out.push_str("Line item columns:\n");
        for f in &s.items {
            out.push_str(&format!("- {} ({:?}): {}\n", f.name, f.kind, f.description));
        }
    }
    out
}

/// Why a custom schema was refused (`422 schema_invalid` with this reason).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("schema_invalid: {0}")]
pub struct SchemaError(pub String);

pub const MAX_FIELDS: usize = 60;

fn snake(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn kind_of(t: &str) -> Option<FieldKind> {
    Some(match t {
        "string" => FieldKind::Text,
        "number" | "integer" => FieldKind::Number,
        "money" => FieldKind::Money,
        "date" => FieldKind::Date,
        "boolean" => FieldKind::Boolean,
        "enum" => FieldKind::Enum,
        _ => return None,
    })
}

/// Validates a custom schema given as JSON Schema (`{"type": "object",
/// "properties": {...}}`) or as the build_schema field list (`{"fields":
/// [...]}`): at most 60 fields and 2 levels of nesting, snake_case names
/// without duplicates, only string / number / date / boolean / enum and
/// one array of objects (the repeating rows).
pub fn validate_custom(doc_type: &str, schema: &Value) -> Result<DocSchema, SchemaError> {
    let err = |m: &str| SchemaError(m.to_owned());
    // Normalize both shapes to (name, type, description, enum, items).
    type Raw = (String, String, String, Vec<String>, Vec<Value>);
    let parse_list = |v: &Value| -> Result<Vec<Raw>, SchemaError> {
        if let Some(props) = v.get("properties").and_then(Value::as_object) {
            props
                .iter()
                .map(|(name, p)| {
                    let mut t = p
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("string")
                        .to_owned();
                    if p.get("format").and_then(Value::as_str) == Some("date") {
                        t = "date".into();
                    }
                    let en: Vec<String> = p
                        .get("enum")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !en.is_empty() {
                        t = "enum".into();
                    }
                    let items = if t == "array" {
                        p.get("items").map(|i| vec![i.clone()]).unwrap_or_default()
                    } else {
                        vec![]
                    };
                    Ok((
                        name.clone(),
                        t,
                        p.get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        en,
                        items,
                    ))
                })
                .collect()
        } else if let Some(list) = v.get("fields").and_then(Value::as_array) {
            list.iter()
                .map(|p| {
                    let name = p
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err("every field needs a name"))?
                        .to_owned();
                    let t = p
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("string")
                        .to_owned();
                    let en = p
                        .get("enum_values")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let items = p
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|a| vec![json!({"fields": a})])
                        .unwrap_or_default();
                    Ok((
                        name,
                        t,
                        p.get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        en,
                        items,
                    ))
                })
                .collect()
        } else {
            Err(err("a schema needs properties or fields"))
        }
    };
    let top = parse_list(schema)?;
    let mut fields = Vec::new();
    let mut items: Option<Vec<FieldSpec>> = None;
    let mut names: Vec<String> = Vec::new();
    let mut count = 0usize;
    for (name, t, desc, en, sub) in top {
        if !snake(&name) {
            return Err(SchemaError(format!(
                "field name {name:?} is not snake_case"
            )));
        }
        if names.contains(&name) {
            return Err(SchemaError(format!("field {name} appears twice")));
        }
        names.push(name.clone());
        count += 1;
        if t == "array" || t == "object" {
            if items.is_some() {
                return Err(err(
                    "only one repeating table (array of objects) is supported",
                ));
            }
            let inner = sub
                .first()
                .ok_or_else(|| err("an array needs item fields"))?;
            let inner = parse_list(inner)?;
            let mut cols = Vec::new();
            let mut col_names: Vec<String> = Vec::new();
            for (cn, ct, cd, ce, csub) in inner {
                if !csub.is_empty() || ct == "array" || ct == "object" {
                    return Err(err("schemas nest at most 2 levels"));
                }
                if !snake(&cn) || col_names.contains(&cn) {
                    return Err(SchemaError(format!(
                        "column name {cn:?} is not snake_case or appears twice"
                    )));
                }
                col_names.push(cn.clone());
                let kind =
                    kind_of(&ct).ok_or_else(|| SchemaError(format!("type {ct} is not allowed")))?;
                cols.push(FieldSpec {
                    name: cn,
                    kind,
                    description: cd,
                    enum_values: ce,
                });
                count += 1;
            }
            items = Some(cols);
        } else {
            let kind =
                kind_of(&t).ok_or_else(|| SchemaError(format!("type {t} is not allowed")))?;
            if kind == FieldKind::Enum && en.is_empty() {
                return Err(SchemaError(format!("enum field {name} has no values")));
            }
            fields.push(FieldSpec {
                name,
                kind,
                description: desc,
                enum_values: en,
            });
        }
        if count > MAX_FIELDS {
            return Err(SchemaError(format!("more than {MAX_FIELDS} fields")));
        }
    }
    if fields.is_empty() && items.is_none() {
        return Err(err("the schema has no fields"));
    }
    Ok(DocSchema {
        doc_type: doc_type.into(),
        fields,
        items: items.unwrap_or_default(),
    })
}

/// The build_schema output schema.
pub fn build_schema_output() -> Value {
    let col = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "type", "description"],
        "properties": {
            "name": {"type": "string"},
            "type": {"type": "string", "enum": ["string", "number", "date", "boolean"]},
            "description": {"type": "string"}
        }
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["fields"],
        "properties": {
            "fields": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "type", "description", "enum_values", "items"],
                    "properties": {
                        "name": {"type": "string"},
                        "type": {"type": "string", "enum": ["string", "number", "date", "boolean", "enum", "array"]},
                        "description": {"type": "string"},
                        "enum_values": {"type": "array", "items": {"type": "string"}},
                        "items": {"type": "array", "items": col}
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_types_compile_to_strict_schemas() {
        for t in [
            "invoice",
            "receipt",
            "bank_statement",
            "purchase_order",
            "form",
            "generic",
            "payslip",
        ] {
            let s = builtin(t);
            ocr_models::output::check_schema(&output_schema(&s)).unwrap();
            assert!(!s.fields.is_empty());
        }
        assert_eq!(
            builtin("payslip").doc_type,
            "generic",
            "types without a schema use generic"
        );
        let q = queries(
            "generic",
            &["Who signed?".into(), "What is the total?".into()],
        );
        assert_eq!(q.fields[1].name, "q2");
        ocr_models::output::check_schema(&build_schema_output()).unwrap();
    }

    #[test]
    fn custom_schemas_are_validated() {
        let ok = json!({"type": "object", "properties": {
            "vendor": {"type": "string", "description": "Seller"},
            "invoice_date": {"type": "string", "format": "date"},
            "items": {"type": "array", "items": {"type": "object", "properties": {"hsn": {"type": "string"}, "amount": {"type": "number"}}}}
        }});
        let s = validate_custom("invoice", &ok).unwrap();
        assert_eq!(s.fields.len(), 2);
        assert_eq!(s.fields[1].kind, FieldKind::Date);
        assert_eq!(s.items.len(), 2);
        let too_many: Map<String, Value> = (0..61)
            .map(|i| (format!("f{i}"), json!({"type": "string"})))
            .collect();
        assert!(
            validate_custom("x", &json!({"properties": too_many}))
                .unwrap_err()
                .0
                .contains("60")
        );
        assert!(
            validate_custom("x", &json!({"properties": {"BadName": {"type": "string"}}})).is_err()
        );
        assert!(validate_custom("x", &json!({"properties": {"a": {"type": "object"}}})).is_err());
        let deep = json!({"properties": {"rows": {"type": "array", "items": {"properties": {"inner": {"type": "array", "items": {"properties": {}}}}}}}});
        assert!(
            validate_custom("x", &deep)
                .unwrap_err()
                .0
                .contains("2 levels")
        );
        let list = json!({"fields": [{"name": "status", "type": "enum", "description": "", "enum_values": ["paid", "due"], "items": []}]});
        assert_eq!(
            validate_custom("x", &list).unwrap().fields[0].enum_values,
            vec!["paid", "due"]
        );
    }
}
