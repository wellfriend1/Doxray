//! OCR process settings, read once when the router is built.
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `WELLFRIEND_OCR_ENABLED` | off | `true`/`1`/`on` serves `/api/ocr/v1`; anything else answers every route 404 (plan §3.4) |
//! | `WELLFRIEND_OCR_API_KEY_PEPPER_FILE` / `WELLFRIEND_OCR_API_KEY_PEPPER` | none | HMAC key for stored API-key digests (≥ 32 bytes); without it keys cannot be created or used |
//! | `WELLFRIEND_OCR_SYNC_WAIT_MS` | 60000 | how long `POST /detect` waits before answering 202 |
//!
//! | `WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD` | none | the free tier's daily AI cost cap in US dollars (e.g. `250` or `12.5`); once the free lane's cost of the UTC day reaches it, free jobs wait for the next UTC day while paid jobs run on. Unset (or invalid, which is logged): no cap. The worker reads it ([`QueueLimits`]) |
//! | `WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE` | none | the owner's list of disposable e-mail domains, one per line (`#` comments); an address at one of them, or at a subdomain of one, gets no free grant. Unset: no list ([`DisposableDomains`]) |
//!
//! The envelope key service (webhook secrets, file passwords) is the
//! foundation's `WELLFRIEND_ENVELOPE_KEY_SERVICE_*` configuration. Page
//! purchases read `WELLFRIEND_OCR_PAYMENTS_*` ([`crate::billing::config`]).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use wf_foundation::envelope::{EnvelopeKeyService, envelope_from_env};

use crate::billing::config::PaymentsConfig;
use crate::consent::Agreement;

/// QF-5964: the most one OCR job request carries. The whole file travels in
/// one multipart request, so this is the edge's per-request maximum for
/// uploads (100 MiB: `infra/core-rs/edge-body-caps.json` `largeCap` 102m
/// less the envelope). Every plan's per-file limit (shared/limits/
/// tool-limits.json: Free, guests, Developer D1 and D2 100 MiB, Developer D3
/// 200 MiB) applies up to it; Developer D3's 200 MiB is cut to it.
pub const REQUEST_MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

/// QF-9220: unfinished jobs one account may have at once, free or paid. The
/// document editor reads a whole document as a few jobs of up to 15 pages
/// running side by side, so one job at a time would read it page batch after
/// page batch.
pub const CONCURRENT_JOBS: i64 = 10;

/// QF-9220: pages a person may start per minute, free or paid.
pub const PAGES_PER_MINUTE: i64 = 300;

/// QF-9221: the most tasks one person (so one job) holds at once. A job's
/// pages run side by side up to it, so a 52-page document reads in about
/// the time of five pages; the rest of the worker pool stays free for other
/// people.
pub const MAX_LEASES_PER_PERSON: i64 = 12;

/// Size and page limits (architecture §13.2–13.3, plan §8).
#[derive(Clone, Debug)]
pub struct Limits {
    /// `POST /jobs` upload cap.
    pub max_upload_bytes: usize,
    /// `POST /detect` upload cap.
    pub max_sync_bytes: usize,
    /// `POST /detect` page cap (checked by intake).
    pub max_sync_pages: u32,
    /// `POST /jobs` page cap (checked by intake).
    pub max_job_pages: u32,
    /// Write requests per key (or session) per minute.
    pub writes_per_minute: i64,
    /// Requests per client address per minute.
    pub requests_per_ip_minute: i64,
    /// Unfinished jobs per account without any paid pages, and with them.
    /// QF-9220: the same for everyone (fast OCR is not a paid feature); the
    /// two fields stay so a test can still tell the lanes apart.
    pub concurrent_jobs_free: i64,
    pub concurrent_jobs_paid: i64,
    /// Reservation lifetime before the stuck-reservation sweeper releases it.
    pub reservation_ttl: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_upload_bytes: REQUEST_MAX_UPLOAD_BYTES.min(
                usize::try_from(wf_foundation::upload_limits::plan_max_file_bytes("D3")).unwrap_or(usize::MAX),
            ),
            max_sync_bytes: 10 * 1024 * 1024,
            max_sync_pages: 15,
            max_job_pages: 2_000,
            writes_per_minute: 60,
            requests_per_ip_minute: 600,
            concurrent_jobs_free: CONCURRENT_JOBS,
            concurrent_jobs_paid: CONCURRENT_JOBS,
            reservation_ttl: Duration::from_secs(6 * 3600),
        }
    }
}

