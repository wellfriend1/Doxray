//! The code checks of architecture §11.1, on fixed-point decimals: line
//! items against the subtotal, the totals equation, the running balance,
//! quantity × rate, tax ID formats and dates. Unknown tax ID formats are
//! left unchecked, never failed; a check without its inputs is skipped, never
//! failed.
//!
//! Tax IDs (architecture §8.5), each by its own format and check digit:
//! GSTIN (India, mod-36), EU VAT (per-country shapes), EIN (US, assigned
//! prefixes), UK VAT (mod-97 / 9755), Australian ABN (mod-89), Canadian BN
//! (Luhn, with or without its program account), Brazilian CNPJ and CPF
//! (mod-11), Mexican RFC (mod-11 homoclave), Saudi VAT (15 digits, 3…3),
//! UAE TRN (15 digits, 100…), Indonesian NPWP (Luhn on the first 9 of 15
//! digits, or the 16-digit form) and Japanese invoice registration (`T` + a
//! 13-digit corporate number, mod-9). A printed number can fit several
//! shapes (9 digits: EIN or BN; 11: ABN or CPF; 15: Saudi, UAE or NPWP); it
//! passes when any shape it fits checks out, fails when every one fails, and
//! is unchecked when it fits none.

use super::decimal::{Decimal, NumberFormat};

/// One check's outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    pub passed: bool,
    pub detail: Option<String>,
    /// Field names involved (`line_items[3].amount` for an item cell).
    pub fields: Vec<String>,
    /// Whether a repair call may fix it (format and arithmetic checks).
    pub repairable: bool,
}

/// The values the checks read: field name → printed value, and the line items.
pub struct CheckInput<'a> {
    pub doc_type: &'a str,
    pub fields: &'a dyn Fn(&str) -> Option<String>,
    pub items: &'a [Vec<(String, Option<String>)>],
    pub format: NumberFormat,
    /// The text a value was read from, verbatim, by field path (`total`,
    /// `line_items[2].amount`), when known: it carries the currency mark the
    /// normalized value drops.
    pub printed: &'a dyn Fn(&str) -> Option<String>,
}

/// The currency a printed amount names: an ISO 4217 code written next to
/// it (`EUR 12.00`, `12.00 usd`) or a currency sign. Signs shared by
/// several currencies resolve to the document's currency when it uses that
/// sign (`$` on a CAD invoice is CAD), else to the most common one.
pub fn currency_in(text: &str, doc_currency: Option<&str>) -> Option<String> {
    for word in text.split(|c: char| !c.is_ascii_alphabetic()) {
        if word.len() == 3 && ISO_CURRENCIES.contains(&word.to_ascii_uppercase().as_str()) {
            return Some(word.to_ascii_uppercase());
        }
    }
    let doc = doc_currency.map(str::to_ascii_uppercase);
    for (sign, family) in SIGNS {
        if text.contains(sign) {
            if let Some(d) = &doc
                && family.contains(&d.as_str())
            {
                return Some(d.clone());
            }
            return Some(family[0].to_owned());
        }
    }
    None
}

/// Currency signs and the currencies that use them (most common first).
/// Multi-character signs come before the single characters they contain.
const SIGNS: [(&str, &[&str]); 16] = [
    ("R$", &["BRL"]),
    ("CHF", &["CHF"]),
    ("zł", &["PLN"]),
    ("Kč", &["CZK"]),
    ("€", &["EUR"]),
    ("£", &["GBP", "EGP"]),
    ("¥", &["JPY", "CNY"]),
    ("₹", &["INR"]),
    ("₩", &["KRW"]),
    ("₽", &["RUB"]),
    ("₺", &["TRY"]),
    ("₫", &["VND"]),
    ("฿", &["THB"]),
    ("₪", &["ILS"]),
    ("₱", &["PHP"]),
    ("$", &["USD", "CAD", "AUD", "NZD", "SGD", "HKD", "MXN"]),
];

/// ISO 4217 codes recognized next to an amount.
const ISO_CURRENCIES: [&str; 40] = [
    "USD", "EUR", "GBP", "JPY", "CNY", "INR", "CAD", "AUD", "NZD", "CHF", "SEK", "NOK", "DKK",
    "PLN", "CZK", "HUF", "RON", "BGN", "TRY", "RUB", "UAH", "BRL", "MXN", "ARS", "CLP", "COP",
    "ZAR", "EGP", "AED", "SAR", "ILS", "KRW", "SGD", "HKD", "TWD", "THB", "VND", "IDR", "MYR",
    "PHP",
];

/// The base name of a check (`items_sum_to_subtotal:EUR` → `items_sum_to_subtotal`).
pub fn base_name(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

fn num(input: &CheckInput<'_>, v: Option<String>) -> Option<Decimal> {
    v.and_then(|s| Decimal::parse_with(&s, input.format).or_else(|| Decimal::parse(&s)))
}

fn item(row: &[(String, Option<String>)], name: &str) -> Option<String> {
    row.iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.clone())
        .filter(|v| !v.trim().is_empty())
}

fn first_item_col<'a>(
    rows: &[Vec<(String, Option<String>)>],
    names: &[&'a str],
) -> Option<&'a str> {
    names
        .iter()
        .copied()
        .find(|n| rows.iter().any(|r| item(r, n).is_some()))
}

