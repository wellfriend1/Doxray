//! Worker settings from the environment (`infra/ocr/ocr-worker.env.example`).
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `WELLFRIEND_OCR_ENABLED` | off | only `true`/`1`/`on`/`yes` runs the worker; off, it exits 0 at once (plan §3.4) |
//! | `DATABASE_URL` | required | the core database (Prisma `?schema=` honoured) |
//! | `WELLFRIEND_OCR_DATABASE_CONNECTIONS` | 8 | pool size, 1–64 |
//! | `WELLFRIEND_OBJECT_STORAGE_*` | required | the core's canonical object store (S3-compatible, Bunny or VPS-local) |
//! | `WELLFRIEND_ENVELOPE_KEY_SERVICE_*` | required | opens sealed file passwords |
//! | `WELLFRIEND_OCR_ENGINE` | `anthropic` | `anthropic` (key from `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`) or `mock` (staging only) |
//! | `WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE` | none | an `ocr-eval calibrate` table mapping raw word confidence to calibrated probabilities |
//! | `WELLFRIEND_OCR_WORKERS` | 16 | tasks run at once, 1–64 (architecture §15.2). QF-9221: a page task mostly waits on the model, so 16 pages run side by side (one person holds at most 12, `wf_ocr::config::MAX_LEASES_PER_PERSON`); it was 4 |
//! | `WELLFRIEND_OCR_CPU_THREADS` | cores − 1 | CPU jobs at once (intake, rendering, vision), 1–64 |
//! | `WELLFRIEND_OCR_LEASE_SECONDS` | 300 | task lease, renewed every third of it, 30–1800 |
//! | `WELLFRIEND_OCR_IDLE_MIN_MS` / `_MAX_MS` | 200 / 1000 | idle backoff of an empty queue. QF-9222: at most a second, so a new job starts within a second (the old 30 s backoff made a job wait 11–24 s for its first lease, and its pages wait again after intake) |
//! | `WELLFRIEND_OCR_SWEEP_SECONDS` | 60 | sweeper interval (one worker at a time), 10–3600 |
//! | `WELLFRIEND_OCR_SHUTDOWN_GRACE_SECONDS` | 25 | SIGTERM: time to finish leased tasks before releasing them, 0–600 |
//! | `WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD` | 20000 | AI budget per page (architecture §11.4) |
//! | `WELLFRIEND_OCR_OUTAGE_RETRY_SECONDS` | 60 | first retry delay while the provider is down, doubled per attempt up to 10 min |
//! | `WELLFRIEND_OCR_BATCH_POLL_SECONDS` | 120 | how often a batch job's waiting provider batch is polled, 10–3600 |
//! | `WELLFRIEND_OCR_WORKER_ID` | `ocr-worker-<pid>` | lease owner |
//! | `WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD` | none | the free tier's daily AI cost cap in US dollars; reached, free jobs wait for the next UTC day and paid jobs run on (`wf_ocr::config::QueueLimits`, architecture §16). Unset: no cap |

use std::path::PathBuf;
use std::time::Duration;

/// Which model engine reads scanned pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineChoice {
    Anthropic,
    Mock,
}

/// QF-9221: tasks one worker runs at once by default.
pub const DEFAULT_WORKERS: usize = 16;
/// QF-9222: the idle backoff of an empty queue, from its first wait to its
/// longest: how long a new job can wait for a worker to see it.
pub const DEFAULT_IDLE_MIN_MS: u64 = 200;
pub const DEFAULT_IDLE_MAX_MS: u64 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub worker_id: String,
    pub concurrency: usize,
    pub lease: Duration,
    pub idle_min: Duration,
    pub idle_max: Duration,
    pub sweep_every: Duration,
    pub shutdown_grace: Duration,
    pub page_budget_micro_usd: u64,
    pub outage_retry: Duration,
    pub outage_retry_cap: Duration,
    /// How often a waiting batch is polled (architecture §7.2).
    pub batch_poll: Duration,
    /// How often a long intake stamps its job's progress (stuck-job limit).
    pub progress_every: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            worker_id: format!("ocr-worker-{}", std::process::id()),
            concurrency: DEFAULT_WORKERS,
            lease: Duration::from_secs(300),
            idle_min: Duration::from_millis(DEFAULT_IDLE_MIN_MS),
            idle_max: Duration::from_millis(DEFAULT_IDLE_MAX_MS),
            sweep_every: Duration::from_secs(60),
            shutdown_grace: Duration::from_secs(25),
            page_budget_micro_usd: 20_000,
            outage_retry: Duration::from_secs(60),
            outage_retry_cap: Duration::from_secs(600),
            batch_poll: Duration::from_secs(120),
            progress_every: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    pub enabled: bool,
    pub database_url: String,
    pub database_connections: u32,
    pub engine: EngineChoice,
    /// The confidence calibration table, when configured.
    pub calibration_file: Option<PathBuf>,
    pub cpu_threads: usize,
    pub settings: Settings,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid OCR worker configuration: {0}")]
