//! OCR's own payment settings (architecture §2.3: its own provider products,
//! its own webhook endpoint and signing secret). Nothing here is shared with
//! the Wellfriend checkout (`DODO_*`); the two never read each other's keys.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `WELLFRIEND_OCR_PAYMENTS_MODE` | `test` / `test_mode` or `live` / `live_mode`; unset leaves page purchases off |
//! | `WELLFRIEND_OCR_PAYMENTS_API_KEY_FILE` | the provider API key (a file) |
//! | `WELLFRIEND_OCR_PAYMENTS_WEBHOOK_SECRET_FILE` | the `whsec_…` signing secret of `/api/ocr/v1/billing/webhook` (a file) |
//! | `WELLFRIEND_OCR_TOPUP_PRODUCT_ID` | the pay-what-you-want USD product a top-up checks out |
//! | `WELLFRIEND_OCR_PLAN_PRODUCT_ID` | the monthly browser-plan subscription product |
//! | `WELLFRIEND_OCR_PAYMENTS_BRAND_ID` | optional: a confirmed payment must name this brand |
//! | `WELLFRIEND_OCR_PAYMENTS_RETURN_URL` | optional: where checkout returns (default the OCR pages screen) |
//! | `WELLFRIEND_OCR_LOCAL_PRICES_FILE` | optional: the fixed local-currency prices of USD amounts and each currency's top-up product ([`super::local_prices`]); unset or invalid keeps every checkout in USD |
//!
//! When a checkout's settings are missing, its endpoint answers
//! `503 billing_not_configured`; without the signing secret the webhook does.

use super::local_prices::LocalPrices;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaymentMode {
    Test,
    Live,
}

impl PaymentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PaymentMode::Test => "test",
            PaymentMode::Live => "live",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "test" | "test_mode" => Some(PaymentMode::Test),
            "live" | "live_mode" => Some(PaymentMode::Live),
            _ => None,
        }
    }

    /// The provider's API host for the mode.
    pub fn base_url(self) -> &'static str {
        match self {
            PaymentMode::Test => "https://test.dodopayments.com",
            PaymentMode::Live => "https://live.dodopayments.com",
        }
    }
}

pub const DEFAULT_RETURN_URL: &str = "https://wellfriend.dev/dashboard/ocr/usage";

#[derive(Clone)]
pub struct PaymentsConfig {
    pub mode: Option<PaymentMode>,
    pub api_key: Option<String>,
    pub webhook_secret: Option<String>,
    pub top_up_product: Option<String>,
    pub plan_product: Option<String>,
    pub brand_id: Option<String>,
    /// Fixed local-currency prices of USD amounts (empty: USD only).
    pub local_prices: LocalPrices,
    /// The provider API origin: the mode's host. Only tests point it
    /// elsewhere (a local stand-in); no setting changes it.
    pub base_url: String,
    pub return_url: String,
}

impl std::fmt::Debug for PaymentsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = |value: &Option<String>| value.as_ref().map(|_| "<set>");
        f.debug_struct("PaymentsConfig")
            .field("mode", &self.mode)
            .field("api_key", &set(&self.api_key))
            .field("webhook_secret", &set(&self.webhook_secret))
            .field("top_up_product", &self.top_up_product)
            .field("plan_product", &self.plan_product)
            .field("brand_id", &self.brand_id)
            .field("local_prices", &self.local_prices)
            .finish()
    }
}

