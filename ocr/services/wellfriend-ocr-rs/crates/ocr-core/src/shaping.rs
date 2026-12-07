//! Output shaping (architecture §9.5, §12): how a template lays out the
//! simple formats (XLSX, CSV) of an Extract result, all done in code.
//!
//! ```json
//! { "columns": [{ "key": "$document", "name": "No." },
//!               { "key": "invoice_number", "name": "Invoice" },
//!               { "key": "invoice_date" }, { "key": "total", "name": "Total" },
//!               { "key": "line_items.description", "name": "Item" }],
//!   "grain": "line_item", "date_style": "dd/mm/yyyy",
//!   "decimal": ",", "thousands": ".", "currency": "code", "metadata": true }
//! ```
//!
//! - `columns`: the columns, in order, with display names (`name`, else the
//!   key). A key is a document field, `line_items.<column>`, or one of
//!   `$document` (the document's number in the result), `$type` and
//!   `$pages`. Without `columns`, every field in order of first appearance.
//! - `grain`: `document` (the `Line items` sheet carries the document number
//!   and the item columns) or `line_item` (one row per line item, with the
//!   document columns repeated on each row). The `Summary` sheet always has
//!   one row per document.
//! - `date_style`: `iso` (default), `dd/mm/yyyy` or `mm/dd/yyyy`.
//! - `decimal` (`.` default or `,`) and `thousands` (none by default, `,`,
//!   `.`, a space or `'`) for numbers shown as text (CSV). XLSX keeps typed
//!   numbers and dates; its formats use a thousands separator when one is
//!   set, and the reader's spreadsheet shows its own separators.
//! - `currency`: `none` (default), `symbol` (`₹11,800.00`) or `code`
//!   (`11,800.00 INR`) on money fields, from the document's `currency`.
//! - `metadata`: add each field's confidence and page next to it (default
//!   off: simple formats take only the value, architecture §12.1).
//!
//! The canonical JSON never changes shape (it is the result every format is
//! drawn from); it names the shaping it was rendered with under `shaping`.
//!
//! [`Shaping::parse`] is the one validator: the API checks templates and
//! job options with it, and the worker reads stored options with it.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Most columns a shaping may list.
pub const MAX_COLUMNS: usize = 100;
/// Longest display name.
pub const MAX_NAME_CHARS: usize = 80;
/// The prefix of a line-item column key.
pub const LINE_ITEMS_PREFIX: &str = "line_items.";
/// Keys of the columns that are not fields.
pub const DOCUMENT_KEY: &str = "$document";
pub const TYPE_KEY: &str = "$type";
pub const PAGES_KEY: &str = "$pages";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grain {
    #[default]
    Document,
    LineItem,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateStyle {
    #[default]
    #[serde(rename = "iso")]
    Iso,
    #[serde(rename = "dd/mm/yyyy")]
    DayMonthYear,
    #[serde(rename = "mm/dd/yyyy")]
    MonthDayYear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrencyStyle {
    #[default]
    None,
    Symbol,
    Code,
}

/// One output column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapingColumn {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a column shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnKey<'a> {
    Document,
    Type,
    Pages,
    Field(&'a str),
    LineItem(&'a str),
}

impl ShapingColumn {
    pub fn kind(&self) -> ColumnKey<'_> {
        match self.key.as_str() {
            DOCUMENT_KEY => ColumnKey::Document,
            TYPE_KEY => ColumnKey::Type,
            PAGES_KEY => ColumnKey::Pages,
            key => match key.strip_prefix(LINE_ITEMS_PREFIX) {
                Some(column) => ColumnKey::LineItem(column),
                None => ColumnKey::Field(key),
            },
        }
    }

    /// The header: the display name, else the key (`Document`, `Type` and
    /// `Pages` for the pseudo-columns, the bare column for line items).
    pub fn header(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        match self.kind() {
            ColumnKey::Document => "Document".into(),
            ColumnKey::Type => "Type".into(),
            ColumnKey::Pages => "Pages".into(),
            ColumnKey::Field(key) | ColumnKey::LineItem(key) => key.into(),
        }
    }
}

/// A template's output shaping. `Default` is the unshaped layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shaping {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<ShapingColumn>,
    #[serde(default)]
    pub grain: Grain,
    #[serde(default)]
    pub date_style: DateStyle,
    /// `.` or `,`.
    #[serde(default = "dot")]
    pub decimal: String,
    /// Empty (none), `,`, `.`, ` ` or `'`.
    #[serde(default)]
    pub thousands: String,
    #[serde(default)]
    pub currency: CurrencyStyle,
    #[serde(default)]
    pub metadata: bool,
}

fn dot() -> String {
    ".".into()
}

impl Default for Shaping {
    fn default() -> Self {
        Shaping {
            columns: Vec::new(),
            grain: Grain::Document,
            date_style: DateStyle::Iso,
            decimal: dot(),
            thousands: String::new(),
            currency: CurrencyStyle::None,
            metadata: false,
        }
    }
}

fn snake(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

const FIELDS: [&str; 7] = [
    "columns",
    "grain",
    "date_style",
    "decimal",
    "thousands",
    "currency",
    "metadata",
];

impl Shaping {
    /// Validates a shaping object; the error is the reason, for the response.
    pub fn parse(value: &Value) -> Result<Shaping, String> {
        let object = value
            .as_object()
            .ok_or("the shaping must be a JSON object")?;
        if let Some(unknown) = object.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("unknown shaping option {unknown:?}"));
        }
        let text = |name: &str, allowed: &[&str], default: &str| -> Result<String, String> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(default.to_owned()),
                Some(Value::String(s)) if allowed.contains(&s.as_str()) => Ok(s.clone()),
                Some(_) => Err(format!(
                    "{name} must be one of {}",
                    allowed
                        .iter()
                        .map(|a| format!("{a:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        };
        let grain = match text("grain", &["document", "line_item"], "document")?.as_str() {
            "line_item" => Grain::LineItem,
            _ => Grain::Document,
        };
        let date_style =
            match text("date_style", &["iso", "dd/mm/yyyy", "mm/dd/yyyy"], "iso")?.as_str() {
                "dd/mm/yyyy" => DateStyle::DayMonthYear,
                "mm/dd/yyyy" => DateStyle::MonthDayYear,
                _ => DateStyle::Iso,
            };
        let decimal = text("decimal", &[".", ","], ".")?;
        let thousands = text("thousands", &["", ",", ".", " ", "'"], "")?;
        if thousands == decimal {
            return Err("the thousands separator must differ from the decimal separator".into());
        }
        let currency = match text("currency", &["none", "symbol", "code"], "none")?.as_str() {
            "symbol" => CurrencyStyle::Symbol,
            "code" => CurrencyStyle::Code,
            _ => CurrencyStyle::None,
        };
        let metadata = match object.get("metadata") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(on)) => *on,
            Some(_) => return Err("metadata must be true or false".into()),
        };
        let mut columns: Vec<ShapingColumn> = Vec::new();
        match object.get("columns") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) if items.len() <= MAX_COLUMNS => {
                for item in items {
                    columns.push(column(item)?);
                }
            }
            Some(_) => {
                return Err(format!(
                    "columns must be an array of at most {MAX_COLUMNS} columns"
                ));
            }
        }
        for (i, c) in columns.iter().enumerate() {
            if columns[..i].iter().any(|o| o.key == c.key) {
                return Err(format!("column {} appears twice", c.key));
            }
            if columns[..i].iter().any(|o| o.header() == c.header()) {
                return Err(format!("two columns are named {:?}", c.header()));
            }
        }
        Ok(Shaping {
            columns,
            grain,
            date_style,
            decimal,
            thousands,
            currency,
            metadata,
        })
    }

    /// The validated shaping as stored JSON (defaults written out).
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Object(Map::new()))
    }

    /// Field keys (document fields, `line_items.<column>`) that are not in
    /// `known`, the fields a schema or a list of questions gives.
    pub fn unknown_fields<'a>(&'a self, known: &[String]) -> Vec<&'a str> {
        self.columns
            .iter()
            .filter(|c| matches!(c.kind(), ColumnKey::Field(_) | ColumnKey::LineItem(_)))
            .map(|c| c.key.as_str())
            .filter(|key| !known.iter().any(|k| k == key))
            .collect()
    }
}