/// Runs every check that applies to the document type.
pub fn run(input: &CheckInput<'_>) -> Vec<Check> {
    let mut out = Vec::new();
    let f = |n: &str| (input.fields)(n).filter(|v| !v.trim().is_empty());
    let dt = input.doc_type;
    let money_doc = matches!(dt, "invoice" | "receipt" | "purchase_order");
    let amount_col = first_item_col(input.items, &["amount", "price", "total"]);
    // Money is checked per currency, in fixed point, and never summed
    // across currencies.
    let doc_ccy = f("currency").map(|c| c.trim().to_ascii_uppercase());
    let ccy_of_field = |name: &str| -> Option<String> {
        (input.printed)(name)
            .and_then(|p| currency_in(&p, doc_ccy.as_deref()))
            .or_else(|| f(name).and_then(|v| currency_in(&v, doc_ccy.as_deref())))
            .or_else(|| doc_ccy.clone())
    };
    let ccy_of_row = |i: usize, col: &str| -> Option<String> {
        item(&input.items[i], "currency")
            .map(|c| c.trim().to_ascii_uppercase())
            .or_else(|| {
                (input.printed)(&format!("line_items[{i}].{col}"))
                    .and_then(|p| currency_in(&p, doc_ccy.as_deref()))
            })
            .or_else(|| {
                item(&input.items[i], col).and_then(|v| currency_in(&v, doc_ccy.as_deref()))
            })
            .or_else(|| doc_ccy.clone())
    };
    // Line items sum to the subtotal (±1 %), per currency.
    if money_doc && let Some(col) = amount_col {
        let row_ccy: Vec<Option<String>> =
            (0..input.items.len()).map(|i| ccy_of_row(i, col)).collect();
        let mut currencies: Vec<String> = row_ccy.iter().flatten().cloned().collect();
        currencies.sort();
        currencies.dedup();
        let mixed = currencies.len() > 1;
        // (check name suffix, rows, target field name)
        let mut groups: Vec<(Option<String>, Vec<usize>, Option<String>)> = Vec::new();
        let doc_target = if f("subtotal").is_some() {
            Some("subtotal")
        } else if f("tax_total").is_none() {
            Some("total")
        } else {
            None
        };
        if mixed {
            for c in &currencies {
                let rows: Vec<usize> = (0..input.items.len())
                    .filter(|&i| row_ccy[i].as_deref() == Some(c.as_str()))
                    .collect();
                let lower = c.to_ascii_lowercase();
                let target = [format!("subtotal_{lower}"), format!("total_{lower}")]
                    .into_iter()
                    .find(|n| f(n).is_some())
                    .or_else(|| {
                        doc_target
                            .filter(|t| ccy_of_field(t).as_deref() == Some(c.as_str()))
                            .map(String::from)
                    });
                groups.push((Some(c.clone()), rows, target));
            }
        } else {
            let target = doc_target
                .filter(|t| {
                    // A total in another currency than the rows is not their sum.
                    match (ccy_of_field(t), currencies.first()) {
                        (Some(tc), Some(rc)) => &tc == rc,
                        _ => true,
                    }
                })
                .map(String::from);
            groups.push((None, (0..input.items.len()).collect(), target));
        }
        for (ccy, rows, target_name) in groups {
            let Some(tn) = target_name else { continue };
            let Some(target) = num(input, f(&tn)) else {
                continue;
            };
            let amounts: Vec<Option<Decimal>> = rows
                .iter()
                .map(|&i| num(input, item(&input.items[i], col)))
                .collect();
            if amounts.iter().all(Option::is_some) && !amounts.is_empty() {
                let sum = amounts
                    .iter()
                    .flatten()
                    .fold(Decimal::ZERO, |a, b| a.add(b));
                let passed = sum.within_percent(&target, 100);
                let in_ccy = ccy.as_ref().map(|c| format!(" {c}")).unwrap_or_default();
                out.push(Check {
                    name: match &ccy {
                        Some(c) => format!("items_sum_to_subtotal:{c}"),
                        None => "items_sum_to_subtotal".into(),
                    },
                    passed,
                    detail: (!passed).then(|| {
                        format!(
                            "Line items{in_ccy} sum to {sum} but {} reads {target}.",
                            tn.replace('_', " ")
                        )
                    }),
                    fields: std::iter::once(tn.clone())
                        .chain(rows.iter().map(|i| format!("line_items[{i}].{col}")))
                        .collect(),
                    repairable: true,
                });
            }
        }
    }
    // Subtotal + taxes − discounts = total (±1 minor unit per tax line), for
    // the document's amounts and for every `subtotal_<ccy>` / `total_<ccy>`
    // set; amounts in different currencies are never combined.
    if matches!(dt, "invoice" | "receipt") {
        let mut sets: Vec<(Option<String>, [String; 4])> = vec![(
            None,
            ["subtotal", "tax_total", "discount_total", "total"].map(String::from),
        )];
        for c in ISO_CURRENCIES {
            let l = c.to_ascii_lowercase();
            if f(&format!("subtotal_{l}")).is_some() && f(&format!("total_{l}")).is_some() {
                sets.push((
                    Some(c.to_owned()),
                    [
                        format!("subtotal_{l}"),
                        format!("tax_total_{l}"),
                        format!("discount_total_{l}"),
                        format!("total_{l}"),
                    ],
                ));
            }
        }
        for (ccy, [sn, tn, dn, totn]) in sets {
            let (Some(sub), Some(total)) = (num(input, f(&sn)), num(input, f(&totn))) else {
                continue;
            };
            let mut seen: Vec<String> = [&sn, &tn, &dn, &totn]
                .iter()
                .filter(|n| f(n).is_some())
                .filter_map(|n| ccy_of_field(n))
                .collect();
            seen.sort();
            seen.dedup();
            if seen.len() > 1 {
                continue;
            }
            let tax = num(input, f(&tn)).unwrap_or(Decimal::ZERO);
            let disc = num(input, f(&dn)).unwrap_or(Decimal::ZERO).abs();
            let expect = sub.add(&tax).sub(&disc);
            let scale = sub.scale.max(total.scale).max(2);
            let tax_lines = 1 + f(&tn).is_some() as i128;
            let tol = Decimal::new(tax_lines, scale);
            let passed = expect.within(&total, &tol);
            let in_ccy = ccy.as_ref().map(|c| format!(" ({c})")).unwrap_or_default();
            out.push(Check {
                name: match &ccy {
                    Some(c) => format!("totals_add_up:{c}"),
                    None => "totals_add_up".into(),
                },
                passed,
                detail: (!passed).then(|| {
                    format!(
                        "Subtotal plus tax minus discount{in_ccy} is {expect} but the total reads {total}."
                    )
                }),
                fields: [sn, tn, dn, totn]
                    .into_iter()
                    .filter(|n| f(n).is_some())
                    .collect(),
                repairable: true,
            });
        }
    }
    // Running balance: previous + credit − debit = balance, every row.
    if dt == "bank_statement" {
        let mut prev = num(input, f("opening_balance"));
        let mut broken: Vec<usize> = Vec::new();
        for (i, r) in input.items.iter().enumerate() {
            let bal = num(input, item(r, "balance"));
            if let (Some(p), Some(b)) = (prev, bal) {
                let credit = num(input, item(r, "credit")).unwrap_or(Decimal::ZERO).abs();
                let debit = num(input, item(r, "debit")).unwrap_or(Decimal::ZERO).abs();
                let expect = p.add(&credit).sub(&debit);
                if !expect.within(&b, &Decimal::minor_unit(b.scale.max(2))) {
                    broken.push(i);
                }
            }
            prev = bal.or(prev);
        }
        if let (Some(last), Some(close)) = (prev, num(input, f("closing_balance")))
            && !last.within(&close, &Decimal::minor_unit(close.scale.max(2)))
        {
            broken.push(usize::MAX);
        }
        if !input.items.is_empty() {
            let passed = broken.is_empty();
            out.push(Check {
                name: "running_balance".into(),
                passed,
                detail: (!passed)
                    .then(|| format!("The balance chain breaks at {} row(s).", broken.len())),
                fields: broken
                    .iter()
                    .flat_map(|&i| {
                        if i == usize::MAX {
                            vec!["closing_balance".to_owned()]
                        } else {
                            vec![
                                format!("line_items[{i}].balance"),
                                format!("line_items[{i}].debit"),
                                format!("line_items[{i}].credit"),
                            ]
                        }
                    })
                    .collect(),
                repairable: true,
            });
        }
    }
    // Quantity × rate = amount, per row (±1 minor unit, ±0.5 % with a discount column).
    if money_doc {
        let qty_col = first_item_col(input.items, &["quantity", "qty"]);
        let rate_col = first_item_col(input.items, &["rate", "unit_price", "price"]);
        let amt_col = first_item_col(input.items, &["amount", "total"]);
        if let (Some(q), Some(r), Some(a)) = (qty_col, rate_col, amt_col)
            && r != a
        {
            let has_discount = input
                .items
                .iter()
                .any(|row| item(row, "discount").is_some());
            for (i, row) in input.items.iter().enumerate() {
                let (Some(qv), Some(rv), Some(av)) = (
                    num(input, item(row, q)),
                    num(input, item(row, r)),
                    num(input, item(row, a)),
                ) else {
                    continue;
                };
                let product = qv.mul(&rv);
                let passed = if has_discount {
                    product.within_percent(&av, 50) || av.cmp_value(&product).is_le()
                } else {
                    product.within(&av, &Decimal::minor_unit(av.scale.max(2)))
                };
                if !passed {
                    out.push(Check {
                        name: "quantity_times_rate".into(),
                        passed: false,
                        detail: Some(format!(
                            "Row {}: {qv} × {rv} is {product} but the amount reads {av}.",
                            i + 1
                        )),
                        fields: vec![
                            format!("line_items[{i}].{q}"),
                            format!("line_items[{i}].{r}"),
                            format!("line_items[{i}].{a}"),
                        ],
                        repairable: true,
                    });
                }
            }
            if !out.iter().any(|c| c.name == "quantity_times_rate") && !input.items.is_empty() {
                out.push(Check {
                    name: "quantity_times_rate".into(),
                    passed: true,
                    detail: None,
                    fields: vec![],
                    repairable: true,
                });
            }
        }
    }
    // Tax IDs.
    for name in [
        "vendor_tax_id",
        "buyer_tax_id",
        "tax_id",
        "gstin",
        "vat_number",
        "ein",
        "abn",
        "business_number",
        "cnpj",
        "cpf",
        "rfc",
        "trn",
        "npwp",
        "invoice_registration_number",
    ] {
        if let Some(v) = f(name) {
            match tax_id_valid(&v) {
                Some(true) | None => out.push(Check {
                    name: format!("tax_id_format:{name}"),
                    passed: true,
                    detail: None,
                    fields: vec![name.into()],
                    repairable: true,
                }),
                Some(false) => out.push(Check {
                    name: format!("tax_id_format:{name}"),
                    passed: false,
                    detail: Some(format!(
                        "{} does not match its tax ID format or check digit.",
                        name.replace('_', " ")
                    )),
                    fields: vec![name.into()],
                    repairable: true,
                }),
            }
        }
    }
    // Dates.
    let date_fields = [
        "invoice_date",
        "due_date",
        "date",
        "order_date",
        "delivery_date",
        "period_start",
        "period_end",
        "document_date",
    ];
    let mut bad_dates = Vec::new();
    for n in date_fields {
        if let Some(v) = f(n)
            && parse_iso_date(&v).is_none()
        {
            bad_dates.push(n.to_owned());
        }
    }
    let order = |a: &str, b: &str, bad: &mut Vec<String>| {
        if let (Some(x), Some(y)) = (
            f(a).and_then(|v| parse_iso_date(&v)),
            f(b).and_then(|v| parse_iso_date(&v)),
        ) && x > y
        {
            bad.push(format!("{a}>{b}"));
        }
    };
    order("invoice_date", "due_date", &mut bad_dates);
    order("period_start", "period_end", &mut bad_dates);
    order("order_date", "delivery_date", &mut bad_dates);
    if date_fields.iter().any(|n| f(n).is_some()) {
        out.push(Check {
            name: "dates_valid".into(),
            passed: bad_dates.is_empty(),
            detail: (!bad_dates.is_empty())
                .then(|| format!("Invalid or out-of-order dates: {}.", bad_dates.join(", "))),
            fields: bad_dates
                .iter()
                .flat_map(|b| b.split('>').map(str::to_owned).collect::<Vec<_>>())
                .collect(),
            repairable: false,
        });
    }
    out
}

