use std::collections::BTreeMap;
use std::path::Path;

use crate::adapters::{self, Document, Value};
use crate::checkpoints::Checkpoints;
use crate::contracts::{
    Amount, Disposition, EvidenceBlock, Finding, InvoiceRecord, InvoiceTotals, Locator, Receipt,
    Report, ReportRecord, RunManifest, SourceRole,
};
use crate::money::{self, Decimal};

const PO_COLUMNS: &[&str] = &[
    "po_id",
    "buyer",
    "supplier",
    "po_ref",
    "active",
    "line_id",
    "sku",
    "uom",
    "currency",
    "quantity",
    "unit_price",
];
use crate::workflow::{
    MAX_RUN_EVIDENCE_BLOCKS, MAX_RUN_EVIDENCE_BYTES, retain_evidence, run_evidence_finding,
};

type Key = (String, String, String);

struct PoLine {
    sku: String,
    uom: String,
    currency: String,
    quantity: i128,
    unit_price: Decimal,
    values: Vec<Value>,
}

struct PurchaseOrder {
    key: Key,
    active: bool,
    lines: BTreeMap<String, PoLine>,
}

#[derive(Default)]
struct Authority {
    orders: BTreeMap<String, PurchaseOrder>,
    by_key: BTreeMap<Key, Vec<String>>,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Kind {
    Invoice,
    Credit,
}

struct NativeLine {
    id: String,
    sku: String,
    uom: String,
    quantity: Decimal,
    price: Decimal,
}

#[derive(Default)]
struct Invoice {
    kind: Option<Kind>,
    key: Option<Key>,
    original: Option<String>,
    currency: Option<String>,
    amount: Option<i128>,
    lines: Vec<NativeLine>,
}

fn record(receipt: &Receipt) -> ReportRecord {
    let mut record = ReportRecord::from_receipt(receipt);
    record.invoice = Some(InvoiceRecord::default());
    record
}

fn details(record: &mut ReportRecord) -> &mut InvoiceRecord {
    record
        .invoice
        .as_mut()
        .expect("invoice preset creates its own record data")
}

fn read_authority(
    path: &Path,
    receipt: &Receipt,
    record: &mut ReportRecord,
) -> (Option<Authority>, Vec<EvidenceBlock>) {
    if !adapters::is_csv(receipt) {
        record.findings.push(Finding::new(
            "authority_format",
            "The PO snapshot must be a CSV",
        ));
        return (None, Vec::new());
    }

    let (mut observation, rows) = adapters::csv_cells(path, receipt, PO_COLUMNS);
    record.findings.append(&mut observation.findings);
    let mut authority = Authority::default();
    for row in rows {
        let values: Option<Vec<_>> = row
            .iter()
            .map(|&block| observation.value(block, 0, observation.blocks[block].text.len()))
            .collect();
        if let Some(values) = values
            && insert_po(&mut authority, values)
        {
            continue;
        }
        record.findings.push(
            Finding::new(
                "invalid_po_row",
                "Invalid or conflicting row in the authority snapshot",
            )
            .at(observation.blocks[row[0]].locator.clone())
            .with(row.iter().filter_map(|&block| {
                observation
                    .value(block, 0, observation.blocks[block].text.len())
                    .map(|value| value.evidence)
            })),
        );
    }
    if record.findings.is_empty() {
        for (id, order) in &authority.orders {
            if order.active {
                authority
                    .by_key
                    .entry(order.key.clone())
                    .or_default()
                    .push(id.clone());
            }
        }
        record.disposition = Disposition::Authority;
        (Some(authority), observation.blocks)
    } else {
        (None, observation.blocks)
    }
}

fn insert_po(authority: &mut Authority, values: Vec<Value>) -> bool {
    let cells: Vec<_> = values.iter().map(|value| value.text.trim()).collect();
    let [
        id,
        buyer,
        supplier,
        po_ref,
        active,
        line_id,
        sku,
        uom,
        currency,
        quantity,
        unit_price,
    ] = cells.as_slice()
    else {
        return false;
    };
    let active = match *active {
        "true" => true,
        "false" => false,
        _ => return false,
    };
    if ![id, buyer, supplier, po_ref, line_id, sku, uom]
        .into_iter()
        .all(|id| valid_id(id))
        || money::scale(currency).is_none()
    {
        return false;
    }
    let Some(quantity) = Decimal::parse(quantity, 6)
        .and_then(|n| n.minor_units(6))
        .filter(|n| *n > 0)
    else {
        return false;
    };
    let Some(unit_price) =
        Decimal::parse(unit_price, 6).filter(|n| n.minor_units(6).is_some_and(|minor| minor >= 0))
    else {
        return false;
    };
    let key = (buyer.to_string(), supplier.to_string(), po_ref.to_string());
    let order = authority
        .orders
        .entry(id.to_string())
        .or_insert_with(|| PurchaseOrder {
            key: key.clone(),
            active,
            lines: BTreeMap::new(),
        });
    if order.key != key || order.active != active || order.lines.contains_key(*line_id) {
        return false;
    }
    order.lines.insert(
        line_id.to_string(),
        PoLine {
            sku: sku.to_string(),
            uom: uom.to_string(),
            currency: currency.to_string(),
            quantity,
            unit_price,
            values,
        },
    );
    true
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'))
}

fn required<'a>(document: &'a Document, record: &mut ReportRecord, key: &str) -> Option<&'a Value> {
    match document.fields.get(key).map(Vec::as_slice) {
        Some([value]) => {
            record.evidence.insert(key.into(), value.evidence.clone());
            Some(value)
        }
        values => {
            let code = if values.is_some() {
                "ambiguous_field"
            } else if key == "total" {
                "unresolved_total"
            } else {
                "missing_field"
            };
            let anchor = document.observations.findings.iter().find(|finding| {
                finding.code == "empty_field"
                    && finding
                        .detail
                        .eq_ignore_ascii_case(&format!("No readable value for {key}"))
            });
            let region = anchor
                .and_then(|finding| finding.region.clone())
                .or_else(|| document.observations.first_region.clone())
                .unwrap_or(Locator::Source);
            record.findings.push(
                Finding::new(code, key)
                    .at(region)
                    .with(
                        values
                            .into_iter()
                            .flatten()
                            .map(|value| value.evidence.clone()),
                    )
                    .with(
                        anchor
                            .into_iter()
                            .flat_map(|finding| finding.candidates.clone()),
                    ),
            );
            None
        }
    }
}

