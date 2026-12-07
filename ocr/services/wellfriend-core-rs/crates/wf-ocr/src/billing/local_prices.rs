//! Local-currency top-up prices (architecture §3.1 "Currency"): USD is the
//! price of record, and a checkout in another currency (INR, …) charges a
//! **fixed** local price for each whole-dollar amount, from a table the owner
//! supplies. There is no live exchange rate, and the pages always come from
//! the USD amount ([`super::pricing::TierTable::quote`]), so a local price
//! never changes how many pages a purchase buys. This table is OCR's own,
//! separate from the Wellfriend commercial price table
//! (`src/lib/payments/pricing.ts`), and nothing here invents a price: with no
//! table every checkout stays in USD.
//!
//! `WELLFRIEND_OCR_LOCAL_PRICES_FILE` names a JSON file:
//!
//! ```json
//! { "currencies": {
//!     "INR": { "product_id": "pdt_…",
//!              "prices": { "3": 25000, "10": 83000, "30": 249000, "50": 415000 },
//!              "minor_per_usd": 8300 } } }
//! ```
//!
//! - `product_id`: the provider's pay-what-you-want OCR top-up product priced
//!   in that currency (a product has one currency).
//! - `prices`: the charge in that currency's minor units for a whole-dollar
//!   amount; `minor_per_usd` (optional): a fixed charge per dollar for the
//!   amounts `prices` does not list. An amount with neither cannot be bought
//!   in that currency (it stays buyable in USD).
//!
//! A table is used only when it is valid: ISO 4217-shaped codes other than
//! USD, a product id, amounts $3–$500, positive charges that fit the ledger's
//! integer column, and a charge that never falls as the dollar amount rises.
//! An invalid or unreadable file is logged and ignored (USD only), never
//! partly applied.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::pricing::{MAX_USD, MIN_USD};

/// One currency's prices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalCurrency {
    pub product_id: String,
    pub prices: BTreeMap<i64, i64>,
    pub minor_per_usd: Option<i64>,
}

impl LocalCurrency {
    /// The charge for `usd` whole dollars, in this currency's minor units.
    pub fn price(&self, usd: i64) -> Option<i64> {
        if !(MIN_USD..=MAX_USD).contains(&usd) {
            return None;
        }
        self.prices
            .get(&usd)
            .copied()
            .or_else(|| self.minor_per_usd.map(|rate| rate * usd))
    }
}

/// A validated table, by currency code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalPrices(BTreeMap<String, LocalCurrency>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCurrency {
    product_id: String,
    #[serde(default)]
    prices: BTreeMap<String, i64>,
    #[serde(default)]
    minor_per_usd: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    currencies: BTreeMap<String, FileCurrency>,
}

/// The largest charge the `OcrTopUp.amountMinor` column holds.
const MAX_MINOR: i64 = i32::MAX as i64;