impl Default for PaymentsConfig {
    fn default() -> Self {
        PaymentsConfig {
            mode: None,
            api_key: None,
            webhook_secret: None,
            top_up_product: None,
            plan_product: None,
            brand_id: None,
            local_prices: LocalPrices::default(),
            base_url: PaymentMode::Test.base_url().to_owned(),
            return_url: DEFAULT_RETURN_URL.to_owned(),
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn file(path: Option<String>) -> Option<String> {
    let path = non_empty(path)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => non_empty(Some(text)),
        Err(error) => {
            tracing::error!(%error, "an OCR payments secret file could not be read");
            None
        }
    }
}

impl PaymentsConfig {
    pub fn from_lookup(env: &impl Fn(&str) -> Option<String>) -> Self {
        let mode = non_empty(env("WELLFRIEND_OCR_PAYMENTS_MODE")).and_then(|value| {
            let mode = PaymentMode::parse(&value);
            if mode.is_none() {
                tracing::error!(
                    "WELLFRIEND_OCR_PAYMENTS_MODE must be test or live; page purchases are off"
                );
            }
            mode
        });
        PaymentsConfig {
            mode,
            api_key: file(env("WELLFRIEND_OCR_PAYMENTS_API_KEY_FILE")),
            webhook_secret: file(env("WELLFRIEND_OCR_PAYMENTS_WEBHOOK_SECRET_FILE")),
            top_up_product: non_empty(env("WELLFRIEND_OCR_TOPUP_PRODUCT_ID")),
            plan_product: non_empty(env("WELLFRIEND_OCR_PLAN_PRODUCT_ID")),
            brand_id: non_empty(env("WELLFRIEND_OCR_PAYMENTS_BRAND_ID")),
            local_prices: LocalPrices::from_file(env("WELLFRIEND_OCR_LOCAL_PRICES_FILE")),
            base_url: mode.unwrap_or(PaymentMode::Test).base_url().to_owned(),
            return_url: non_empty(env("WELLFRIEND_OCR_PAYMENTS_RETURN_URL"))
                .filter(|url| url.starts_with("https://"))
                .unwrap_or_else(|| DEFAULT_RETURN_URL.to_owned()),
        }
    }

    /// Mode and API key: the provider can be called.
    pub fn api_ready(&self) -> bool {
        self.mode.is_some() && self.api_key.is_some()
    }

    pub fn top_ups_ready(&self) -> bool {
        self.api_ready() && self.top_up_product.is_some()
    }

    pub fn plan_ready(&self) -> bool {
        self.api_ready() && self.plan_product.is_some()
    }

    /// The top-up product a checkout in `currency` uses: the USD product, or
    /// the local table's product for that currency.
    pub fn top_up_product_for(&self, currency: &str) -> Option<&str> {
        if currency.eq_ignore_ascii_case("USD") {
            return self.top_up_product.as_deref();
        }
        self.local_prices
            .currency(&currency.to_ascii_uppercase())
            .map(|local| local.product_id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_ready_until_mode_key_and_product_are_set() {
        let config = PaymentsConfig::from_lookup(&|_| None);
        assert!(!config.api_ready() && !config.top_ups_ready() && !config.plan_ready());
        assert!(config.webhook_secret.is_none());

        let dir = std::env::temp_dir().join(format!("wf-ocr-payments-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("key");
        std::fs::write(&key, "  sk_test_123\n").unwrap();
        let key_path = key.display().to_string();
        let lookup = |name: &str| match name {
            "WELLFRIEND_OCR_PAYMENTS_MODE" => Some("Live_Mode".to_owned()),
            "WELLFRIEND_OCR_PAYMENTS_API_KEY_FILE" => Some(key_path.clone()),
            "WELLFRIEND_OCR_TOPUP_PRODUCT_ID" => Some("pdt_topup".to_owned()),
            "WELLFRIEND_OCR_PAYMENTS_RETURN_URL" => Some("http://insecure.example".to_owned()),
            _ => None,
        };
        let config = PaymentsConfig::from_lookup(&lookup);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.mode, Some(PaymentMode::Live));
        assert_eq!(config.api_key.as_deref(), Some("sk_test_123"));
        assert_eq!(config.base_url, "https://live.dodopayments.com");
        assert!(config.top_ups_ready() && !config.plan_ready());
        assert_eq!(
            config.return_url, DEFAULT_RETURN_URL,
            "only https return URLs"
        );
        assert!(
            !format!("{config:?}").contains("sk_test_123"),
            "the key is never printed"
        );
        assert_eq!(PaymentMode::parse("staging"), None);
    }
}
