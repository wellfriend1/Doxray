//! Top-up pricing (architecture §3.1), in integer arithmetic only.
//!
//! - Any whole-dollar amount from $3 to $500 can be bought; nothing below $3.
//! - A tier is "pay `min_usd`, get `pages`". An amount uses the **highest
//!   active tier at or below it**: pages = ⌊usd × tier pages ÷ tier usd⌋, so
//!   a tier's own price buys exactly its listed pages.
//! - Base pages are always usd × 1,000 (the `TOPUP` ledger entry); the rest
//!   is the bonus (`TOPUP_BONUS`), so refunds and chargebacks can reverse
//!   both exactly.
//!
//! A tier table is accepted only when it starts at $3, every tier gives at
//! least 1,000 pages per dollar, and the rate never falls as the price rises.
//! That is what makes the page count monotonic in dollars across tier
//! boundaries (checked by the property tests below).

use serde::Serialize;

pub const MIN_USD: i64 = 3;
pub const MAX_USD: i64 = 500;
pub const BASE_PAGES_PER_USD: i64 = 1_000;

/// Pay `min_usd`, get `pages` (bonus included).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Tier {
    pub min_usd: i64,
    pub pages: i64,
}

/// The tiers of architecture §3.1 (also seeded by the `*_ocr_billing`
/// migration as `OcrTopUpTier` rows).
pub const DEFAULT_TIERS: [Tier; 4] = [
    Tier {
        min_usd: 3,
        pages: 3_000,
    },
    Tier {
        min_usd: 10,
        pages: 11_000,
    },
    Tier {
        min_usd: 30,
        pages: 35_000,
    },
    Tier {
        min_usd: 50,
        pages: 75_000,
    },
];

/// What an amount buys, and the tier it was priced at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quote {
    pub usd: i64,
    pub tier: Tier,
    pub base_pages: i64,
    pub bonus_pages: i64,
}

impl Quote {
    pub fn pages(&self) -> i64 {
        self.base_pages + self.bonus_pages
    }

    /// The charge in cents (USD is the price of record).
    pub fn amount_minor(&self) -> i64 {
        self.usd * 100
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuoteError {
    #[error("top-ups are whole dollars from $3 to $500")]
    OutOfRange,
}

/// A validated tier table, cheapest tier first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierTable(Vec<Tier>);

impl TierTable {
    /// Checks the rules in the module documentation; the tiers may come in
    /// any order.
    pub fn new(mut tiers: Vec<Tier>) -> Result<Self, &'static str> {
        tiers.sort_by_key(|tier| tier.min_usd);
        if tiers.first().map(|tier| tier.min_usd) != Some(MIN_USD) {
            return Err("the cheapest tier must start at $3");
        }
        for tier in &tiers {
            if !(MIN_USD..=MAX_USD).contains(&tier.min_usd) {
                return Err("a tier's price must be between $3 and $500");
            }
            if tier.pages < tier.min_usd * BASE_PAGES_PER_USD {
                return Err("a tier must give at least 1,000 pages per dollar");
            }
        }
        for pair in tiers.windows(2) {
            let (low, high) = (pair[0], pair[1]);
            if low.min_usd == high.min_usd {
                return Err("two tiers have the same price");
            }
            // high.pages / high.min_usd >= low.pages / low.min_usd, without division.
            if high.pages * low.min_usd < low.pages * high.min_usd {
                return Err("a dearer tier must not give fewer pages per dollar");
            }
        }
        Ok(TierTable(tiers))
    }

    pub fn defaults() -> Self {
        TierTable::new(DEFAULT_TIERS.to_vec()).expect("the default tiers are valid")
    }

    pub fn tiers(&self) -> &[Tier] {
        &self.0
    }

    /// The pages `usd` whole dollars buy.
    pub fn quote(&self, usd: i64) -> Result<Quote, QuoteError> {
        if !(MIN_USD..=MAX_USD).contains(&usd) {
            return Err(QuoteError::OutOfRange);
        }
        let tier = *self
            .0
            .iter()
            .rev()
            .find(|tier| tier.min_usd <= usd)
            .ok_or(QuoteError::OutOfRange)?;
        // Integer division of non-negative values is the floor.
        let pages = usd * tier.pages / tier.min_usd;
        let base_pages = usd * BASE_PAGES_PER_USD;
        Ok(Quote {
            usd,
            tier,
            base_pages,
            bonus_pages: pages - base_pages,
        })
    }
}

/// Reversed pages after `refunded_minor` of `amount_minor` has been refunded
/// in total: each part (base, bonus) in proportion, rounded down, and all of
/// it once the whole amount is refunded (architecture §3.7: a $40 refund of a
/// $50 top-up reverses 40,000 base + 20,000 bonus pages).
pub fn reversed_for_refund(pages: i64, refunded_minor: i64, amount_minor: i64) -> i64 {
    if amount_minor <= 0 || refunded_minor <= 0 {
        return 0;
    }
    if refunded_minor >= amount_minor {
        return pages;
    }
    pages * refunded_minor / amount_minor
}

#[cfg(test)]
mod tests {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    use super::*;