/// The lease queue's limits (architecture §13.5, §15.2, §16), applied when
/// the worker leases tasks ([`crate::fairness`]): a task over a limit waits for
/// its turn and never fails because of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueLimits {
    /// Page tasks a person who never paid may start per minute. QF-9220:
    /// the same as a paying person's ([`PAGES_PER_MINUTE`]); it was 10.
    pub pages_per_minute_free: i64,
    /// Page tasks a paying person may start per minute (§13.5: 300).
    pub pages_per_minute_paid: i64,
    /// The share of live leases one person may hold while others wait
    /// (§15.2: 25 %).
    pub fair_share_percent: i64,
    /// QF-9221: the most leases one person holds at once, waiting or not
    /// ([`MAX_LEASES_PER_PERSON`]): the bound on one job's parallel pages.
    pub max_leases_per_person: i64,
    /// How much later a free-lane task queues than a paid one. QF-9220:
    /// zero, so free and paid work queue by arrival alone (it was 5 minutes).
    pub free_lane_promotion: Duration,
    /// The free tier's daily AI cost cap (§16) in micro-USD; `None` = no cap.
    pub free_daily_cost_cap_micro_usd: Option<u64>,
}

impl Default for QueueLimits {
    fn default() -> Self {
        QueueLimits {
            pages_per_minute_free: PAGES_PER_MINUTE,
            pages_per_minute_paid: PAGES_PER_MINUTE,
            fair_share_percent: 25,
            max_leases_per_person: MAX_LEASES_PER_PERSON,
            free_lane_promotion: Duration::ZERO,
            free_daily_cost_cap_micro_usd: None,
        }
    }
}

impl QueueLimits {
    /// The defaults plus the owner's `WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD`.
    pub fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Self {
        let mut limits = QueueLimits::default();
        if let Some(value) =
            env("WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD").filter(|v| !v.trim().is_empty())
        {
            match usd_to_micro(&value) {
                Some(micro) => limits.free_daily_cost_cap_micro_usd = Some(micro),
                None => tracing::error!(
                    value = %value.trim(),
                    "WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD is not a dollar amount; the free tier has no daily cost cap"
                ),
            }
        }
        limits
    }
}

/// `"250"`, `"12.5"`, `"0.000001"` → micro-USD; anything else (negative,
/// more than six decimals, not a number) → `None`.
pub fn usd_to_micro(value: &str) -> Option<u64> {
    let value = value.trim().trim_start_matches('$');
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !fraction.chars().all(|c| c.is_ascii_digit())
        || fraction.len() > 6
    {
        return None;
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let fraction: u64 = format!("{fraction:0<6}").parse().ok()?;
    whole.checked_mul(1_000_000)?.checked_add(fraction)
}

/// The owner's disposable e-mail domains (architecture §16), lower-case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisposableDomains(BTreeSet<String>);

impl DisposableDomains {
    /// One domain per line; blank lines and `#` comments are skipped, a
    /// leading `@` or `*.` is dropped.
    pub fn parse(text: &str) -> Self {
        DisposableDomains(
            text.lines()
                .map(|line| line.split('#').next().unwrap_or("").trim())
                .map(|line| line.trim_start_matches('@').trim_start_matches("*."))
                .map(|line| line.trim_end_matches('.').to_ascii_lowercase())
                .filter(|line| !line.is_empty())
                .collect(),
        )
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the address is at a listed domain or at a subdomain of one.
    pub fn blocks(&self, email: &str) -> bool {
        let Some((_, domain)) = email.trim().rsplit_once('@') else {
            return false;
        };
        let domain = domain.trim_end_matches('.').to_ascii_lowercase();
        let mut rest = domain.as_str();
        loop {
            if self.0.contains(rest) {
                return true;
            }
            match rest.split_once('.') {
                Some((_, parent)) if !parent.is_empty() => rest = parent,
                _ => return false,
            }
        }
    }

    /// `WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE`: `None` when unset; an
    /// unreadable file is logged and treated as no list.
    pub fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Option<Arc<Self>> {
        let path = env("WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE")?;
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        match std::fs::read_to_string(path) {
            Ok(text) => Some(Arc::new(Self::parse(&text))),
            Err(error) => {
                tracing::error!(%error, path, "WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE cannot be read; no disposable-domain list");
                None
            }
        }
    }
}

#[derive(Clone)]
pub struct OcrConfig {
    pub enabled: bool,
    pub api_key_pepper: Option<Arc<[u8]>>,
    pub key_service: Option<Arc<dyn EnvelopeKeyService>>,
    pub sync_wait: Duration,
    pub sync_poll: Duration,
    pub limits: Limits,
    /// OCR's own payment settings (page purchases).
    pub payments: PaymentsConfig,
    /// The lease queue's limits (pages per minute, fairness, free-tier cap).
    pub queue: QueueLimits,
    /// The owner's disposable e-mail domains; `None` = no list.
    pub disposable_domains: Option<Arc<DisposableDomains>>,
    /// The OCR AI-processing agreement in force ([`crate::consent`]): the
    /// owner's wording, `None` (no gate) while it is the placeholder.
    pub agreement: Option<Arc<Agreement>>,
    /// QF-3240: OCR is billed in plan credits ([`crate::credits`]); there is
    /// no OCR plan, page allowance or page pack to sell. On by default; the
    /// legacy page-ledger tests turn it off.
    pub credit_billing: bool,
    /// QF-4742: the request bytes OCR may hold at once
    /// ([`crate::upload::UploadBudget`]); the process's budget by default.
    pub upload_budget: Arc<crate::upload::UploadBudget>,
}

impl std::fmt::Debug for OcrConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcrConfig")
            .field("enabled", &self.enabled)
            .field(
                "api_key_pepper",
                &self.api_key_pepper.as_ref().map(|_| "<set>"),
            )
            .field(
                "key_service",
                &self
                    .key_service
                    .as_ref()
                    .map(|service| service.provider().to_owned()),
            )
            .field("sync_wait", &self.sync_wait)
            .field("payments", &self.payments)
            .field("queue", &self.queue)
            .field(
                "disposable_domains",
                &self.disposable_domains.as_ref().map(|list| list.len()),
            )
            .field(
                "agreement",
                &self.agreement.as_ref().map(|agreement| &agreement.version),
            )
            .finish()
    }
}