/// `YYYY-MM-DD` with a real calendar day, as (y, m, d).
pub fn parse_iso_date(s: &str) -> Option<(i32, u32, u32)> {
    let s = s.trim();
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return None;
    }
    let (y, m, d): (i32, u32, u32) = (
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=days).contains(&d).then_some((y, m, d))
}

const B36: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// The GSTIN check character for the first 14 characters.
pub fn gstin_check_char(first14: &str) -> Option<char> {
    let mut sum = 0u32;
    for (i, c) in first14.chars().enumerate() {
        let v = B36.iter().position(|&b| b as char == c)? as u32;
        let p = v * if i % 2 == 0 { 1 } else { 2 };
        sum += p / 36 + p % 36;
    }
    Some(B36[((36 - sum % 36) % 36) as usize] as char)
}

/// An Indian GSTIN: 2-digit state, 10-character PAN, entity, `Z`, check.
pub fn gstin_valid(s: &str) -> bool {
    let b = s.as_bytes();
    s.len() == 15
        && b[..2].iter().all(u8::is_ascii_digit)
        && b[2..7].iter().all(u8::is_ascii_uppercase)
        && b[7..11].iter().all(u8::is_ascii_digit)
        && b[11].is_ascii_uppercase()
        && (b[12].is_ascii_digit() || b[12].is_ascii_uppercase())
        && b[13] == b'Z'
        && gstin_check_char(&s[..14]) == Some(b[14] as char)
}