    #[test]
    fn the_documented_prices() {
        let table = TierTable::defaults();
        let pages = |usd| table.quote(usd).unwrap();
        assert_eq!((pages(3).pages(), pages(3).bonus_pages), (3_000, 0));
        assert_eq!((pages(10).pages(), pages(10).bonus_pages), (11_000, 1_000));
        assert_eq!((pages(30).pages(), pages(30).bonus_pages), (35_000, 5_000));
        assert_eq!((pages(50).pages(), pages(50).bonus_pages), (75_000, 25_000));
        assert_eq!(pages(15).pages(), 16_500);
        assert_eq!(pages(40).pages(), 46_666);
        assert_eq!(pages(100).pages(), 150_000);
        assert_eq!(pages(9).pages(), 9_000, "below $10 the $3 rate applies");
        assert_eq!(pages(10).amount_minor(), 1_000);
        assert_eq!(pages(40).tier, DEFAULT_TIERS[2]);
        for usd in [0, 1, 2, -3, 501, 1_000] {
            assert_eq!(table.quote(usd), Err(QuoteError::OutOfRange), "{usd}");
        }
    }

    #[test]
    fn invalid_tier_tables_are_refused() {
        let tier = |min_usd, pages| Tier { min_usd, pages };
        assert!(TierTable::new(vec![]).is_err());
        assert!(TierTable::new(vec![tier(5, 5_000)]).is_err(), "no $3 tier");
        assert!(
            TierTable::new(vec![tier(3, 2_999)]).is_err(),
            "under 1,000/$"
        );
        assert!(TierTable::new(vec![tier(3, 3_000), tier(3, 4_000)]).is_err());
        assert!(
            TierTable::new(vec![tier(3, 3_300), tier(10, 10_500)]).is_err(),
            "a dearer tier with a lower rate"
        );
        assert!(TierTable::new(vec![tier(3, 3_000), tier(600, 600_000)]).is_err());
        let table = TierTable::new(vec![tier(10, 11_000), tier(3, 3_000)]).unwrap();
        assert_eq!(table.tiers()[0].min_usd, 3, "sorted by price");
    }

    /// A random valid table: prices rise from $3 and the rate never falls.
    fn random_table(rng: &mut StdRng) -> TierTable {
        let count = rng.gen_range(1..=6);
        let mut tiers = Vec::new();
        let mut min_usd = MIN_USD;
        // Rate as pages per dollar, scaled by 1,000 to stay in integers.
        let mut rate_milli = rng.gen_range(1_000_000..=1_500_000_i64);
        for _ in 0..count {
            // Never below the previous tier's rate, whatever the rounding.
            let ceil = |n: i64, d: i64| (n + d - 1) / d;
            let floor = tiers
                .last()
                .map_or(0, |low: &Tier| ceil(low.pages * min_usd, low.min_usd));
            let pages = ceil(min_usd * rate_milli, 1_000).max(floor);
            tiers.push(Tier { min_usd, pages });
            min_usd += rng.gen_range(1..=120);
            if min_usd > MAX_USD {
                break;
            }
            rate_milli += rng.gen_range(0..=400_000);
        }
        TierTable::new(tiers).expect("generated tables are valid")
    }

    #[test]
    fn property_a_tiers_own_price_buys_exactly_its_pages() {
        let mut rng = StdRng::seed_from_u64(0x0c7_b111);
        for _ in 0..300 {
            let table = random_table(&mut rng);
            for tier in table.tiers() {
                let quote = table.quote(tier.min_usd).unwrap();
                assert_eq!(quote.pages(), tier.pages, "{table:?}");
                assert_eq!(quote.tier, *tier);
            }
        }
        for tier in DEFAULT_TIERS {
            assert_eq!(
                TierTable::defaults().quote(tier.min_usd).unwrap().pages(),
                tier.pages
            );
        }
    }

    #[test]
    fn property_pages_are_monotonic_in_dollars_and_split_exactly() {
        let mut rng = StdRng::seed_from_u64(0x0c7_b222);
        let mut tables: Vec<TierTable> = (0..200).map(|_| random_table(&mut rng)).collect();
        tables.push(TierTable::defaults());
        for table in tables {
            let mut previous = 0;
            for usd in MIN_USD..=MAX_USD {
                let quote = table.quote(usd).unwrap();
                assert!(quote.pages() >= previous, "{usd}: {table:?}");
                assert!(quote.tier.min_usd <= usd);
                assert_eq!(quote.base_pages, usd * BASE_PAGES_PER_USD);
                assert!(quote.bonus_pages >= 0);
                // Exactly the floor: one more page would exceed the tier's rate.
                let exact = usd * quote.tier.pages;
                assert!(quote.pages() * quote.tier.min_usd <= exact);
                assert!((quote.pages() + 1) * quote.tier.min_usd > exact);
                previous = quote.pages();
            }
        }
    }

    #[test]
    fn refunds_reverse_in_proportion_and_everything_at_the_full_amount() {
        // Architecture §3.7: $40 of a $50 top-up.
        assert_eq!(reversed_for_refund(50_000, 4_000, 5_000), 40_000);
        assert_eq!(reversed_for_refund(25_000, 4_000, 5_000), 20_000);
        assert_eq!(reversed_for_refund(25_000, 5_000, 5_000), 25_000);
        assert_eq!(reversed_for_refund(1_000, 1, 1_000), 1);
        assert_eq!(reversed_for_refund(1_000, 0, 1_000), 0);
        let mut rng = StdRng::seed_from_u64(0x0c7_b333);
        for _ in 0..2_000 {
            let amount = rng.gen_range(300..=50_000);
            let pages = rng.gen_range(0..=500_000);
            let a = rng.gen_range(0..=amount);
            let b = rng.gen_range(a..=amount);
            assert!(reversed_for_refund(pages, a, amount) <= reversed_for_refund(pages, b, amount));
            assert!(reversed_for_refund(pages, b, amount) <= pages);
        }
    }
}
