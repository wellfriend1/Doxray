//! Page purchases (architecture §2.2, §3.1, §3.6, §3.7, §19.5): top-ups and
//! the browser plan, on OCR's own tables (`OcrTopUp`, `OcrPlanSubscription`,
//! `OcrTopUpTier`, `OcrBillingEvent`), OCR's own provider products and key,
//! and OCR's own webhook endpoint and signing secret. Nothing here reads or
//! writes a Wellfriend order, payment, subscription or credit table, and no
//! Wellfriend billing crate is a dependency (`tests/isolation.rs`).
//!
//! - [`pricing`] — the tier arithmetic (integers only).
//! - [`config`] — `WELLFRIEND_OCR_PAYMENTS_*` and the product ids.
//! - [`local_prices`] — the owner's fixed local-currency prices of USD amounts.
//! - [`provider`] — checkout, payment, subscription calls.
//! - [`records`] — the purchase rows and their JSON.
//! - [`events`] — applying a verified payment event to the page ledger.
//! - [`disputes`] — each dispute's latest step, so out-of-order dispute
//!   events settle the same way.
//! - [`plan_payments`] — plan payments, and reversing a refunded or
//!   charged-back period.
//! - [`reconcile`] — the hourly check of top-ups whose payment event has not
//!   arrived.
//! - [`routes`] — `/api/ocr/v1/billing/**`.

pub mod config;
pub mod disputes;
pub mod events;
pub mod local_prices;
pub mod plan_payments;
pub mod pricing;
pub mod provider;
pub mod reconcile;
pub mod records;
pub mod routes;

/// The browser plan (architecture §3.1): $5 a month for 5,000 browser pages
/// each billing month (the price itself is the plan product's).
pub const PLAN_PRICE_USD: i64 = 5;
pub const PLAN_PAGES: i64 = 5_000;

/// The top-up dialog's quick picks (architecture §3.1).
pub const QUICK_PICKS_USD: [i64; 4] = [3, 10, 30, 50];