fn column(item: &Value) -> Result<ShapingColumn, String> {
    let object = item
        .as_object()
        .ok_or("each column is an object with a key")?;
    if let Some(unknown) = object
        .keys()
        .find(|k| !matches!(k.as_str(), "key" | "name"))
    {
        return Err(format!("unknown column option {unknown:?}"));
    }
    let key = object
        .get("key")
        .and_then(Value::as_str)
        .ok_or("each column needs a key")?;
    let valid = match key {
        DOCUMENT_KEY | TYPE_KEY | PAGES_KEY => true,
        _ => snake(key.strip_prefix(LINE_ITEMS_PREFIX).unwrap_or(key)),
    };
    if !valid {
        return Err(format!(
            "column key {key:?} is not a snake_case field, line_items.<column>, $document, $type or $pages"
        ));
    }
    let name = match object.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name))
            if !name.trim().is_empty()
                && name.trim().chars().count() <= MAX_NAME_CHARS
                && !name.chars().any(char::is_control) =>
        {
            Some(name.trim().to_owned())
        }
        Some(_) => {
            return Err(format!(
                "column name for {key} must be 1-{MAX_NAME_CHARS} characters"
            ));
        }
    };
    Ok(ShapingColumn {
        key: key.to_owned(),
        name,
    })
}