fn invalid(record: &mut ReportRecord, code: &str, detail: &str, value: &Value) {
    record.findings.push(
        Finding::new(code, detail)
            .at(value.evidence.locator.clone())
            .with([value.evidence.clone()]),
    );
}

fn identifier(document: &Document, record: &mut ReportRecord, label: &str) -> Option<String> {
    let value = required(document, record, label)?;
    let text = value.text.trim();
    if valid_id(text) {
        Some(text.to_owned())
    } else {
        invalid(record, "invalid_identifier", label, value);
        None
    }
}

const LABELS: &[&str] = &[
    "type",
    "number",
    "buyer",
    "supplier",
    "po",
    "line",
    "tax",
    "discount",
    "total",
    "currency",
    "original invoice",
    "date",
];

fn parse_document(document: &Document, record: &mut ReportRecord) -> Invoice {
    record
        .findings
        .extend(document.observations.findings.iter().cloned());
    if document.observations.pending {
        record.disposition = Disposition::Pending;
    }
    if document.fields.is_empty() && document.observations.pending {
        return Invoice::default();
    }
    for (label, values) in &document.fields {
        if !LABELS.contains(&label.as_str()) {
            record.findings.push(
                Finding::new("unknown_profile_field", label.to_owned())
                    .with(values.iter().map(|value| value.evidence.clone())),
            );
        }
    }
    let kind = required(document, record, "type").and_then(|value| {
        let name = value.text.trim();
        if name.eq_ignore_ascii_case("invoice") {
            details(record).document_type = Some("invoice".into());
            Some(Kind::Invoice)
        } else if name.eq_ignore_ascii_case("credit") || name.eq_ignore_ascii_case("credit note") {
            details(record).document_type = Some("credit".into());
            Some(Kind::Credit)
        } else {
            invalid(
                record,
                "unsupported_document_type",
                "Expected invoice or credit",
                value,
            );
            None
        }
    });
    let number = identifier(document, record, "number");
    details(record).document_id = number;
    let buyer = identifier(document, record, "buyer");
    let supplier = identifier(document, record, "supplier");
    let po_ref = identifier(document, record, "po");
    let original = if kind == Some(Kind::Credit) {
        identifier(document, record, "original invoice")
    } else {
        if let Some(values) = document.fields.get("original invoice") {
            invalid(
                record,
                "unexpected_original_invoice",
                "Only a credit cites an original invoice",
                &values[0],
            );
        }
        None
    };
    if document.fields.contains_key("date")
        && let Some(date) = required(document, record, "date")
        && !valid_date(date.text.trim())
    {
        invalid(
            record,
            "invalid_date",
            "Expected a valid YYYY-MM-DD date",
            date,
        );
    }
    let (currency, amount) = printed_total(document, record);
    let lines = if kind == Some(Kind::Invoice) {
        invoice_lines(document, record, currency.as_deref(), amount)
    } else {
        if kind == Some(Kind::Credit) {
            for label in ["line", "tax", "discount"] {
                if let Some(values) = document.fields.get(label) {
                    invalid(
                        record,
                        "unsupported_credit_breakdown",
                        "The v1 credit profile uses an explicit signed total",
                        &values[0],
                    );
                }
            }
            if let Some(amount) = amount
                && amount >= 0
            {
                record.findings.push(
                    Finding::new(
                        "credit_sign",
                        "A credit requires a strictly negative printed total",
                    )
                    .with(record.evidence.get("total").cloned()),
                );
            }
        }
        Vec::new()
    };
    if let (Some(currency), Some(amount)) = (&currency, amount) {
        details(record).amount = Some(Amount {
            currency: currency.clone(),
            decimal: money::format(amount, money::scale(currency).expect("validated currency")),
        });
    }
    Invoice {
        kind,
        key: buyer
            .zip(supplier)
            .zip(po_ref)
            .map(|((buyer, supplier), po)| (buyer, supplier, po)),
        original,
        currency,
        amount,
        lines,
    }
}