impl OcrConfig {
    /// Everything off: the default when nothing is configured.
    pub fn disabled() -> Self {
        OcrConfig {
            enabled: false,
            api_key_pepper: None,
            key_service: None,
            sync_wait: Duration::from_secs(60),
            sync_poll: Duration::from_millis(250),
            limits: Limits::default(),
            payments: PaymentsConfig::default(),
            queue: QueueLimits::default(),
            disposable_domains: None,
            agreement: Agreement::owner().map(Arc::new),
            credit_billing: true,
            upload_budget: crate::upload::UploadBudget::process(),
        }
    }

    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Self {
        let mut config = Self::disabled();
        config.enabled = flag_on(env("WELLFRIEND_OCR_ENABLED").as_deref());
        if !config.enabled {
            return config;
        }
        let pepper = env("WELLFRIEND_OCR_API_KEY_PEPPER_FILE")
            .filter(|path| !path.trim().is_empty())
            .and_then(|path| std::fs::read(path.trim()).ok())
            .map(|bytes| trim_bytes(&bytes).to_vec())
            .or_else(|| {
                env("WELLFRIEND_OCR_API_KEY_PEPPER").map(|value| value.trim().as_bytes().to_vec())
            });
        match pepper {
            Some(bytes) if bytes.len() >= 32 => config.api_key_pepper = Some(Arc::from(bytes)),
            Some(_) => tracing::error!(
                "WELLFRIEND_OCR_API_KEY_PEPPER must be at least 32 bytes; OCR API keys are disabled"
            ),
            None => tracing::warn!(
                "WELLFRIEND_OCR_API_KEY_PEPPER is not set; OCR API keys are disabled"
            ),
        }
        match envelope_from_env() {
            Ok(service) => config.key_service = Some(service),
            Err(error) => tracing::error!(%error, "OCR envelope key service is misconfigured"),
        }
        if let Some(ms) =
            env("WELLFRIEND_OCR_SYNC_WAIT_MS").and_then(|value| value.trim().parse::<u64>().ok())
        {
            config.sync_wait = Duration::from_millis(ms.clamp(0, 110_000));
        }
        config.payments = PaymentsConfig::from_lookup(&env);
        config.queue = QueueLimits::from_lookup(&env);
        config.disposable_domains = DisposableDomains::from_lookup(&env);
        config
    }
}

/// `WELLFRIEND_OCR_ENABLED`: only an explicit yes turns OCR on.
pub fn flag_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("true" | "1" | "on" | "yes")
    )
}