/// The field keys a custom schema defines, as shaping keys (`total`,
/// `line_items.amount`), or `None` when the schema's shape is unknown.
pub fn schema_field_keys(schema: &Value) -> Option<Vec<String>> {
    fn level(value: &Value) -> Option<Vec<(String, Option<Value>)>> {
        if let Some(props) = value.get("properties").and_then(Value::as_object) {
            return Some(
                props
                    .iter()
                    .map(|(name, p)| {
                        let items = (p.get("type").and_then(Value::as_str) == Some("array"))
                            .then(|| p.get("items").cloned())
                            .flatten();
                        (name.clone(), items)
                    })
                    .collect(),
            );
        }
        let list = value.get("fields")?.as_array()?;
        Some(
            list.iter()
                .filter_map(|p| {
                    let name = p.get("name")?.as_str()?.to_owned();
                    let items = p
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|a| serde_json::json!({ "fields": a }));
                    Some((name, items))
                })
                .collect(),
        )
    }
    let mut keys = Vec::new();
    for (name, items) in level(schema)? {
        match items {
            // The repeating table's columns are the extracted line items.
            Some(items) => keys.extend(
                level(&items)?
                    .into_iter()
                    .map(|(column, _)| format!("{LINE_ITEMS_PREFIX}{column}")),
            ),
            None => keys.push(name),
        }
    }
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_full_shaping_parses_and_round_trips() {
        let value = json!({
            "columns": [{"key": "$document", "name": "No."}, {"key": "invoice_number", "name": "Invoice"},
                        {"key": "invoice_date"}, {"key": "line_items.amount", "name": "Amount"}],
            "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "thousands": ".",
            "currency": "code", "metadata": true
        });
        let s = Shaping::parse(&value).unwrap();
        assert_eq!(s.grain, Grain::LineItem);
        assert_eq!(s.date_style, DateStyle::DayMonthYear);
        assert_eq!((s.decimal.as_str(), s.thousands.as_str()), (",", "."));
        assert_eq!(s.currency, CurrencyStyle::Code);
        assert!(s.metadata);
        assert_eq!(s.columns[0].kind(), ColumnKey::Document);
        assert_eq!(s.columns[3].kind(), ColumnKey::LineItem("amount"));
        assert_eq!(s.columns[2].header(), "invoice_date");
        assert_eq!(Shaping::parse(&s.to_value()).unwrap(), s);
        // Every option has a default.
        assert_eq!(Shaping::parse(&json!({})).unwrap(), Shaping::default());
    }

    #[test]
    fn bad_shapings_say_why() {
        for (value, reason) in [
            (json!([1]), "JSON object"),
            (json!({"colour": "red"}), "unknown shaping option"),
            (json!({"grain": "page"}), "grain must be one of"),
            (json!({"date_style": "yyyy/mm/dd"}), "date_style"),
            (json!({"decimal": ";"}), "decimal"),
            (json!({"decimal": ",", "thousands": ","}), "must differ"),
            (json!({"currency": "name"}), "currency"),
            (json!({"metadata": "yes"}), "metadata"),
            (json!({"columns": "total"}), "array"),
            (json!({"columns": [{"name": "x"}]}), "needs a key"),
            (json!({"columns": [{"key": "Total"}]}), "snake_case"),
            (json!({"columns": [{"key": "line_items."}]}), "snake_case"),
            (json!({"columns": [{"key": "$id"}]}), "snake_case"),
            (json!({"columns": [{"key": "a"}, {"key": "a"}]}), "twice"),
            (
                json!({"columns": [{"key": "a", "name": "X"}, {"key": "b", "name": "X"}]}),
                "named",
            ),
            (json!({"columns": [{"key": "a", "name": ""}]}), "characters"),
            (
                json!({"columns": [{"key": "a", "width": 3}]}),
                "unknown column",
            ),
        ] {
            let error = Shaping::parse(&value).unwrap_err();
            assert!(error.contains(reason), "{value}: {error}");
        }
        let many: Vec<Value> = (0..=MAX_COLUMNS)
            .map(|i| json!({"key": format!("f{i}")}))
            .collect();
        assert!(Shaping::parse(&json!({ "columns": many })).is_err());
    }

    #[test]
    fn column_keys_are_checked_against_the_schema() {
        let schema = json!({"properties": {"total": {"type": "money"}, "items": {"type": "array", "items": {"properties": {"amount": {"type": "money"}}}}}});
        let keys = schema_field_keys(&schema).unwrap();
        assert_eq!(keys, ["total", "line_items.amount"]);
        let list = json!({"fields": [{"name": "vendor"}, {"name": "rows", "type": "array", "items": [{"name": "qty"}]}]});
        assert_eq!(
            schema_field_keys(&list).unwrap(),
            ["vendor", "line_items.qty"]
        );
        let s = Shaping::parse(&json!({"columns": [{"key": "$type"}, {"key": "total"}, {"key": "line_items.qty"}, {"key": "vat"}]})).unwrap();
        assert_eq!(s.unknown_fields(&keys), ["line_items.qty", "vat"]);
    }
}