fn valid_date(text: &str) -> bool {
    let parts: Vec<_> = text.split('-').collect();
    let [year, month, day] = parts.as_slice() else {
        return false;
    };
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || !text.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        year.parse::<u32>(),
        month.parse::<u32>(),
        day.parse::<u32>(),
    ) else {
        return false;
    };
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => 0,
    };
    year > 0 && day > 0 && day <= last
}

fn printed_total(document: &Document, record: &mut ReportRecord) -> (Option<String>, Option<i128>) {
    let total = required(document, record, "total");
    let raw = total.map(|value| value.text.trim()).unwrap_or("");
    let embedded = raw
        .rsplit_once(char::is_whitespace)
        .and_then(|(amount, currency)| {
            (currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase()))
                .then_some((amount.trim_end(), currency))
        });
    let explicit = if document.fields.contains_key("currency") {
        required(document, record, "currency")
    } else {
        None
    };
    let currency = explicit
        .map(|value| value.text.trim())
        .or(embedded.map(|(_, code)| code));
    let Some((currency, scale)) =
        currency.and_then(|code| money::scale(code).map(|scale| (code, scale)))
    else {
        record.findings.push(
            Finding::new(
                "unresolved_currency",
                "A supported explicit currency is required",
            )
            .at(total
                .map(|value| value.evidence.locator.clone())
                .or_else(|| document.observations.first_region.clone())
                .unwrap_or(Locator::Source))
            .with(explicit.or(total).map(|value| value.evidence.clone())),
        );
        return (None, None);
    };
    if let (Some(explicit), Some((_, printed))) = (explicit, embedded)
        && printed != currency
    {
        invalid(
            record,
            "currency_conflict",
            "Currency field disagrees with printed total",
            explicit,
        );
        return (None, None);
    }
    if let Some(total) = total {
        if explicit.is_none() {
            record
                .evidence
                .insert("currency".into(), total.evidence.clone());
        }
        let amount = embedded.map_or(raw, |(amount, _)| amount);
        if let Some(minor) = Decimal::parse(amount, scale).and_then(|n| n.minor_units(scale)) {
            return (Some(currency.into()), Some(minor));
        }
        invalid(
            record,
            "unresolved_total",
            "Printed total is not a supported signed decimal",
            total,
        );
    }
    (Some(currency.into()), None)
}