fn trim_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_uploads_follow_the_plan_table_up_to_one_request() {
        // QF-5964: no 50 MiB of its own; the request maximum (100 MiB) bounds every plan.
        assert_eq!(Limits::default().max_upload_bytes, 100 * 1024 * 1024);
        assert_eq!(crate::allowance::browser_max_upload_bytes(), 100 * 1024 * 1024);
        assert_eq!(crate::allowance::browser_upload_cap(Limits::default().max_upload_bytes, false), 100 * 1024 * 1024);
        assert_eq!(crate::allowance::browser_upload_cap(Limits::default().max_upload_bytes, true), 100 * 1024 * 1024);
    }

    #[test]
    fn the_flag_defaults_to_off() {
        assert!(!flag_on(None));
        for off in ["", "false", "0", "off", "enabled", "rust-v1"] {
            assert!(!flag_on(Some(off)), "{off}");
        }
        for on in ["true", "TRUE", " 1 ", "on", "yes"] {
            assert!(flag_on(Some(on)), "{on}");
        }
        let config = OcrConfig::from_lookup(|_| None);
        assert!(!config.enabled && config.api_key_pepper.is_none());
    }

    #[test]
    fn the_free_tier_cost_cap_is_a_dollar_amount_or_absent() {
        assert_eq!(usd_to_micro("250"), Some(250_000_000));
        assert_eq!(usd_to_micro(" $12.5 "), Some(12_500_000));
        assert_eq!(usd_to_micro("0.000001"), Some(1));
        assert_eq!(usd_to_micro(".5"), Some(500_000));
        assert_eq!(usd_to_micro("0"), Some(0));
        for bad in ["", ".", "-1", "1e3", "12.3456789", "ten", "1,000"] {
            assert_eq!(usd_to_micro(bad), None, "{bad}");
        }
        let limits = QueueLimits::from_lookup(|_| None);
        assert_eq!(limits, QueueLimits::default());
        assert_eq!(
            limits.free_daily_cost_cap_micro_usd, None,
            "absent = no cap"
        );
        // QF-9220: free and paid OCR run at the same speed.
        assert_eq!(
            (
                limits.pages_per_minute_free,
                limits.pages_per_minute_paid,
                limits.fair_share_percent,
                limits.max_leases_per_person,
                limits.free_lane_promotion,
            ),
            (300, 300, 25, 12, Duration::ZERO)
        );
        let jobs = Limits::default();
        assert_eq!((jobs.concurrent_jobs_free, jobs.concurrent_jobs_paid), (10, 10));
        let capped = QueueLimits::from_lookup(|name| {
            (name == "WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD").then(|| "40".to_owned())
        });
        assert_eq!(capped.free_daily_cost_cap_micro_usd, Some(40_000_000));
        let invalid = QueueLimits::from_lookup(|name| {
            (name == "WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD").then(|| "lots".to_owned())
        });
        assert_eq!(invalid.free_daily_cost_cap_micro_usd, None);
    }

    #[test]
    fn disposable_domains_block_the_domain_and_its_subdomains_only() {
        let list = DisposableDomains::parse(
            "# the owner's list\nmailinator.com\n@Trash-Mail.example  # comment\n\n*.tempbox.test\n",
        );
        assert_eq!(list.len(), 3);
        for blocked in [
            "a@mailinator.com",
            "A@MAILINATOR.COM",
            "a@x.mailinator.com",
            "a@trash-mail.example",
            "a@inbox.tempbox.test",
            "a@tempbox.test.",
        ] {
            assert!(list.blocks(blocked), "{blocked}");
        }
        for allowed in [
            "a@notmailinator.com",
            "a@mailinator.com.example",
            "a@example.com",
            "no-at-sign",
            "a@com",
        ] {
            assert!(!list.blocks(allowed), "{allowed}");
        }
        assert!(
            DisposableDomains::from_lookup(|_| None).is_none(),
            "absent = no list"
        );
        let dir = std::env::temp_dir().join(format!("wf-ocr-disposable-{}", std::process::id()));
        std::fs::write(&dir, "mailinator.com\n").unwrap();
        let path = dir.display().to_string();
        let loaded = DisposableDomains::from_lookup(|name| {
            (name == "WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE").then(|| path.clone())
        })
        .unwrap();
        std::fs::remove_file(&dir).unwrap();
        assert!(loaded.blocks("x@mailinator.com"));
        assert!(
            DisposableDomains::from_lookup(|name| {
                (name == "WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE")
                    .then(|| "/nonexistent/wf-ocr-list".to_owned())
            })
            .is_none(),
            "an unreadable file is logged and means no list"
        );
    }

    #[test]
    fn a_short_pepper_is_refused() {
        let config = OcrConfig::from_lookup(|name| match name {
            "WELLFRIEND_OCR_ENABLED" => Some("true".into()),
            "WELLFRIEND_OCR_API_KEY_PEPPER" => Some("short".into()),
            _ => None,
        });
        assert!(config.enabled && config.api_key_pepper.is_none());
        let config = OcrConfig::from_lookup(|name| match name {
            "WELLFRIEND_OCR_ENABLED" => Some("true".into()),
            "WELLFRIEND_OCR_API_KEY_PEPPER" => Some("p".repeat(40)),
            _ => None,
        });
        assert_eq!(
            config.api_key_pepper.as_deref(),
            Some("p".repeat(40).as_bytes())
        );
    }
}