impl LocalPrices {
    /// Parses and validates the file's JSON; any problem refuses the whole table.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File =
            serde_json::from_str(text).map_err(|error| format!("not a price table: {error}"))?;
        let mut out = BTreeMap::new();
        for (code, currency) in file.currencies {
            let valid_code = code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase());
            if !valid_code {
                return Err(format!("{code:?} is not a three-letter currency code"));
            }
            if code == "USD" {
                return Err("USD is the price of record and takes no local table".into());
            }
            let product_id = currency.product_id.trim().to_owned();
            if product_id.is_empty() {
                return Err(format!("{code}: no product_id"));
            }
            let mut prices = BTreeMap::new();
            for (usd, minor) in currency.prices {
                let usd: i64 = usd
                    .trim()
                    .parse()
                    .ok()
                    .filter(|usd| (MIN_USD..=MAX_USD).contains(usd))
                    .ok_or_else(|| {
                        format!("{code}: {usd:?} is not a whole-dollar amount from $3 to $500")
                    })?;
                if !(1..=MAX_MINOR).contains(&minor) {
                    return Err(format!("{code}: the price of ${usd} is out of range"));
                }
                prices.insert(usd, minor);
            }
            if let Some(rate) = currency.minor_per_usd
                && !(1..=MAX_MINOR / MAX_USD).contains(&rate)
            {
                return Err(format!("{code}: minor_per_usd is out of range"));
            }
            if prices.is_empty() && currency.minor_per_usd.is_none() {
                return Err(format!("{code}: no prices"));
            }
            let local = LocalCurrency {
                product_id,
                prices,
                minor_per_usd: currency.minor_per_usd,
            };
            let mut previous: Option<(i64, i64)> = None;
            for usd in MIN_USD..=MAX_USD {
                let Some(price) = local.price(usd) else {
                    continue;
                };
                if let Some((low_usd, low)) = previous
                    && price < low
                {
                    return Err(format!(
                        "{code}: ${usd} would cost less than ${low_usd} ({price} < {low})"
                    ));
                }
                previous = Some((usd, price));
            }
            out.insert(code, local);
        }
        Ok(LocalPrices(out))
    }

    /// `WELLFRIEND_OCR_LOCAL_PRICES_FILE`, or no local prices.
    pub fn from_file(path: Option<String>) -> Self {
        let Some(path) = path.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()) else {
            return LocalPrices::default();
        };
        match std::fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| LocalPrices::parse(&text))
        {
            Ok(table) => table,
            Err(error) => {
                tracing::error!(%error, "the OCR local price table is not used; checkouts stay in USD");
                LocalPrices::default()
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn currency(&self, code: &str) -> Option<&LocalCurrency> {
        self.0.get(code)
    }

    /// What `/billing/tiers` shows, so the top-up dialog states the charge
    /// before checkout: each currency's listed prices, its per-dollar rate for
    /// other amounts (or `null`), and the charge of each quick pick.
    pub fn tiers_json(&self, quick_picks: &[i64]) -> Value {
        let price = |usd: &i64, minor: i64| json!({ "amount_usd": usd, "amount_minor": minor });
        Value::Array(
            self.0
                .iter()
                .map(|(code, local)| {
                    json!({
                        "currency": code,
                        "prices": local.prices.iter().map(|(usd, minor)| price(usd, *minor)).collect::<Vec<_>>(),
                        "minor_per_usd": local.minor_per_usd,
                        "quick_picks": quick_picks.iter().filter_map(|usd| local.price(*usd).map(|minor| price(usd, minor))).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = r#"{ "currencies": { "INR": { "product_id": "pdt_inr", "prices": { "3": 300, "10": 900, "50": 4950 }, "minor_per_usd": 100 } } }"#;

    #[test]
    fn listed_amounts_use_their_price_and_others_the_fixed_rate() {
        let table = LocalPrices::parse(TABLE).unwrap();
        let inr = table.currency("INR").unwrap();
        assert_eq!(inr.product_id, "pdt_inr");
        assert_eq!(inr.price(3), Some(300));
        assert_eq!(inr.price(10), Some(900));
        assert_eq!(inr.price(11), Some(1_100));
        assert_eq!(inr.price(49), Some(4_900));
        assert_eq!(
            inr.price(50),
            Some(4_950),
            "a listed price wins over the rate"
        );
        assert_eq!(inr.price(51), Some(5_100));
        assert_eq!(inr.price(2), None);
        assert_eq!(inr.price(501), None);
        assert!(table.currency("USD").is_none());
        let tiers = table.tiers_json(&[3, 10, 30, 50]);
        assert_eq!(tiers[0]["currency"], "INR");
        assert_eq!(tiers[0]["minor_per_usd"], 100);
        assert_eq!(tiers[0]["prices"].as_array().unwrap().len(), 3);
        assert_eq!(
            tiers[0]["quick_picks"][2],
            json!({ "amount_usd": 30, "amount_minor": 3_000 })
        );
    }

    #[test]
    fn without_a_rate_only_listed_amounts_can_be_bought() {
        let table = LocalPrices::parse(
            r#"{ "currencies": { "EUR": { "product_id": "pdt_eur", "prices": { "3": 280, "10": 920 } } } }"#,
        )
        .unwrap();
        let eur = table.currency("EUR").unwrap();
        assert_eq!(
            (eur.price(3), eur.price(4), eur.price(10)),
            (Some(280), None, Some(920))
        );
        assert_eq!(
            table.tiers_json(&[3, 10, 30])[0]["quick_picks"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn an_invalid_table_is_refused_whole() {
        for bad in [
            "not json",
            r#"{ "currencies": { "usd": { "product_id": "p", "prices": { "3": 1 } } } }"#,
            r#"{ "currencies": { "USD": { "product_id": "p", "prices": { "3": 1 } } } }"#,
            r#"{ "currencies": { "INRR": { "product_id": "p", "prices": { "3": 1 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": " ", "prices": { "3": 1 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p" } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "2": 1 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "3.5": 1 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "3": 0 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "3": 3000000000 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "minor_per_usd": 0 } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "3": 300, "10": 200 } } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "50": 1000 }, "minor_per_usd": 100 } } }"#,
            r#"{ "currencies": { "INR": { "product_id": "p", "prices": { "3": 1 }, "fx": "live" } } }"#,
        ] {
            assert!(LocalPrices::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn no_file_or_a_bad_file_means_usd_only() {
        assert!(LocalPrices::from_file(None).is_empty());
        assert!(LocalPrices::from_file(Some("  ".into())).is_empty());
        let dir = std::env::temp_dir().join(format!("wf-ocr-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.json");
        std::fs::write(
            &bad,
            r#"{ "currencies": { "INR": { "product_id": "p" } } }"#,
        )
        .unwrap();
        let good = dir.join("good.json");
        std::fs::write(&good, TABLE).unwrap();
        let (bad, good) = (
            LocalPrices::from_file(Some(bad.display().to_string())),
            LocalPrices::from_file(Some(good.display().to_string())),
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(bad.is_empty());
        assert!(!good.is_empty());
        assert!(LocalPrices::from_file(Some("/nonexistent/ocr-prices.json".into())).is_empty());
    }
}