fn invoice_lines(
    document: &Document,
    record: &mut ReportRecord,
    currency: Option<&str>,
    printed: Option<i128>,
) -> Vec<NativeLine> {
    let scale = currency.and_then(money::scale);
    let tax = adjustment(document, record, "tax", scale);
    let discount = adjustment(document, record, "discount", scale);
    let mut subtotal = Some(0_i128);
    let mut lines = Vec::<NativeLine>::new();
    let Some(values) = document.fields.get("line") else {
        record.findings.push(
            Finding::new(
                "missing_invoice_lines",
                "An invoice requires at least one Line field",
            )
            .at(document
                .observations
                .first_region
                .clone()
                .unwrap_or(Locator::Source)),
        );
        return lines;
    };
    for (index, value) in values.iter().enumerate() {
        let Some(line) = parse_line(&value.text) else {
            invalid(
                record,
                "invalid_invoice_line",
                "Expected LINE_ID SKU UOM QUANTITY UNIT_PRICE",
                value,
            );
            subtotal = None;
            continue;
        };
        if lines.iter().any(|old| old.id == line.id) {
            invalid(
                record,
                "repeated_invoice_line",
                "A PO line may appear only once per v1 invoice",
                value,
            );
            subtotal = None;
            continue;
        }
        record
            .evidence
            .insert(format!("line.{}", index + 1), value.evidence.clone());
        subtotal = subtotal.zip(scale).and_then(|(subtotal, scale)| {
            subtotal.checked_add(line.quantity.product_rounded(line.price, scale)?)
        });
        lines.push(line);
    }
    let calculated = subtotal
        .zip(tax)
        .zip(discount)
        .and_then(|((subtotal, tax), discount)| subtotal.checked_add(tax)?.checked_sub(discount));
    match calculated.zip(printed) {
        Some((calculated, printed)) if calculated == printed && printed >= 0 => {}
        Some(_) => record.findings.push(
            Finding::new(
                "invoice_total_mismatch",
                "Printed total must equal rounded lines + tax - discount and be nonnegative",
            )
            .with(record.evidence.get("total").cloned()),
        ),
        None => record.findings.push(Finding::new(
            "invoice_math_not_verified",
            "Missing, invalid, or overflowing operands",
        )),
    }
    lines
}

fn adjustment(
    document: &Document,
    record: &mut ReportRecord,
    key: &str,
    scale: Option<u32>,
) -> Option<i128> {
    let value = required(document, record, key)?;
    let scale = scale?;
    if value.text.trim().eq_ignore_ascii_case("none") {
        return Some(0);
    }
    let result = Decimal::parse(&value.text, scale)
        .and_then(|n| n.minor_units(scale))
        .filter(|n| *n >= 0);
    if result.is_none() {
        invalid(record, "invalid_adjustment", key, value);
    }
    result
}

fn parse_line(text: &str) -> Option<NativeLine> {
    let mut fields = text.split_ascii_whitespace();
    let (id, sku, uom) = (fields.next()?, fields.next()?, fields.next()?);
    let quantity = Decimal::parse(fields.next()?, 6)?;
    let price = Decimal::parse(fields.next()?, 6)?;
    if fields.next().is_some()
        || ![id, sku, uom].into_iter().all(valid_id)
        || quantity.minor_units(6)? <= 0
        || price.minor_units(6)? < 0
    {
        return None;
    }
    Some(NativeLine {
        id: id.into(),
        sku: sku.into(),
        uom: uom.into(),
        quantity,
        price,
    })
}