/// A US EIN: `NN-NNNNNNN` with a prefix the IRS assigns.
pub fn ein_valid(s: &str) -> bool {
    let digits: String = s.chars().filter(|c| *c != '-').collect();
    let shape = s.len() == 10 && s.as_bytes()[2] == b'-' || s.len() == 9;
    const INVALID: [&str; 17] = [
        "00", "07", "08", "09", "17", "18", "19", "28", "29", "49", "69", "70", "78", "79", "89",
        "96", "97",
    ];
    shape
        && digits.len() == 9
        && digits.chars().all(|c| c.is_ascii_digit())
        && !INVALID.contains(&&digits[..2])
}

/// EU VAT number shapes per country (`D` digit, `A` letter, `X` letter or
/// digit); `None` for an unknown prefix.
pub fn eu_vat_valid(s: &str) -> Option<bool> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '-')
        .collect::<String>()
        .to_uppercase();
    if s.len() < 4 {
        return None;
    }
    let (cc, rest) = s.split_at(2);
    let patterns: &[&str] = match cc {
        "AT" => &["ADDDDDDDD"],
        "BE" => &["DDDDDDDDDD"],
        "BG" => &["DDDDDDDDD", "DDDDDDDDDD"],
        "CY" => &["DDDDDDDDA"],
        "CZ" => &["DDDDDDDD", "DDDDDDDDD", "DDDDDDDDDD"],
        "DE" => &["DDDDDDDDD"],
        "DK" => &["DDDDDDDD"],
        "EE" => &["DDDDDDDDD"],
        "EL" | "GR" => &["DDDDDDDDD"],
        "ES" => &["XDDDDDDDX"],
        "FI" => &["DDDDDDDD"],
        "FR" => &["XXDDDDDDDDD"],
        "HR" => &["DDDDDDDDDDD"],
        "HU" => &["DDDDDDDD"],
        "IE" => &["DXDDDDDA", "DDDDDDDAA", "DDDDDDDA"],
        "IT" => &["DDDDDDDDDDD"],
        "LT" => &["DDDDDDDDD", "DDDDDDDDDDDD"],
        "LU" => &["DDDDDDDD"],
        "LV" => &["DDDDDDDDDDD"],
        "MT" => &["DDDDDDDD"],
        "NL" => &["DDDDDDDDDADD"],
        "PL" => &["DDDDDDDDDD"],
        "PT" => &["DDDDDDDDD"],
        "RO" => &[
            "DD",
            "DDD",
            "DDDD",
            "DDDDD",
            "DDDDDD",
            "DDDDDDD",
            "DDDDDDDD",
            "DDDDDDDDD",
            "DDDDDDDDDD",
        ],
        "SE" => &["DDDDDDDDDDDD"],
        "SI" => &["DDDDDDDD"],
        "SK" => &["DDDDDDDDDD"],
        "XI" => &["DDDDDDDDD", "DDDDDDDDDDDD"],
        _ => return None,
    };
    let fits = |p: &str| {
        p.len() == rest.len()
            && p.chars().zip(rest.chars()).all(|(k, c)| match k {
                'D' => c.is_ascii_digit(),
                'A' => c.is_ascii_uppercase(),
                _ => c.is_ascii_alphanumeric(),
            })
    };
    Some(patterns.iter().any(|p| fits(p)))
}