pub struct ConfigError(pub String);

fn number<T: std::str::FromStr + PartialOrd + Copy + std::fmt::Display>(
    env: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: T,
    min: T,
    max: T,
) -> Result<T, ConfigError> {
    match env(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        None => Ok(default),
        Some(raw) => match raw.parse::<T>() {
            Ok(value) if value >= min && value <= max => Ok(value),
            _ => Err(ConfigError(format!(
                "{name} must be a number from {min} to {max}"
            ))),
        },
    }
}

impl WorkerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let enabled = wf_ocr::config::flag_on(env("WELLFRIEND_OCR_ENABLED").as_deref());
        let defaults = Settings::default();
        let cpu_default = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .saturating_sub(1)
            .clamp(1, 64);
        let mut config = WorkerConfig {
            enabled,
            database_url: String::new(),
            database_connections: 8,
            engine: EngineChoice::Anthropic,
            calibration_file: None,
            cpu_threads: cpu_default,
            settings: defaults.clone(),
        };
        if !enabled {
            return Ok(config);
        }
        config.database_url = env("DATABASE_URL")
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ConfigError("DATABASE_URL is required".into()))?;
        config.database_connections =
            number(&env, "WELLFRIEND_OCR_DATABASE_CONNECTIONS", 8, 1, 64)?;
        config.engine = match env("WELLFRIEND_OCR_ENGINE")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") | Some("anthropic") => EngineChoice::Anthropic,
            Some("mock") => EngineChoice::Mock,
            Some(_) => {
                return Err(ConfigError(
                    "WELLFRIEND_OCR_ENGINE must be anthropic or mock".into(),
                ));
            }
        };
        config.calibration_file = env(crate::pipeline::CALIBRATION_ENV)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        config.cpu_threads = number(&env, "WELLFRIEND_OCR_CPU_THREADS", cpu_default, 1, 64)?;
        let s = &mut config.settings;
        if let Some(id) = env("WELLFRIEND_OCR_WORKER_ID")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            if id.len() > 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            {
                return Err(ConfigError(
                    "WELLFRIEND_OCR_WORKER_ID must be 1-64 of [A-Za-z0-9-_.:]".into(),
                ));
            }
            s.worker_id = id;
        }
        s.concurrency = number(&env, "WELLFRIEND_OCR_WORKERS", defaults.concurrency, 1, 64)?;
        s.lease = Duration::from_secs(number(&env, "WELLFRIEND_OCR_LEASE_SECONDS", 300, 30, 1800)?);
        s.idle_min = Duration::from_millis(number(
            &env,
            "WELLFRIEND_OCR_IDLE_MIN_MS",
            DEFAULT_IDLE_MIN_MS,
            50,
            60_000,
        )?);
        s.idle_max = Duration::from_millis(number(
            &env,
            "WELLFRIEND_OCR_IDLE_MAX_MS",
            DEFAULT_IDLE_MAX_MS,
            50,
            300_000,
        )?);
        if s.idle_max < s.idle_min {
            return Err(ConfigError(
                "WELLFRIEND_OCR_IDLE_MAX_MS must not be below WELLFRIEND_OCR_IDLE_MIN_MS".into(),
            ));
        }
        s.sweep_every =
            Duration::from_secs(number(&env, "WELLFRIEND_OCR_SWEEP_SECONDS", 60, 10, 3600)?);
        s.shutdown_grace = Duration::from_secs(number(
            &env,
            "WELLFRIEND_OCR_SHUTDOWN_GRACE_SECONDS",
            25,
            0,
            600,
        )?);
        s.page_budget_micro_usd = number(
            &env,
            "WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD",
            20_000,
            1,
            10_000_000,
        )?;
        s.outage_retry = Duration::from_secs(number(
            &env,
            "WELLFRIEND_OCR_OUTAGE_RETRY_SECONDS",
            60,
            1,
            3600,
        )?);
        s.batch_poll = Duration::from_secs(number(
            &env,
            "WELLFRIEND_OCR_BATCH_POLL_SECONDS",
            120,
            10,
            3600,
        )?);
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn off_by_default_and_needs_nothing_else_while_off() {
        let config = WorkerConfig::from_lookup(lookup(&[])).unwrap();
        assert!(!config.enabled);
        let config =
            WorkerConfig::from_lookup(lookup(&[("WELLFRIEND_OCR_ENABLED", "rust-v1")])).unwrap();
        assert!(!config.enabled, "only an explicit yes turns it on");
    }

    #[test]
    fn on_it_needs_a_database_and_reads_every_setting() {
        assert_eq!(
            WorkerConfig::from_lookup(lookup(&[("WELLFRIEND_OCR_ENABLED", "true")])).unwrap_err(),
            ConfigError("DATABASE_URL is required".into())
        );
        let config = WorkerConfig::from_lookup(lookup(&[
            ("WELLFRIEND_OCR_ENABLED", "on"),
            ("DATABASE_URL", "postgresql://u:p@127.0.0.1/db"),
            ("WELLFRIEND_OCR_WORKERS", "8"),
            ("WELLFRIEND_OCR_CPU_THREADS", "3"),
            ("WELLFRIEND_OCR_LEASE_SECONDS", "120"),
            ("WELLFRIEND_OCR_ENGINE", "mock"),
            ("WELLFRIEND_OCR_WORKER_ID", "ocr-a.1"),
            ("WELLFRIEND_OCR_SHUTDOWN_GRACE_SECONDS", "0"),
            ("WELLFRIEND_OCR_BATCH_POLL_SECONDS", "30"),
            (
                "WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE",
                "/etc/wellfriend/ocr/calibration.json",
            ),
        ]))
        .unwrap();
        assert!(config.enabled);
        assert_eq!(config.engine, EngineChoice::Mock);
        assert_eq!(
            config.calibration_file.as_deref(),
            Some(std::path::Path::new("/etc/wellfriend/ocr/calibration.json"))
        );
        assert_eq!(config.cpu_threads, 3);
        assert_eq!(config.settings.concurrency, 8);
        assert_eq!(config.settings.lease, Duration::from_secs(120));
        assert_eq!(config.settings.worker_id, "ocr-a.1");
        assert_eq!(config.settings.shutdown_grace, Duration::ZERO);
        assert_eq!(config.settings.sweep_every, Duration::from_secs(60));
        assert_eq!(config.settings.batch_poll, Duration::from_secs(30));
    }

    /// QF-9221/QF-9222: unset, a worker runs 16 tasks at once and sees a
    /// new job within a second.
    #[test]
    fn defaults_run_pages_side_by_side_and_pick_work_up_within_a_second() {
        let config = WorkerConfig::from_lookup(lookup(&[
            ("WELLFRIEND_OCR_ENABLED", "on"),
            ("DATABASE_URL", "postgresql://u:p@127.0.0.1/db"),
        ]))
        .unwrap();
        assert_eq!(config.settings.concurrency, 16);
        assert_eq!(config.settings.idle_min, Duration::from_millis(200));
        assert!(config.settings.idle_max <= Duration::from_secs(1));
    }

    #[test]
    fn out_of_range_values_are_refused_not_clamped() {
        let base = [
            ("WELLFRIEND_OCR_ENABLED", "1"),
            ("DATABASE_URL", "postgresql://x"),
        ];
        for (name, value) in [
            ("WELLFRIEND_OCR_WORKERS", "0"),
            ("WELLFRIEND_OCR_WORKERS", "many"),
            ("WELLFRIEND_OCR_LEASE_SECONDS", "5"),
            ("WELLFRIEND_OCR_ENGINE", "gpt"),
            ("WELLFRIEND_OCR_WORKER_ID", "a b"),
            ("WELLFRIEND_OCR_IDLE_MAX_MS", "100"),
            ("WELLFRIEND_OCR_BATCH_POLL_SECONDS", "1"),
        ] {
            let env = move |key: &str| {
                if key == name {
                    Some(value.to_owned())
                } else {
                    base.iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| (*v).to_owned())
                }
            };
            assert!(WorkerConfig::from_lookup(env).is_err(), "{name}={value}");
        }
    }
}