fn join(record: &mut ReportRecord, invoice: &Invoice, authority: Option<&Authority>) {
    let Some(key) = &invoice.key else { return };
    let Some(authority) = authority else {
        record.findings.push(Finding::new(
            "authority_unavailable",
            "No valid authoritative PO snapshot",
        ));
        return;
    };
    let Some(ids) = authority.by_key.get(key) else {
        record.findings.push(
            Finding::new(
                "po_not_found",
                "No active PO for the exact buyer, supplier and PO reference",
            )
            .with(record.evidence.get("po").cloned()),
        );
        return;
    };
    details(record).purchase_order_candidates = ids.clone();
    let [id] = ids.as_slice() else {
        record.findings.push(
            Finding::new(
                "ambiguous_po",
                format!("{} active purchase orders for this key", ids.len()),
            )
            .with(ids.iter().filter_map(|id| {
                authority.orders[id]
                    .lines
                    .values()
                    .next()
                    .map(|line| line.values[0].evidence.clone())
            })),
        );
        return;
    };
    let order = &authority.orders[id];
    details(record).purchase_order = Some(id.clone());
    if let Some(line) = order.lines.values().next() {
        for idx in 0..5 {
            record.evidence.insert(
                format!("po.{}", PO_COLUMNS[idx]),
                line.values[idx].evidence.clone(),
            );
        }
    }
    for line in &invoice.lines {
        let Some(approved) = order.lines.get(&line.id) else {
            record
                .findings
                .push(Finding::new("po_line_not_found", &line.id));
            continue;
        };
        if approved.sku != line.sku
            || approved.uom != line.uom
            || Some(approved.currency.as_str()) != invoice.currency.as_deref()
            || line
                .quantity
                .minor_units(6)
                .is_none_or(|q| q > approved.quantity)
            || line.price.minor_units(6) != approved.unit_price.minor_units(6)
        {
            record.findings.push(
                Finding::new(
                    "po_line_conflict",
                    format!(
                        "SKU, unit, currency, quantity or price differs for {}",
                        line.id
                    ),
                )
                .with(
                    approved
                        .values
                        .iter()
                        .skip(5)
                        .map(|value| value.evidence.clone()),
                ),
            );
        }
        for (column, value) in PO_COLUMNS.iter().zip(&approved.values).skip(5) {
            record.evidence.insert(
                format!("po.line.{}.{column}", line.id),
                value.evidence.clone(),
            );
        }
    }
}

type Identity = (Kind, String, String, String);

fn identity(record: &ReportRecord, invoice: &Invoice) -> Option<Identity> {
    let (buyer, supplier, _) = invoice.key.as_ref()?;
    Some((
        invoice.kind?,
        buyer.clone(),
        supplier.clone(),
        record.invoice.as_ref()?.document_id.clone()?,
    ))
}

fn duplicates(records: &mut [ReportRecord], invoices: &[Invoice]) {
    let mut groups = BTreeMap::<Identity, Vec<usize>>::new();
    for (index, (record, invoice)) in records.iter().zip(invoices).enumerate() {
        if let Some(key) = identity(record, invoice) {
            groups.entry(key).or_default().push(index);
        }
    }
    for group in groups.values().filter(|group| group.len() > 1) {
        let first = group[0];
        let same_bytes = group
            .iter()
            .all(|&index| records[index].source == records[first].source);
        let original = records[first].occurrence;
        let evidence = records[first].evidence.get("number").cloned();
        for &index in group.iter().skip(if same_bytes { 1 } else { 0 }) {
            let finding = if same_bytes {
                Finding::new(
                    "duplicate_delivery",
                    format!("Same document bytes as occurrence {original}"),
                )
            } else {
                Finding::new(
                    "conflicting_document_identity",
                    "Distinct inputs claim the same document identity",
                )
            };
            records[index].findings.push(finding.with(evidence.clone()));
        }
    }
}