/// The Luhn (mod-10) check over a string of ASCII digits.
pub fn luhn_valid(digits: &str) -> bool {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 1 {
                let twice = d * 2;
                if twice > 9 { twice - 9 } else { twice }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn digit_values(s: &str) -> Option<Vec<u32>> {
    s.bytes()
        .map(|b| b.is_ascii_digit().then(|| u32::from(b - b'0')))
        .collect()
}

/// A UK VAT number after `GB`: 9 digits (or 12, a branch suffix) whose
/// weighted sum with the last two digits is 0 mod 97 (or, for numbers issued
/// since 2010, 55 mod 97), or `GD`/`HA` with 3 digits (government
/// departments 000–499, health authorities 500–999).
pub fn uk_vat_valid(rest: &str) -> bool {
    if let Some(n) = rest.strip_prefix("GD") {
        return n.len() == 3 && n.parse::<u32>().is_ok_and(|n| n < 500);
    }
    if let Some(n) = rest.strip_prefix("HA") {
        return n.len() == 3 && n.parse::<u32>().is_ok_and(|n| n >= 500);
    }
    let Some(d) = digit_values(rest).filter(|d| d.len() == 9 || d.len() == 12) else {
        return false;
    };
    let weighted: u32 = d[..7]
        .iter()
        .zip([8, 7, 6, 5, 4, 3, 2])
        .map(|(a, w)| a * w)
        .sum();
    let total = weighted + d[7] * 10 + d[8];
    total.is_multiple_of(97) || (total + 55).is_multiple_of(97)
}

/// An Australian ABN: 11 digits; subtract 1 from the first, weight
/// 10, 1, 3, …, 19, and the sum is 0 mod 89.
pub fn abn_valid(digits: &str) -> bool {
    let Some(mut d) = digit_values(digits).filter(|d| d.len() == 11 && d[0] > 0) else {
        return false;
    };
    d[0] -= 1;
    let sum: u32 = d
        .iter()
        .zip([10, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19])
        .map(|(a, w)| a * w)
        .sum();
    sum.is_multiple_of(89)
}

/// A Brazilian CNPJ: 14 digits with two mod-11 check digits.
pub fn cnpj_valid(digits: &str) -> bool {
    let Some(d) = digit_values(digits).filter(|d| d.len() == 14) else {
        return false;
    };
    if d.iter().all(|x| *x == d[0]) {
        return false;
    }
    let check = |len: usize, weights: &[u32]| {
        let r = d[..len]
            .iter()
            .zip(weights)
            .map(|(a, w)| a * w)
            .sum::<u32>()
            % 11;
        if r < 2 { 0 } else { 11 - r }
    };
    const W1: [u32; 12] = [5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2];
    const W2: [u32; 13] = [6, 5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2];
    check(12, &W1) == d[12] && check(13, &W2) == d[13]
}

/// A Brazilian CPF: 11 digits with two mod-11 check digits.
pub fn cpf_valid(digits: &str) -> bool {
    let Some(d) = digit_values(digits).filter(|d| d.len() == 11) else {
        return false;
    };
    if d.iter().all(|x| *x == d[0]) {
        return false;
    }
    let check = |len: usize| {
        let sum: u32 = d[..len]
            .iter()
            .zip((2..=len as u32 + 1).rev())
            .map(|(a, w)| a * w)
            .sum();
        (sum * 10) % 11 % 10
    };
    check(9) == d[9] && check(10) == d[10]
}

const RFC_TABLE: &str = "0123456789ABCDEFGHIJKLMN&OPQRSTUVWXYZ Ñ";

/// A Mexican RFC's shape: 3 (company) or 4 (person) letters, a YYMMDD date
/// and a 3-character homoclave.
fn rfc_shape(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let letters = match chars.len() {
        12 => 3,
        13 => 4,
        _ => return false,
    };
    let date: String = chars[letters..letters + 6].iter().collect();
    chars[..letters]
        .iter()
        .all(|c| c.is_ascii_uppercase() || *c == '&' || *c == 'Ñ')
        && date.bytes().all(|b| b.is_ascii_digit())
        && (1..=12).contains(&date[2..4].parse::<u32>().unwrap_or(0))
        && (1..=31).contains(&date[4..6].parse::<u32>().unwrap_or(0))
        && chars[letters + 6..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric())
}

/// A Mexican RFC: the shape, and the homoclave's last character as the
/// mod-11 check of the rest (a company's 12 characters are read with a
/// leading space).
pub fn rfc_valid(s: &str) -> bool {
    if !rfc_shape(s) {
        return false;
    }
    let mut chars: Vec<char> = s.chars().collect();
    if chars.len() == 12 {
        chars.insert(0, ' ');
    }
    let mut sum = 0u32;
    for (i, c) in chars[..12].iter().enumerate() {
        let Some(value) = RFC_TABLE.chars().position(|t| t == *c) else {
            return false;
        };
        sum += value as u32 * (13 - i as u32);
    }
    let expected = match 11 - sum % 11 {
        11 => '0',
        10 => 'A',
        d => char::from_digit(d, 10).unwrap_or('?'),
    };
    chars[12] == expected
}

/// A Japanese corporate number (13 digits, the invoice registration number
/// after its `T`): the first digit is 9 − (the other twelve weighted 1, 2, …
/// from the right) mod 9.
pub fn jp_corporate_number_valid(digits: &str) -> bool {
    let Some(d) = digit_values(digits).filter(|d| d.len() == 13) else {
        return false;
    };
    let sum: u32 = d[1..]
        .iter()
        .rev()
        .enumerate()
        .map(|(i, x)| x * if i % 2 == 0 { 1 } else { 2 })
        .sum();
    d[0] == 9 - sum % 9
}

/// Checks a tax ID by the formats it fits (module documentation). `None` =
/// it fits no known format (left unchecked).
pub fn tax_id_valid(raw: &str) -> Option<bool> {
    let trimmed = raw.trim().to_uppercase();
    // The separators these numbers are printed with.
    let s: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '.' | '-' | '/'))
        .collect();
    if s.len() < 3
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '&' || c == 'Ñ')
    {
        return None;
    }
    let all_digits = s.bytes().all(|b| b.is_ascii_digit());
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let mut fits: Vec<bool> = Vec::new();
    if let Some(rest) = s.strip_prefix("GB") {
        fits.push(uk_vat_valid(rest));
    }
    if let Some(rest) = s.strip_prefix('T')
        && rest.len() == 13
        && is_digits(rest)
    {
        fits.push(jp_corporate_number_valid(rest));
    }
    if s.len() == 15 && s.is_ascii() {
        let (bn, program, account) = (&s[..9], &s[9..11], &s[11..]);
        if is_digits(bn) && program.bytes().all(|b| b.is_ascii_uppercase()) && is_digits(account) {
            fits.push(luhn_valid(bn));
        } else if !all_digits && s.as_bytes()[..2].iter().all(u8::is_ascii_digit) {
            fits.push(gstin_valid(&s));
        }
    }
    if rfc_shape(&s) {
        fits.push(rfc_valid(&s));
    }
    if s.len() > 4
        && s.is_ascii()
        && s.as_bytes()[..2].iter().all(u8::is_ascii_uppercase)
        && !s.starts_with("GB")
        && let Some(valid) = eu_vat_valid(&s)
    {
        fits.push(valid);
    }
    if all_digits {
        match s.len() {
            // EIN (printed NN-NNNNNNN) or Canadian BN.
            9 => {
                fits.push(ein_valid(&s));
                if trimmed.as_bytes().get(2) != Some(&b'-') {
                    fits.push(luhn_valid(&s));
                }
            }
            11 => {
                fits.push(abn_valid(&s));
                fits.push(cpf_valid(&s));
            }
            14 => fits.push(cnpj_valid(&s)),
            15 => {
                // Saudi VAT and UAE TRN carry no public check digit: shape only.
                fits.push(s.starts_with('3') && s.ends_with('3'));
                fits.push(s.starts_with("100"));
                fits.push(luhn_valid(&s[..9]));
            }
            // The 16-digit NPWP (a national ID number) has no check digit.
            16 => fits.push(true),
            _ => {}
        }
    }
    if fits.is_empty() {
        None
    } else {
        Some(fits.into_iter().any(|valid| valid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tax_ids_by_format() {
        let base = "27AAPFU0939F1Z";
        let check = gstin_check_char(base).unwrap();
        let good = format!("{base}{check}");
        assert!(gstin_valid(&good));
        let wrong = if check == 'A' { 'B' } else { 'A' };
        assert!(
            !gstin_valid(&format!("{base}{wrong}")),
            "a wrong check digit fails"
        );
        assert_eq!(tax_id_valid(&good), Some(true));
        assert_eq!(tax_id_valid("12-3456789"), Some(true));
        assert_eq!(tax_id_valid("07-3456789"), Some(false));
        assert_eq!(tax_id_valid("DE123456789"), Some(true));
        assert_eq!(tax_id_valid("DE12345678"), Some(false));
        assert_eq!(tax_id_valid("FR XX 123456789"), Some(true));
        assert_eq!(
            tax_id_valid("ZZ-UNKNOWN-7"),
            None,
            "unknown formats are unchecked"
        );
    }

    #[test]
    fn every_listed_countrys_tax_id_has_its_own_format_and_check_digit() {
        // Published example numbers, valid as printed (with their separators).
        for valid in [
            "GB 980 7806 84",       // UK VAT, mod 97
            "GB123456782",          // UK VAT, mod 97 − 55
            "GB980780684001",       // UK VAT with a branch
            "GBGD001",              // UK government department
            "51 824 753 556",       // Australian ABN
            "123456782",            // Canadian BN (Luhn)
            "123456782RT0001",      // Canadian BN with its program account
            "11.222.333/0001-81",   // Brazilian CNPJ
            "529.982.247-25",       // Brazilian CPF
            "GODE561231GR8",        // Mexican RFC, a person
            "EKU9003173C9",         // Mexican RFC, a company
            "310175397400003",      // Saudi VAT
            "100123456700003",      // UAE TRN
            "01.312.166.0-091.000", // Indonesian NPWP
            "3201234567890001",     // Indonesian 16-digit NPWP
            "T7000012050002",       // Japanese invoice registration
            "T5835678256246",
        ] {
            assert_eq!(tax_id_valid(valid), Some(true), "{valid}");
        }
        // One wrong check digit fails each of them.
        for invalid in [
            "GB980780685",
            "GBGD600",
            "51 824 753 557",
            "123456783RT0001",
            "11.222.333/0001-82",
            "529.982.247-26",
            "111.111.111-11",
            "GODE561231GR9",
            "01.312.166.1-091.000",
            "T7000012050003",
            "12345678901",
        ] {
            assert_eq!(tax_id_valid(invalid), Some(false), "{invalid}");
        }
        // Formats it cannot place stay unchecked, never failed.
        // (An RFC with month 13 is no RFC at all.)
        for unknown in [
            "12345",
            "ABC",
            "1234567890123456789",
            "QQ 123",
            "GODE561331GR8",
        ] {
            assert_eq!(tax_id_valid(unknown), None, "{unknown}");
        }
        // Each rule alone.
        assert!(luhn_valid("79927398713") && !luhn_valid("79927398710"));
        assert!(abn_valid("53004085616") && !abn_valid("53004085617"));
        assert!(cnpj_valid("11222333000181") && !cnpj_valid("00000000000000"));
        assert!(cpf_valid("52998224725") && !cpf_valid("52998224724"));
        assert!(jp_corporate_number_valid("7000012050002"));
        assert!(uk_vat_valid("HA500") && !uk_vat_valid("HA499"));
        assert!(rfc_valid("EKU9003173C9") && !rfc_valid("EKU9003173C8"));
    }

    #[test]
    fn multi_currency_invoices_are_checked_per_currency() {
        // Two EUR rows and one USD row, with a total per currency.
        let items = vec![
            vec![("amount", "100.00"), ("currency", "EUR")],
            vec![("amount", "50.50"), ("currency", "EUR")],
            vec![("amount", "70.00"), ("currency", "USD")],
        ];
        let ok = run_with(
            "invoice",
            &[("total_eur", "150.50"), ("total_usd", "70.00")],
            items.clone(),
        );
        let sums: Vec<&Check> = ok
            .iter()
            .filter(|c| base_name(&c.name) == "items_sum_to_subtotal")
            .collect();
        assert_eq!(sums.len(), 2, "{ok:?}");
        assert!(sums.iter().all(|c| c.passed), "{sums:?}");
        assert!(sums.iter().any(|c| c.name == "items_sum_to_subtotal:EUR"));
        // The grand sum across currencies (220.50) is never compared: a
        // document total in EUR only checks the EUR rows.
        let doc_total = run_with(
            "invoice",
            &[("currency", "EUR"), ("total", "150.50")],
            items.clone(),
        );
        let eur = doc_total
            .iter()
            .find(|c| c.name == "items_sum_to_subtotal:EUR")
            .unwrap();
        assert!(eur.passed);
        assert!(
            !doc_total
                .iter()
                .any(|c| c.name == "items_sum_to_subtotal:USD"),
            "no USD total, no USD check"
        );
        // A wrong per-currency total fails only its currency.
        let bad = run_with(
            "invoice",
            &[("total_eur", "150.50"), ("total_usd", "75.00")],
            items,
        );
        let failed: Vec<&str> = bad
            .iter()
            .filter(|c| !c.passed)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(failed, ["items_sum_to_subtotal:USD"]);
        // Per-currency totals equations, in fixed point.
        let eq = run_with(
            "invoice",
            &[
                ("subtotal_eur", "100.10"),
                ("tax_total_eur", "19.02"),
                ("total_eur", "119.12"),
                ("subtotal_usd", "0.10"),
                ("tax_total_usd", "0.20"),
                ("total_usd", "0.30"),
            ],
            vec![],
        );
        let totals: Vec<&Check> = eq
            .iter()
            .filter(|c| base_name(&c.name) == "totals_add_up")
            .collect();
        assert_eq!(totals.len(), 2, "{eq:?}");
        assert!(totals.iter().all(|c| c.passed));
    }

    #[test]
    fn currencies_are_read_from_codes_and_signs() {
        assert_eq!(currency_in("EUR 1.200,00", None).as_deref(), Some("EUR"));
        assert_eq!(currency_in("12.00 usd", None).as_deref(), Some("USD"));
        assert_eq!(currency_in("€ 5", None).as_deref(), Some("EUR"));
        assert_eq!(currency_in("$5.00", Some("CAD")).as_deref(), Some("CAD"));
        assert_eq!(currency_in("$5.00", Some("EUR")).as_deref(), Some("USD"));
        assert_eq!(currency_in("R$ 10,00", None).as_deref(), Some("BRL"));
        assert_eq!(currency_in("1,234.00", None), None);
        assert_eq!(currency_in("TOTAL 5", None), None, "words are not codes");
        // A row whose printed amount shows another currency than the
        // document total is not summed into it.
        let printed = |p: &str| (p == "line_items[1].amount").then(|| "$40.00".to_owned());
        let map = [("currency", "EUR"), ("total", "60.00")];
        let lookup = |n: &str| {
            map.iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| v.to_string())
        };
        let items: Vec<Vec<(String, Option<String>)>> = [("amount", "60.00"), ("amount", "40.00")]
            .iter()
            .map(|(k, v)| vec![(k.to_string(), Some(v.to_string()))])
            .collect();
        let out = run(&CheckInput {
            doc_type: "invoice",
            fields: &lookup,
            items: &items,
            format: NumberFormat::DotDecimal,
            printed: &printed,
        });
        let eur = out
            .iter()
            .find(|c| c.name == "items_sum_to_subtotal:EUR")
            .expect("checked in EUR");
        assert!(eur.passed, "{out:?}");
    }

    #[test]
    fn dates_are_calendar_days() {
        assert_eq!(parse_iso_date("2024-02-29"), Some((2024, 2, 29)));
        assert_eq!(parse_iso_date("2026-02-29"), None);
        assert_eq!(parse_iso_date("2026-13-01"), None);
        assert_eq!(parse_iso_date("14/03/2026"), None);
    }

    fn run_with(
        doc_type: &str,
        fields: &[(&str, &str)],
        items: Vec<Vec<(&str, &str)>>,
    ) -> Vec<Check> {
        let map: Vec<(String, String)> = fields
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let lookup = move |n: &str| map.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        let items: Vec<Vec<(String, Option<String>)>> = items
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|(k, v)| (k.to_owned(), Some(v.to_owned())))
                    .collect()
            })
            .collect();
        run(&CheckInput {
            doc_type,
            fields: &lookup,
            items: &items,
            format: NumberFormat::DotDecimal,
            printed: &|_| None,
        })
    }

    #[test]
    fn arithmetic_checks_pass_and_fail() {
        let items = vec![
            vec![
                ("quantity", "100"),
                ("rate", "100.00"),
                ("amount", "10000.00"),
            ],
            vec![("quantity", "50"), ("rate", "36.00"), ("amount", "1800.00")],
        ];
        let ok = run_with(
            "invoice",
            &[
                ("subtotal", "11800.00"),
                ("tax_total", "2124.00"),
                ("total", "13924.00"),
            ],
            items.clone(),
        );
        assert!(ok.iter().all(|c| c.passed), "{ok:?}");
        let bad = run_with(
            "invoice",
            &[
                ("subtotal", "12800.00"),
                ("tax_total", "2304.00"),
                ("total", "15104.00"),
            ],
            items,
        );
        let sum = bad
            .iter()
            .find(|c| c.name == "items_sum_to_subtotal")
            .unwrap();
        assert!(!sum.passed && sum.detail.as_ref().unwrap().contains("11800.00"));
        assert!(
            bad.iter()
                .find(|c| c.name == "totals_add_up")
                .unwrap()
                .passed
        );
        let qty = run_with(
            "invoice",
            &[],
            vec![vec![
                ("quantity", "3"),
                ("rate", "2.50"),
                ("amount", "7.60"),
            ]],
        );
        assert!(
            !qty.iter()
                .find(|c| c.name == "quantity_times_rate")
                .unwrap()
                .passed
        );
        // No line items: the sum check is skipped, not failed.
        assert!(
            run_with(
                "invoice",
                &[("subtotal", "5.00"), ("total", "5.00")],
                vec![]
            )
            .iter()
            .all(|c| c.name != "items_sum_to_subtotal")
        );
    }

    #[test]
    fn running_balance_breaks_are_found() {
        let rows = vec![
            vec![("debit", "0"), ("credit", "500.00"), ("balance", "1500.00")],
            vec![("debit", "200.00"), ("credit", "0"), ("balance", "1300.00")],
            vec![("debit", "100.00"), ("credit", "0"), ("balance", "1250.00")],
        ];
        let c = run_with("bank_statement", &[("opening_balance", "1000.00")], rows);
        let rb = c.iter().find(|c| c.name == "running_balance").unwrap();
        assert!(!rb.passed);
        assert_eq!(rb.fields[0], "line_items[2].balance");
    }
}