fn resolve_credit(
    record: &mut ReportRecord,
    invoice: &Invoice,
    original: Option<&(u64, InvoiceLink)>,
) {
    match original {
        Some((occurrence, original))
            if original.po.as_deref() == record.invoice.as_ref().and_then(|data| data.purchase_order.as_deref())
                && original.currency == invoice.currency
                && invoice.amount.zip(original.amount).is_some_and(|(credit, gross)| {
                    credit.checked_neg().is_some_and(|magnitude| magnitude <= gross)
                }) =>
        {
            details(record).original_invoice = Some(*occurrence);
            if let Some(evidence) = &original.evidence {
                record.evidence.insert("matched_original_invoice".into(), evidence.clone());
            }
        }
        _ => record.findings.push(
            Finding::new("unverified_credit_reference", "Credit requires a verified original with the same PO and currency and a sufficient gross total")
                .with(record.evidence.get("original invoice").cloned()),
        ),
    }
}

struct InvoiceLink {
    po: Option<String>,
    currency: Option<String>,
    amount: Option<i128>,
    evidence: Option<crate::contracts::EvidenceRef>,
}

pub(crate) fn build(
    manifest: &RunManifest,
    revision: u64,
    sources: &[(Receipt, Option<&Path>)],
    superseded: &BTreeMap<u64, u64>,
    observations: &Checkpoints,
    mut checkpoint: impl FnMut(usize) -> crate::store::Result<()>,
) -> crate::store::Result<(Report, Vec<EvidenceBlock>)> {
    let selected_authorities = sources
        .iter()
        .filter(|(receipt, _)| {
            receipt.role == SourceRole::PurchaseOrders
                && !superseded.contains_key(&receipt.occurrence)
        })
        .count();
    let mut authority = None;
    let mut authority_occurrence = None;
    let mut records = Vec::with_capacity(sources.len());
    let mut invoices = Vec::with_capacity(sources.len());
    let mut evidence = Vec::new();
    let mut observed_bytes = 0;
    for (index, (receipt, path)) in sources.iter().enumerate() {
        checkpoint(index)?;
        let mut record = record(receipt);
        let mut invoice = Invoice::default();
        if let Some(replacement) = superseded.get(&receipt.occurrence) {
            record.disposition = Disposition::Superseded;
            record.findings.push(Finding::new(
                "superseded",
                format!("Replaced by occurrence {replacement}"),
            ));
        } else if let Some(path) = path {
            match receipt.role {
                SourceRole::PurchaseOrders if selected_authorities == 1 => {
                    let (result, blocks) = read_authority(path, receipt, &mut record);
                    if retain_evidence(&mut evidence, &mut observed_bytes, blocks) {
                        authority = result;
                        authority_occurrence = authority.as_ref().map(|_| receipt.occurrence);
                    } else {
                        record.disposition = Disposition::Excluded;
                        record.findings.clear();
                        record.findings.push(run_evidence_finding());
                    }
                }
                SourceRole::PurchaseOrders => record.findings.push(Finding::new(
                    "multiple_authorities",
                    "The run requires exactly one PO snapshot",
                )),
                SourceRole::Document
                    if receipt
                        .source
                        .as_ref()
                        .is_some_and(|source| source.format.is_container()) =>
                {
                    record.disposition = if record.findings.is_empty() {
                        Disposition::Container
                    } else {
                        Disposition::Pending
                    };
                }
                SourceRole::Document => {
                    let document = observations.document(path, receipt, manifest)?;
                    if evidence.len() + document.observations.blocks.len() > MAX_RUN_EVIDENCE_BLOCKS
                        || observed_bytes + document.observations.bytes > MAX_RUN_EVIDENCE_BYTES
                    {
                        record.disposition = Disposition::Pending;
                        record.findings.push(run_evidence_finding());
                    } else {
                        invoice = parse_document(&document, &mut record);
                        observed_bytes += document.observations.bytes;
                        evidence.extend(document.observations.blocks);
                    }
                }
            }
        }
        records.push(record);
        invoices.push(invoice);
    }
    duplicates(&mut records, &invoices);
    let mut originals = BTreeMap::new();
    for (record, invoice) in records.iter_mut().zip(&invoices) {
        join(record, invoice, authority.as_ref());
        if invoice.kind == Some(Kind::Invoice)
            && record.findings.is_empty()
            && let Some(identity) = identity(record, invoice)
        {
            record.disposition = Disposition::Accepted;
            originals.insert(
                identity,
                (
                    record.occurrence,
                    InvoiceLink {
                        po: record
                            .invoice
                            .as_ref()
                            .and_then(|data| data.purchase_order.clone()),
                        currency: invoice.currency.clone(),
                        amount: invoice.amount,
                        evidence: record.evidence.get("number").cloned(),
                    },
                ),
            );
        }
    }
    let mut credit_groups = BTreeMap::<u64, Vec<usize>>::new();
    for (index, (record, invoice)) in records.iter_mut().zip(&invoices).enumerate() {
        if invoice.kind != Some(Kind::Credit) {
            continue;
        }
        let original = invoice
            .key
            .as_ref()
            .zip(invoice.original.as_ref())
            .and_then(|((buyer, supplier, _), number)| {
                originals.get(&(
                    Kind::Invoice,
                    buyer.clone(),
                    supplier.clone(),
                    number.clone(),
                ))
            });
        resolve_credit(record, invoice, original);
        if record.findings.is_empty()
            && let Some(original) = record
                .invoice
                .as_ref()
                .and_then(|data| data.original_invoice)
        {
            credit_groups.entry(original).or_default().push(index);
        }
    }
    for group in credit_groups.values() {
        let (record, invoice) = (&records[group[0]], &invoices[group[0]]);
        let ((buyer, supplier, _), number) = invoice
            .key
            .as_ref()
            .zip(invoice.original.as_ref())
            .ok_or_else(report_invariant)?;
        let original = originals
            .get(&(
                Kind::Invoice,
                buyer.clone(),
                supplier.clone(),
                number.clone(),
            ))
            .ok_or_else(report_invariant)?;
        let total_credit = group.iter().try_fold(0_i128, |sum, index| {
            sum.checked_add(invoices[*index].amount?.checked_neg()?)
        });
        let within_original = total_credit
            .zip(original.1.amount)
            .is_some_and(|(credit, gross)| credit <= gross);
        let occurrence = record
            .invoice
            .as_ref()
            .and_then(|data| data.original_invoice)
            .ok_or_else(report_invariant)?;
        for &index in group {
            if within_original {
                records[index].disposition = Disposition::Accepted;
            } else {
                records[index].findings.push(Finding::new(
                    "credits_exceed_invoice",
                    format!("Credits exceed original invoice occurrence {occurrence}"),
                ));
            }
        }
    }
    let mut totals = BTreeMap::<String, i128>::new();
    for (record, invoice) in records.iter().zip(invoices) {
        if record.disposition == Disposition::Accepted {
            let total = totals
                .entry(invoice.currency.ok_or_else(report_invariant)?)
                .or_default();
            *total = total
                .checked_add(invoice.amount.ok_or_else(report_invariant)?)
                .ok_or_else(|| {
                    crate::RunError::Invalid("verified totals overflowed checked arithmetic".into())
                })?;
        }
    }
    let totals = totals
        .into_iter()
        .map(|(currency, amount)| {
            let scale = money::scale(&currency).expect("validated currency");
            Amount {
                currency,
                decimal: money::format(amount, scale),
            }
        })
        .collect();
    Ok((
        crate::workflow::report(
            manifest,
            revision,
            records,
            Some(InvoiceTotals {
                authority_occurrence,
                totals,
            }),
        ),
        evidence,
    ))
}

fn report_invariant() -> crate::RunError {
    crate::RunError::Invalid(
        "accepted record does not have its required evidence or authority".into(),
    )
}
