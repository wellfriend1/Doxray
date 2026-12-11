//! Loopback HTTP transport for one caller-owned workspace.

use std::collections::BTreeMap;
use std::io::{self, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as RoutePath, Query, Request as HttpRequest, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use http_body_util::BodyExt;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;
use tower::ServiceExt;

use crate::contracts::{EvidenceRef, SourceRole, Workflow, digest};
use crate::enterprise::{Principal, Role, Tenant};
use crate::service::{Operation, Request, Service};
use crate::store::Result;
use crate::{RunError, Workspace};

struct Host {
    workspace: Workspace,
    node: Option<String>,
    access: Access,
    requests: Arc<Semaphore>,
    metrics: Counters,
    mail_running: std::sync::atomic::AtomicBool,
    #[cfg(feature = "mailbox")]
    mailbox_retry_at: std::sync::Mutex<Option<std::time::Instant>>,
    #[cfg(feature = "providers")]
    jobs: Arc<Semaphore>,
    #[cfg(feature = "providers")]
    active_jobs: std::sync::Mutex<std::collections::BTreeSet<String>>,
    #[cfg(feature = "providers")]
    virtual_job_micros: AtomicU64,
    #[cfg(feature = "providers")]
    job_durations: Mutex<std::collections::VecDeque<u64>>,
}

#[derive(Default)]
struct Counters {
    requests: AtomicU64,
    denied: AtomicU64,
    unavailable: AtomicU64,
}

type Shared = Arc<Host>;

enum Access {
    Fixed(Tenant),
    Registry {
        path: std::path::PathBuf,
        id: String,
        mount: Option<Arc<crate::enterprise::SharedMount>>,
    },
}

impl Access {
    fn tenant(&self) -> Result<Tenant> {
        match self {
            Self::Fixed(tenant) => Ok(tenant.clone()),
            Self::Registry { path, id, mount } => {
                if let Some(mount) = mount {
                    mount.check()?;
                }
                crate::enterprise::load(path)?
                    .remove(id)
                    .ok_or_else(|| RunError::Conflict("workspace is no longer registered".into()))
            }
        }
    }
}

pub fn serve(root: &Path, address: SocketAddr, token: &str) -> Result<()> {
    if !address.ip().is_loopback()
        || address.port() == 0
        || token.len() < 32
        || token.len() > 256
        || !token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(RunError::Invalid(
            "HTTP requires an explicit loopback address and a 32–256 byte bearer token".into(),
        ));
    }
    let host = Arc::new(Host {
        workspace: Workspace::open(root)?,
        node: None,
        access: Access::Fixed(Tenant {
            operator_sha256: Some(digest(format!("Bearer {token}"))),
            ..Tenant::default()
        }),
        requests: Arc::new(Semaphore::new(16)),
        metrics: Counters::default(),
        mail_running: Default::default(),
        #[cfg(feature = "mailbox")]
        mailbox_retry_at: Default::default(),
        #[cfg(feature = "providers")]
        jobs: Arc::new(Semaphore::new(1)),
        #[cfg(feature = "providers")]
        active_jobs: Default::default(),
        #[cfg(feature = "providers")]
        virtual_job_micros: Default::default(),
        #[cfg(feature = "providers")]
        job_durations: Default::default(),
    });
    listen(address, routes(host.clone()), Hosts::Fixed(host))
}

pub fn serve_workspaces(root: &Path, address: SocketAddr, registry: &Path) -> Result<()> {
    serve_fleet(root, address, registry, None)
}

pub fn serve_cluster(root: &Path, address: SocketAddr, registry: &Path, node: &str) -> Result<()> {
    let mount = crate::enterprise::SharedMount::open(root, node)?;
    serve_fleet(root, address, registry, Some(mount))
}

fn serve_fleet(
    root: &Path,
    address: SocketAddr,
    registry: &Path,
    mount: Option<crate::enterprise::SharedMount>,
) -> Result<()> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(RunError::Invalid(
            "workspace HTTP requires an explicit loopback address".into(),
        ));
    }
    let registry = registry.canonicalize()?;
    crate::enterprise::load(&registry)?;
    std::fs::create_dir_all(root)?;
    let root = root.canonicalize()?;
    if let Some(mount) = &mount {
        if !registry.starts_with(&root) {
            return Err(RunError::Invalid(
                "cluster registry must be on the shared workspace mount".into(),
            ));
        }
        mount.check_workspace(&registry)?;
        #[cfg(feature = "providers")]
        if std::env::var_os("DOXRAY_PROVIDER_CONFIG").is_some()
            || std::env::var_os("DOXRAY_PROVIDER_CONFIG_DIR").is_some_and(|directory| {
                Path::new(&directory).canonicalize().map_or(true, |path| {
                    !path.starts_with(&root) || mount.check_workspace(&path).is_err()
                })
            })
        {
            return Err(RunError::Invalid("cluster mode requires a shared DOXRAY_PROVIDER_CONFIG_DIR when API assistance is enabled".into()));
        }
    }
    let fleet = Arc::new(Fleet {
        root,
        registry,
        mount: mount.map(Arc::new),
        active: Mutex::new(BTreeMap::new()),
        requests: Arc::new(Semaphore::new(32)),
        health: Arc::new(Semaphore::new(1)),
        #[cfg(feature = "providers")]
        jobs: Arc::new(Semaphore::new(1)),
    });
    let router = Router::new()
        .route("/healthz", get(fleet_health))
        .fallback(tenant_request)
        .with_state(fleet.clone());
    listen(address, router, Hosts::Registered(fleet))
}

struct Fleet {
    root: PathBuf,
    registry: PathBuf,
    mount: Option<Arc<crate::enterprise::SharedMount>>,
    active: Mutex<BTreeMap<String, (Shared, Router)>>,
    requests: Arc<Semaphore>,
    health: Arc<Semaphore>,
    #[cfg(feature = "providers")]
    jobs: Arc<Semaphore>,
}

impl Fleet {
    fn config(&self) -> Result<crate::enterprise::Registry> {
        if let Some(mount) = &self.mount {
            mount.check()?;
        }
        crate::enterprise::load(&self.registry)
    }

    fn entry(&self, id: &str, tenant: &Tenant) -> Result<(Shared, Router)> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| RunError::Conflict("workspace route cache is unavailable".into()))?;
        if let Some(entry) = active.get(id) {
            return Ok(entry.clone());
        }
        let path = self.root.join(id);
        std::fs::create_dir_all(&path)?;
        if path.canonicalize()? != path {
            return Err(RunError::Invalid(
                "workspace must have its own direct directory".into(),
            ));
        }
        if let Some(mount) = &self.mount {
            mount.check_workspace(&path)?;
        }
        let mut workspace = Workspace::open(&path)?;
        if tenant.external_object_volume {
            workspace = workspace.require_external_object_volume()?;
        }
        if let Some(mount) = &self.mount {
            workspace = workspace.require_workspace_volume(mount.device)?;
        }
        let host = Arc::new(Host {
            workspace,
            node: self.mount.as_ref().map(|mount| mount.node.clone()),
            access: Access::Registry {
                path: self.registry.clone(),
                id: id.to_owned(),
                mount: self.mount.clone(),
            },
            requests: Arc::new(Semaphore::new(12)),
            metrics: Counters::default(),
            mail_running: Default::default(),
            #[cfg(feature = "mailbox")]
            mailbox_retry_at: Default::default(),
            #[cfg(feature = "providers")]
            jobs: self.jobs.clone(),
            #[cfg(feature = "providers")]
            active_jobs: Default::default(),
            #[cfg(feature = "providers")]
            virtual_job_micros: Default::default(),
            #[cfg(feature = "providers")]
            job_durations: Default::default(),
        });
        let entry = (host.clone(), routes(host));
        active.insert(id.to_owned(), entry.clone());
        Ok(entry)
    }
}

#[derive(Clone)]
enum Hosts {
    Fixed(Shared),
    Registered(Arc<Fleet>),
}

impl Hosts {
    async fn snapshot(&self) -> Vec<Shared> {
        let owner = self.clone();
        tokio::task::spawn_blocking(move || match owner {
            Self::Fixed(host) => Ok(vec![host]),
            Self::Registered(fleet) => {
                let registry = fleet.config()?;
                Ok::<_, RunError>(
                    registry
                        .iter()
                        .filter_map(|(id, tenant)| match fleet.entry(id, tenant) {
                            Ok((host, _)) => Some(host),
                            Err(error) => {
                                eprintln!("doxray: workspace {id} is unavailable: {error}");
                                None
                            }
                        })
                        .collect(),
                )
            }
        })
        .await
        .map_or_else(
            |_| Vec::new(),
            |result| {
                result.unwrap_or_else(|error| {
                    eprintln!("doxray: workspace registry is unavailable: {error}");
                    Vec::new()
                })
            },
        )
    }
}

async fn fleet_health(State(fleet): State<Arc<Fleet>>) -> StatusCode {
    let Ok(permit) = fleet.health.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let probe = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        fleet.config()
    });
    match tokio::time::timeout(std::time::Duration::from_secs(2), probe).await {
        Ok(Ok(Ok(_))) => StatusCode::NO_CONTENT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn tenant_request(State(fleet): State<Arc<Fleet>>, mut request: HttpRequest) -> Response {
    let uri = request.uri();
    let Some((id, path)) = uri
        .path()
        .strip_prefix("/workspaces/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path_and_query = uri
        .query()
        .map_or_else(|| format!("/{path}"), |query| format!("/{path}?{query}"));
    let Ok(target) = path_and_query.parse() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(_permit) = fleet.requests.clone().try_acquire_owned() else {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "workspace_busy");
    };
    let id = id.to_owned();
    let router = tokio::task::spawn_blocking(move || {
        let config = fleet.config()?;
        config
            .get(&id)
            .map(|tenant| fleet.entry(&id, tenant))
            .transpose()
    })
    .await;
    drop(_permit);
    match router {
        Ok(Ok(Some((_, router)))) => {
            *request.uri_mut() = target;
            match router.oneshot(request).await {
                Ok(response) => response,
                Err(error) => match error {},
            }
        }
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        _ => problem(StatusCode::SERVICE_UNAVAILABLE, "workspace_unavailable"),
    }
}

fn routes(state: Shared) -> Router {
    let router = Router::new()
        .route("/v1/drafts", get(scope))
        .route("/v1/workflows", get(workflows))
        .route("/v1/drafts/receipts", get(receipts))
        .route("/v1/drafts/inventory/{occurrence}", get(inventory))
        .route(
            "/v1/drafts/inventory/{occurrence}/attach-zip-members",
            post(attach_zip_members),
        )
        .route("/v1/drafts/attach", post(attach))
        .route("/v1/runs", post(start))
        .route("/v1/runs/current", get(status))
        .route("/v1/runs/current/work", post(work))
        .route("/v1/native-worker/claim", post(claim_native))
        .route("/v1/native-worker/{fence}/renew", post(renew_native))
        .route("/v1/native-worker/{fence}/inputs", get(native_inputs))
        .route(
            "/v1/native-worker/{fence}/objects/{occurrence}",
            get(native_object),
        )
        .route("/v1/native-worker/{fence}/publish", post(native_publish))
        .route("/v1/runs/current/cancel", post(cancel))
        .route("/v1/runs/current/retry", post(retry))
        .route("/v1/runs/current/records", get(records))
        .route("/v1/runs/current/exceptions", get(exceptions))
        .route("/v1/runs/current/events", get(events))
        .route("/v1/runs/current/outbox", get(outbox))
        .route("/v1/runs/current/outbox/ack", post(acknowledge))
        .route("/v1/runs/current/evidence", post(evidence))
        .route("/v1/runs/current/evidence/blocks", get(evidence_blocks))
        .route(
            "/v1/runs/current/review",
            post(review).layer(DefaultBodyLimit::max(256 << 10)),
        )
        .route(
            "/v1/runs/current/artifacts/{revision}/{name}",
            get(artifact),
        )
        .route("/v1/extraction/templates", get(extraction_templates))
        .route(
            "/v1/extraction/template-library",
            get(template_catalog).post(update_template),
        );
    let router = router
        .route("/v1/tenant/legal-hold", get(get_hold).post(set_hold))
        .route("/v1/metrics", get(metrics))
        .route("/v1/operator/summary", get(operator_summary))
        .route("/v1/mail-gateway/delivery", post(mail_gateway))
        .route("/v1/mail-gateway/receipts", get(mail_receipts))
        .route("/v1/mail-gateway/cutoff", post(mail_cutoff))
        .route("/mcp", post(mcp_endpoint).layer(DefaultBodyLimit::max(4 << 20)));
    #[cfg(feature = "providers")]
    let router = router
        .route("/v1/providers/readiness", get(provider_readiness))
        .route("/v1/extraction/plans/{key}", post(preview_extraction_plan))
        .route("/v1/jobs/{key}", post(submit_job).get(job_status))
        .route("/v1/jobs/{key}/work", post(work_job))
        .route("/v1/jobs/{key}/cancel", post(cancel_job))
        .route("/v1/jobs/{key}/retry", post(retry_job))
        .route("/v1/jobs/{key}/review", post(review_job).get(latest_review))
        .route("/v1/jobs/{key}/outbox", get(extraction_outbox))
        .route("/v1/jobs/{key}/outbox/ack", post(acknowledge_extraction))
        .route(
            "/v1/jobs/{key}/fields/{revision}/{occurrence}/{record}/{field}",
            get(job_field),
        )
        .route(
            "/v1/jobs/{key}/fill-docx",
            post(fill_docx).layer(DefaultBodyLimit::max(16 << 20)),
        )
        .route(
            "/v1/jobs/{key}/fill-pdf",
            post(fill_pdf).layer(DefaultBodyLimit::max(16 << 20)),
        )
        .route("/v1/jobs/{key}/artifacts/{name}", get(job_artifact));
    let router = router
        .layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state);
    #[cfg(feature = "providers")]
    let router = router
        .route(
            "/console/",
            get(|| async {
                console_asset(
                    "text/html; charset=utf-8",
                    include_str!("console/index.html"),
                )
            }),
        )
        .route(
            "/console/app.css",
            get(|| async {
                console_asset("text/css; charset=utf-8", include_str!("console/app.css"))
            }),
        )
        .route(
            "/console/app.js",
            get(|| async {
                console_asset(
                    "text/javascript; charset=utf-8",
                    include_str!("console/app.js"),
                )
            }),
        );
    router
}

#[cfg(feature = "providers")]
fn console_asset(content_type: &'static str, body: &'static str) -> Response {
    ([
        (header::CONTENT_TYPE, content_type),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-store"),
    ], body).into_response()
}

fn listen(address: SocketAddr, router: Router, hosts: Hosts) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::TcpListener::bind(address).await?;
            #[cfg(feature = "providers")]
            tokio::spawn(resume_queued(hosts.clone()));
            if std::env::var_os("DOXRAY_MAIL_CONFIG_DIR").is_some()
                || (cfg!(feature = "mailbox")
                    && std::env::var_os("DOXRAY_MAILBOX_CONFIG_DIR").is_some())
            {
                tokio::spawn(resume_mail(hosts.clone()));
            }
            #[cfg(feature = "mailbox")]
            if let Some(directory) =
                std::env::var_os("DOXRAY_MAILBOX_CONFIG_DIR").map(PathBuf::from)
            {
                if !directory.is_absolute() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "mailbox config directory must be absolute",
                    ));
                }
                tokio::spawn(resume_mailboxes(hosts.clone(), directory));
            }
            tokio::spawn(apply_retention(hosts));
            axum::serve(listener, router).await
        })?;
    Ok(())
}

#[cfg(feature = "mailbox")]
async fn resume_mailboxes(hosts: Hosts, directory: PathBuf) {
    use std::time::{Duration, Instant};

    let mut tick = tokio::time::interval(Duration::from_secs(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let mut due: Vec<_> = hosts
            .snapshot()
            .await
            .into_iter()
            .filter_map(|host| {
                let time = *host.mailbox_retry_at.lock().ok()?;
                (time.is_none_or(|time| time <= Instant::now())).then_some((time, host))
            })
            .collect();
        due.sort_by_key(|(time, _)| *time);
        let Some((_, host)) = due.into_iter().next() else {
            continue;
        };
        let directory = directory.clone();
        let workspace = host.clone();
        let result = tokio::task::spawn_blocking(move || {
            // The registry remains authoritative even while a cached host is
            // waiting for its next scheduled connection.
            workspace.access.tenant()?;
            workspace.workspace.check_erased()?;
            if workspace.workspace.manifest()?.is_some() {
                return Ok(false);
            }
            let scope = crate::runtime::Runtime::open(&workspace.workspace)?.scope()?;
            let path = directory.join(format!("{scope}.json"));
            if !path.try_exists()? {
                return Ok(false);
            }
            crate::mailbox::sync(&workspace.workspace, &path).map(|progress| progress.has_backlog())
        })
        .await;
        let delay = match result {
            Ok(Ok(true)) => 10,
            Ok(Ok(false)) => 30,
            _ => 120,
        };
        if let Ok(mut retry) = host.mailbox_retry_at.lock() {
            *retry = Some(Instant::now() + Duration::from_secs(delay));
        }
    }
}

async fn resume_mail(hosts: Hosts) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(4));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let workers = Arc::new(Semaphore::new(1));
    let mut offset = 0;
    loop {
        tick.tick().await;
        let mut active = hosts.snapshot().await;
        if !active.is_empty() {
            let count = active.len();
            active.rotate_left(offset % count);
            offset = offset.wrapping_add(1);
        }
        for host in active {
            if host.mail_running.swap(true, Ordering::AcqRel) {
                continue;
            }
            let Ok(permit) = workers.clone().try_acquire_owned() else {
                host.mail_running.store(false, Ordering::Release);
                break;
            };
            tokio::spawn(async move {
                let worker = host.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    worker.access.tenant()?;
                    crate::mail::resume_trigger(
                        &worker.workspace,
                        std::env::var_os("DOXRAY_NATIVE_REMOTE_ONLY").is_none(),
                    )?;
                    #[cfg(feature = "providers")]
                    submit_mail_job(&worker.workspace)?;
                    Ok::<_, RunError>(())
                })
                .await;
                host.mail_running.store(false, Ordering::Release);
            });
        }
    }
}

async fn apply_retention(hosts: Hosts) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        for host in hosts.snapshot().await {
            if let Ok(Err(error)) = tokio::task::spawn_blocking(move || {
                let tenant = host.access.tenant()?;
                let _retention = match host.workspace.allow_retention() {
                    Ok(guard) => guard,
                    Err(RunError::Conflict(_)) => return Ok(()),
                    Err(error) => return Err(error),
                };
                #[cfg(feature = "providers")]
                if let Some(days) = tenant.export_retention_days {
                    crate::extraction::retire_due(&host.workspace, days)?;
                }
                crate::enterprise::retire_data(&host.workspace, &tenant)
            })
            .await
            {
                eprintln!("doxray: workspace retention failed: {error}");
            }
        }
    }
}

#[cfg(feature = "providers")]
async fn resume_queued(hosts: Hosts) {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let mut tick = tokio::time::interval(Duration::from_secs(4));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut virtual_floor = 0;
    loop {
        tick.tick().await;
        let ready = hosts.snapshot().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let Ok(candidate) = tokio::task::spawn_blocking(move || {
            ready
                .into_iter()
                .filter_map(|host| {
                    if host.jobs.available_permits() == 0
                        || !host.active_jobs.lock().ok()?.is_empty()
                    {
                        return None;
                    }
                    let tenant = host.access.tenant().ok()?;
                    let job = crate::extraction_jobs::oldest_runnable(&host.workspace).ok()??;
                    let queued = job.queued;
                    let weight = tenant.compute_weight.unwrap_or(1);
                    let virtual_micros = host
                        .virtual_job_micros
                        .load(Ordering::Relaxed)
                        .max(virtual_floor);
                    // Aging overrides the share once a known submission has
                    // waited five minutes; historical timestamps of zero are unknown.
                    let work = job.occurrences.unwrap_or_else(|| {
                        host.workspace
                            .manifest()
                            .ok()
                            .flatten()
                            .map_or(1, |manifest| manifest.cutoff)
                    });
                    // Estimate the next virtual finish from the sealed
                    // occurrence census and upper bound on provider slots.
                    let estimate = work
                        .saturating_mul(1_000)
                        .saturating_add(job.slots.saturating_mul(4_000));
                    let next = virtual_micros.saturating_add(estimate / u64::from(weight));
                    let priority = if queued != 0 && now.saturating_sub(queued) >= 300 {
                        (0, queued, virtual_micros)
                    } else {
                        (1, next, queued)
                    };
                    Some((priority, virtual_micros, host, job.key, weight))
                })
                .min_by_key(|(priority, ..)| *priority)
        })
        .await
        else {
            continue;
        };
        if let Some(((aged, _, _), virtual_micros, host, key, weight)) = candidate
            && schedule_job(host, key, weight, virtual_floor)
            && aged != 0
        {
            virtual_floor = virtual_floor.max(virtual_micros);
        }
    }
}

async fn authorize(State(host): State<Shared>, mut request: HttpRequest, next: Next) -> Response {
    let hash = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|value| digest(value.as_bytes()));
    let Some(hash) = hash else {
        return problem(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Ok(_permit) = host.requests.clone().try_acquire_owned() else {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "workspace_busy");
    };
    let owner = host.clone();
    let principal = match tokio::task::spawn_blocking(move || {
        let principal = owner.access.tenant()?.principal(&hash);
        if principal.is_some() {
            owner.workspace.check_storage()?;
            owner.workspace.check_erased()?;
        }
        Ok::<_, RunError>(principal)
    })
    .await
    {
        Ok(Ok(Some(principal))) => principal,
        Ok(Ok(None)) => return problem(StatusCode::UNAUTHORIZED, "unauthorized"),
        Ok(Err(error @ RunError::Conflict(_))) => return run_error(error),
        _ => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "access_registry_unavailable",
            );
        }
    };
    let worker_route = request.uri().path().starts_with("/v1/native-worker/");
    let mail_route = request.uri().path().starts_with("/v1/mail-gateway/");
    let denied = if worker_route != (principal.role == Role::Worker)
        || mail_route != (principal.role == Role::MailGateway)
    {
        Some("role_not_allowed")
    } else if principal.role == Role::Reader
        && !matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        )
    {
        Some("workspace_is_read_only")
    } else {
        None
    };
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    let id = format!(
        "{}-{}-{:?}-{}",
        host.node.as_deref().unwrap_or("single"),
        std::process::id(),
        std::time::SystemTime::now(),
        REQUESTS.fetch_add(1, Ordering::Relaxed)
    );
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let actor = principal.clone();
    let audit_id = digest(id);
    let log = {
        let host = host.clone();
        let method = method.clone();
        let path = path.clone();
        let id = audit_id.clone();
        tokio::task::spawn_blocking(move || {
            crate::enterprise::audit(&host.workspace, &actor, &method, &path, &id, None)
        })
        .await
    };
    if !matches!(log, Ok(Ok(()))) {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "audit_unavailable");
    }
    request.extensions_mut().insert(principal.clone());
    let mut response = match denied {
        Some(code) => problem(StatusCode::FORBIDDEN, code),
        None => next.run(request).await,
    };
    let status = response.status().as_u16();
    host.metrics.requests.fetch_add(1, Ordering::Relaxed);
    if status == 403 {
        host.metrics.denied.fetch_add(1, Ordering::Relaxed);
    } else if status >= 500 {
        host.metrics.unavailable.fetch_add(1, Ordering::Relaxed);
    }
    let _ = tokio::task::spawn_blocking(move || {
        crate::enterprise::audit(
            &host.workspace,
            &principal,
            &method,
            &path,
            &audit_id,
            Some(status),
        )
    })
    .await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Deserialize)]
struct SummaryQuery {
    revision: Option<u64>,
}

async fn operator_summary(
    State(host): State<Shared>,
    Query(query): Query<SummaryQuery>,
) -> Response {
    match tokio::task::spawn_blocking(move || host.workspace.operator_summary(query.revision)).await {
        Ok(Ok(summary)) => Json(serde_json::json!({"version": 1, "result": summary})).into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "summary_failed"),
    }
}

async fn metrics(State(host): State<Shared>) -> Response {
    let requests = host.metrics.requests.load(Ordering::Relaxed);
    let denied = host.metrics.denied.load(Ordering::Relaxed);
    let unavailable = host.metrics.unavailable.load(Ordering::Relaxed);
    let mut text = format!(
        "# TYPE doxray_workspace_requests_total counter\n\
         doxray_workspace_requests_total {requests}\n\
         # TYPE doxray_workspace_forbidden_total counter\n\
         doxray_workspace_forbidden_total {denied}\n\
         # TYPE doxray_workspace_server_errors_total counter\n\
         doxray_workspace_server_errors_total {unavailable}\n"
    );
    #[cfg(target_os = "linux")]
    crate::resources::metrics(&mut text, host.workspace.root());
    #[cfg(feature = "providers")]
    {
        use std::fmt::Write;
        let owners = host.clone();
        if let Ok(Ok(metrics)) = tokio::task::spawn_blocking(move || {
            crate::extraction_jobs::queue_metrics(&owners.workspace)
        })
        .await
        {
            let _ = writeln!(
                text,
                "# TYPE doxray_workspace_runnable_jobs gauge\n\
                doxray_workspace_runnable_jobs {}\n\
                # TYPE doxray_workspace_oldest_job_seconds gauge\n\
                doxray_workspace_oldest_job_seconds {}\n\
                 # TYPE doxray_workspace_active_jobs gauge\n\
                 doxray_workspace_active_jobs {}\n\
                 # TYPE doxray_workspace_runnable_api_slots_upper_bound gauge\n\
                 doxray_workspace_runnable_api_slots_upper_bound {}",
                metrics.0,
                metrics.1,
                host.active_jobs.lock().map(|jobs| jobs.len()).unwrap_or(0),
                metrics.2,
            );
            if let Ok(durations) = host.job_durations.lock()
                && durations.len() >= 5
            {
                let mut samples: Vec<_> = durations.iter().copied().collect();
                samples.sort_unstable();
                let millis = |sample: u64| sample.div_ceil(1000);
                let p50 = millis(samples[(samples.len() - 1) / 2]);
                let p90 = millis(samples[(samples.len() * 9).div_ceil(10) - 1]);
                let queued = metrics.0 as u64;
                let _ = writeln!(
                    text,
                    "# TYPE doxray_workspace_work_estimate_milliseconds gauge\n\
                    doxray_workspace_work_estimate_milliseconds{{bound=\"median\"}} {}\n\
                    doxray_workspace_work_estimate_milliseconds{{bound=\"p90\"}} {}\n\
                    # TYPE doxray_workspace_work_estimate_samples gauge\n\
                    doxray_workspace_work_estimate_samples {}",
                    p50.saturating_mul(queued),
                    p90.saturating_mul(queued),
                    samples.len(),
                );
            }
        }
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
        .into_response()
}

async fn execute(host: Shared, operation: Operation) -> Response {
    match tokio::task::spawn_blocking(move || {
        let service = Service::open(&host.workspace)?;
        Ok::<_, RunError>(service.request(Request {
            version: 1,
            id: None,
            operation,
        }))
    })
    .await
    {
        Ok(Ok(body)) => {
            let status = body
                .error
                .as_ref()
                .map_or(StatusCode::OK, |error| match error.code {
                    "conflict" => StatusCode::CONFLICT,
                    "not_found" => StatusCode::NOT_FOUND,
                    "invalid_request" | "invalid_json" => StatusCode::BAD_REQUEST,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                });
            (status, Json(body)).into_response()
        }
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"),
    }
}

fn problem(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "version": 1, "error": { "code": code } })),
    )
        .into_response()
}

fn run_error(error: RunError) -> Response {
    match error {
        RunError::Invalid(_) | RunError::Data(_) => {
            problem(StatusCode::BAD_REQUEST, "invalid_request")
        }
        RunError::Conflict(_) => problem(StatusCode::CONFLICT, "conflict"),
        RunError::Io(error) if error.kind() == io::ErrorKind::NotFound => {
            problem(StatusCode::NOT_FOUND, "not_found")
        }
        RunError::Io(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    }
}

async fn scope(State(host): State<Shared>) -> Response {
    execute(host, Operation::Scope).await
}
async fn workflows(State(host): State<Shared>) -> Response {
    execute(host, Operation::Workflows).await
}

#[cfg(feature = "providers")]
async fn provider_readiness(State(host): State<Shared>) -> Response {
    execute(host, Operation::ProviderReadiness).await
}

#[cfg(feature = "providers")]
async fn preview_extraction_plan(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(selection): Json<crate::extraction::Selection>,
) -> Response {
    execute(host, Operation::PlanExtraction { key, selection }).await
}

async fn extraction_templates(State(host): State<Shared>) -> Response {
    execute(host, Operation::ExtractionTemplates).await
}

async fn template_catalog(State(host): State<Shared>) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            Ok(Some(serde_json::to_value(
                crate::template_library::catalog(&host.workspace)?,
            )?))
        })
        .await,
    )
}

async fn get_hold(State(host): State<Shared>) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            Ok(Some(serde_json::to_value(crate::enterprise::legal_hold(
                &host.workspace,
            )?)?))
        })
        .await,
    )
}

async fn set_hold(
    State(host): State<Shared>,
    Json(hold): Json<crate::enterprise::Hold>,
) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            Ok(Some(serde_json::to_value(crate::enterprise::set_hold(
                &host.workspace,
                hold,
            )?)?))
        })
        .await,
    )
}

async fn update_template(
    State(host): State<Shared>,
    Json(update): Json<crate::template_library::Update>,
) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            Ok(Some(serde_json::to_value(
                crate::template_library::update(&host.workspace, update)?,
            )?))
        })
        .await,
    )
}

#[cfg(feature = "providers")]
async fn submit_job(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(request): Json<crate::extraction_jobs::JobRequest>,
) -> Response {
    let owned = host.clone();
    let id = key.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::extraction_jobs::Job::open(&owned.workspace, &id)?.submit(request)
    })
    .await;
    if result.as_ref().is_ok_and(|status| {
        status
            .as_ref()
            .is_ok_and(|status| status.stage == crate::extraction_jobs::Stage::Queued)
    }) {
        schedule_interactive_job(host, key);
    }
    job_reply(result)
}

#[cfg(feature = "providers")]
fn schedule_interactive_job(host: Shared, key: String) -> bool {
    match &host.access {
        Access::Registry { .. } => true, // The fleet scheduler owns dispatch.
        Access::Fixed(_) => schedule_job(host, key, 1, 0),
    }
}

#[cfg(feature = "providers")]
fn schedule_job(host: Shared, key: String, weight: u8, virtual_floor: u64) -> bool {
    let Ok(mut active) = host.active_jobs.lock() else {
        return false;
    };
    if active.contains(&key) {
        return true;
    }
    if !active.is_empty() {
        return false;
    }
    let Ok(permit) = host.jobs.clone().try_acquire_owned() else {
        return false;
    };
    active.insert(key.clone());
    host.virtual_job_micros
        .fetch_max(virtual_floor, Ordering::Relaxed);
    drop(active);
    tokio::spawn(async move {
        let owner = host.clone();
        let job = key.clone();
        let _result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let started = std::time::Instant::now();
            let result = crate::extraction_jobs::Job::open(&owner.workspace, &job)?.work();
            let elapsed = started
                .elapsed()
                .as_micros()
                .clamp(1_000, u128::from(u64::MAX)) as u64;
            owner
                .virtual_job_micros
                .fetch_add(elapsed / u64::from(weight), Ordering::Relaxed);
            if result
                .as_ref()
                .is_ok_and(|status| status.stage == crate::extraction_jobs::Stage::Ready)
                && let Ok(mut durations) = owner.job_durations.lock()
            {
                if durations.len() == 32 {
                    durations.pop_front();
                }
                durations.push_back(elapsed);
            }
            result
        })
        .await;
        if let Ok(mut active) = host.active_jobs.lock() {
            active.remove(&key);
        }
    });
    true
}

#[cfg(feature = "providers")]
fn job_reply<T: serde::Serialize>(
    result: std::result::Result<Result<T>, tokio::task::JoinError>,
) -> Response {
    match result {
        Ok(Ok(status)) => Json(serde_json::json!({"version": 1, "result": status})).into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "job_state_error"),
    }
}

#[cfg(feature = "providers")]
async fn job_status(State(host): State<Shared>, RoutePath(key): RoutePath<String>) -> Response {
    job_reply(
        tokio::task::spawn_blocking(move || {
            crate::extraction_jobs::Job::open(&host.workspace, &key)?.status()
        })
        .await,
    )
}

#[cfg(feature = "providers")]
async fn work_job(State(host): State<Shared>, RoutePath(key): RoutePath<String>) -> Response {
    let owned = host.clone();
    let id = key.clone();
    let response = tokio::task::spawn_blocking(move || {
        crate::extraction_jobs::Job::open(&owned.workspace, &id)?.status()
    })
    .await;
    if response.as_ref().is_ok_and(|status| {
        status.as_ref().is_ok_and(|status| {
            use crate::extraction_jobs::Stage;
            matches!(
                status.stage,
                Stage::Queued | Stage::Analyzing | Stage::Extracting
            )
        })
    }) && !schedule_interactive_job(host, key)
    {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "workers_busy");
    }
    job_reply(response)
}

#[cfg(feature = "providers")]
async fn cancel_job(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(body): Json<Fence>,
) -> Response {
    job_reply(
        tokio::task::spawn_blocking(move || {
            crate::extraction_jobs::Job::open(&host.workspace, &key)?.cancel(body.fence)
        })
        .await,
    )
}

#[cfg(feature = "providers")]
async fn retry_job(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(body): Json<Fence>,
) -> Response {
    let owned = host.clone();
    let id = key.clone();
    let response = tokio::task::spawn_blocking(move || {
        crate::extraction_jobs::Job::open(&owned.workspace, &id)?.retry(body.fence)
    })
    .await;
    if response.as_ref().is_ok_and(Result::is_ok) {
        schedule_interactive_job(host, key);
    }
    job_reply(response)
}

#[cfg(feature = "providers")]
async fn job_field(
    State(host): State<Shared>,
    RoutePath((key, revision, occurrence, record, field)): RoutePath<(String, u64, u64, usize, String)>,
) -> Response {
    job_reply(tokio::task::spawn_blocking(move || {
        crate::extraction::field_at(&host.workspace, &key, revision, occurrence, record, &field)
    }).await)
}

#[cfg(feature = "providers")]
async fn job_artifact(
    State(host): State<Shared>,
    RoutePath((key, name)): RoutePath<(String, String)>,
    Query(query): Query<JobArtifact>,
) -> Response {
    let requested = name.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::extraction::artifact_at(
            &host.workspace,
            &key,
            query.revision.unwrap_or(1),
            &requested,
        )
    })
    .await;
    match result {
        Ok(Ok(file)) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
            ],
            Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(file))),
        )
            .into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    }
}

#[cfg(feature = "providers")]
#[derive(Deserialize)]
struct JobArtifact {
    revision: Option<u64>,
}

#[cfg(feature = "providers")]
async fn review_job(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(review): Json<crate::extraction_review::Review>,
) -> Response {
    match tokio::task::spawn_blocking(move || {
        crate::extraction_review::revise(&host.workspace, &key, review)
    })
    .await
    {
        Ok(Ok(publication)) => {
            Json(serde_json::json!({"version": 1, "result": publication})).into_response()
        }
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "review_error"),
    }
}

#[cfg(feature = "providers")]
async fn latest_review(State(host): State<Shared>, RoutePath(key): RoutePath<String>) -> Response {
    match tokio::task::spawn_blocking(move || {
        crate::extraction_review::latest(&host.workspace, &key)
    })
    .await
    {
        Ok(Ok(publication)) => {
            Json(serde_json::json!({"version": 1, "result": publication})).into_response()
        }
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "review_error"),
    }
}

#[cfg(feature = "providers")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FillTemplate {
    revision: u64,
    occurrence: Option<u64>,
    record: Option<usize>,
    workflow_row: Option<usize>,
}

#[cfg(feature = "providers")]
async fn fill_docx(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Query(fill): Query<FillTemplate>,
    body: axum::body::Bytes,
) -> Response {
    fill_template(host, key, fill, body, false).await
}

#[cfg(feature = "providers")]
async fn fill_pdf(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Query(fill): Query<FillTemplate>,
    body: axum::body::Bytes,
) -> Response {
    fill_template(host, key, fill, body, true).await
}

#[cfg(feature = "providers")]
async fn fill_template(
    host: Shared,
    key: String,
    fill: FillTemplate,
    body: axum::body::Bytes,
    pdf: bool,
) -> Response {
    use crate::form_fill::{self, Target};
    let target = match (fill.occurrence, fill.record, fill.workflow_row) {
        (Some(occurrence), Some(index), None) => Target::Record { occurrence, index },
        (None, None, Some(index)) => Target::WorkflowRow { index },
        _ => return problem(StatusCode::BAD_REQUEST, "invalid_fill_target"),
    };
    match tokio::task::spawn_blocking(move || {
        if pdf {
            form_fill::pdf(&host.workspace, &key, fill.revision, target, &body)
        } else {
            form_fill::word_target(&host.workspace, &key, fill.revision, target, &body)
        }
    })
    .await
    {
        Ok(Ok(bytes)) => {
            let (mime, disposition) = if pdf {
                (
                    "application/pdf",
                    "attachment; filename=\"filled-record.pdf\"",
                )
            } else {
                (
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                    "attachment; filename=\"filled-record.docx\"",
                )
            };
            (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CONTENT_DISPOSITION, disposition),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "form_fill_unavailable"),
    }
}
async fn receipts(State(host): State<Shared>) -> Response {
    execute(host, Operation::Receipts).await
}
async fn status(State(host): State<Shared>) -> Response {
    execute(host, Operation::Status).await
}
async fn work(State(host): State<Shared>) -> Response {
    execute(host, Operation::Work).await
}

#[derive(Deserialize)]
struct WorkerClaim {
    seconds: Option<u64>,
    claim: Option<String>,
}

async fn claim_native(
    State(host): State<Shared>,
    Extension(worker): Extension<Principal>,
    Json(body): Json<WorkerClaim>,
) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            let runtime = crate::runtime::Runtime::open(&host.workspace)?;
            Ok(runtime
                .claim_remote(
                    &worker.id,
                    body.seconds.unwrap_or(120),
                    body.claim.as_deref(),
                )?
                .map(|lease| serde_json::json!(lease)))
        })
        .await,
    )
}

async fn renew_native(
    State(host): State<Shared>,
    Extension(worker): Extension<Principal>,
    RoutePath(fence): RoutePath<u64>,
) -> Response {
    native_reply(
        tokio::task::spawn_blocking(move || {
            let runtime = crate::runtime::Runtime::open(&host.workspace)?;
            Ok(Some(serde_json::json!(
                runtime.renew_remote(&worker.id, fence)?
            )))
        })
        .await,
    )
}

async fn native_inputs(
    State(host): State<Shared>,
    Extension(worker): Extension<Principal>,
    RoutePath(fence): RoutePath<u64>,
) -> Response {
    native_reply(tokio::task::spawn_blocking(move || {
        let runtime = crate::runtime::Runtime::open(&host.workspace)?;
        runtime.authorize_remote(&worker.id, fence)?;
        let (manifest, batches) = host.workspace.remote_inputs()?;
        Ok(Some(serde_json::json!({"manifest":manifest, "batches":batches, "scope":runtime.scope()?})))
    }).await)
}

async fn native_object(
    State(host): State<Shared>,
    Extension(worker): Extension<Principal>,
    RoutePath((fence, occurrence)): RoutePath<(u64, u64)>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let runtime = crate::runtime::Runtime::open(&host.workspace)?;
        runtime.authorize_remote(&worker.id, fence)?;
        let (receipt, path) = host.workspace.open_source(occurrence)?;
        let bytes = receipt
            .source
            .ok_or_else(|| RunError::Invalid("object is unavailable".into()))?
            .bytes;
        Ok::<_, RunError>((bytes, std::fs::File::open(path)?))
    })
    .await;
    match result {
        Ok(Ok((bytes, file))) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, bytes.to_string()),
            ],
            Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(file))),
        )
            .into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "source_unavailable"),
    }
}

async fn native_publish(
    State(host): State<Shared>,
    Extension(worker): Extension<Principal>,
    RoutePath(fence): RoutePath<u64>,
    body: Body,
) -> Response {
    let owner = host.clone();
    let id = worker.id.clone();
    let allowed = tokio::task::spawn_blocking(move || {
        crate::runtime::Runtime::open(&owner.workspace)?.remote_publication(&id, fence)
    })
    .await;
    match allowed {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(publication))) => {
            return native_reply(Ok(Ok(Some(serde_json::json!(publication)))));
        }
        Ok(Err(error)) => return run_error(error),
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "worker_state_error"),
    }
    let temporary = match upload_directory(&host.workspace) {
        Ok(temporary) => temporary,
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    };
    let path = temporary.path().join("worker.tar");
    match tokio::time::timeout(
        std::time::Duration::from_secs(180),
        spool_body_limit(body, &path, 128 << 20),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return error,
        Err(_) => return problem(StatusCode::REQUEST_TIMEOUT, "upload_timeout"),
    }
    native_reply(
        tokio::task::spawn_blocking(move || {
            let _temporary = temporary;
            let publication = match host
                .workspace
                .accept_remote_bundle(&path, &worker.id, fence)
            {
                Ok(publication) => publication,
                Err(error) => crate::runtime::Runtime::open(&host.workspace)?
                    .remote_publication(&worker.id, fence)
                    .ok()
                    .flatten()
                    .ok_or(error)?,
            };
            Ok(Some(serde_json::json!(publication)))
        })
        .await,
    )
}

fn native_reply(
    result: std::result::Result<Result<Option<serde_json::Value>>, tokio::task::JoinError>,
) -> Response {
    match result {
        Ok(Ok(Some(body))) => Json(serde_json::json!({"version":1,"result":body})).into_response(),
        Ok(Ok(None)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "worker_state_error"),
    }
}

#[derive(Deserialize)]
struct Start {
    key: String,
    workflow: Option<Workflow>,
}

async fn start(State(host): State<Shared>, Json(body): Json<Start>) -> Response {
    execute(
        host,
        Operation::Start {
            key: body.key,
            workflow: body.workflow,
        },
    )
    .await
}

#[derive(Deserialize)]
struct Fence {
    fence: u64,
}

async fn cancel(State(host): State<Shared>, Json(body): Json<Fence>) -> Response {
    execute(host, Operation::Cancel { fence: body.fence }).await
}

async fn retry(State(host): State<Shared>, Json(body): Json<Fence>) -> Response {
    execute(host, Operation::Retry { fence: body.fence }).await
}

#[derive(Deserialize)]
struct Evidence {
    revision: u64,
    reference: EvidenceRef,
}

async fn evidence(State(host): State<Shared>, Json(body): Json<Evidence>) -> Response {
    execute(
        host,
        Operation::Evidence {
            revision: body.revision,
            reference: body.reference,
        },
    )
    .await
}

#[derive(Deserialize)]
struct EvidenceBlocks {
    revision: u64,
    occurrence: u64,
    start: Option<usize>,
    limit: Option<usize>,
}

async fn evidence_blocks(
    State(host): State<Shared>,
    Query(query): Query<EvidenceBlocks>,
) -> Response {
    execute(
        host,
        Operation::EvidenceBlocks {
            revision: query.revision,
            occurrence: query.occurrence,
            start: query.start,
            limit: query.limit.unwrap_or(32),
        },
    )
    .await
}

#[derive(Deserialize)]
struct Page {
    revision: Option<u64>,
    cursor: Option<String>,
    limit: Option<usize>,
}

async fn records(State(host): State<Shared>, Query(page): Query<Page>) -> Response {
    record_page(host, page, false).await
}

async fn exceptions(State(host): State<Shared>, Query(page): Query<Page>) -> Response {
    record_page(host, page, true).await
}

async fn record_page(host: Shared, page: Page, exceptions: bool) -> Response {
    if let Some(revision) = page.revision {
        let limit = page.limit.unwrap_or(64);
        let operation = if exceptions {
            Operation::Exceptions {
                revision,
                cursor: page.cursor,
                limit,
            }
        } else {
            Operation::Records {
                revision,
                cursor: page.cursor,
                limit,
            }
        };
        execute(host, operation).await
    } else {
        problem(StatusCode::BAD_REQUEST, "revision_required")
    }
}

async fn events(State(host): State<Shared>, Query(page): Query<Page>) -> Response {
    execute(
        host,
        Operation::Events {
            cursor: page.cursor,
            limit: page.limit.unwrap_or(64),
        },
    )
    .await
}

#[derive(Deserialize)]
struct OutboxPage {
    subscriber: String,
    limit: Option<usize>,
}

async fn outbox(State(host): State<Shared>, Query(page): Query<OutboxPage>) -> Response {
    execute(
        host,
        Operation::Outbox {
            subscriber: page.subscriber,
            limit: page.limit.unwrap_or(64),
        },
    )
    .await
}

#[derive(Deserialize)]
struct Ack {
    subscriber: String,
    cursor: String,
}

async fn acknowledge(State(host): State<Shared>, Json(ack): Json<Ack>) -> Response {
    execute(
        host,
        Operation::Acknowledge {
            subscriber: ack.subscriber,
            cursor: ack.cursor,
        },
    )
    .await
}

#[cfg(feature = "providers")]
async fn extraction_outbox(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Query(page): Query<OutboxPage>,
) -> Response {
    execute(host, Operation::ExtractionOutbox {
        key,
        subscriber: page.subscriber,
        limit: page.limit.unwrap_or(64),
    })
    .await
}

#[cfg(feature = "providers")]
async fn acknowledge_extraction(
    State(host): State<Shared>,
    RoutePath(key): RoutePath<String>,
    Json(ack): Json<Ack>,
) -> Response {
    execute(host, Operation::AcknowledgeExtraction {
        key,
        subscriber: ack.subscriber,
        cursor: ack.cursor,
    })
    .await
}

#[derive(Deserialize)]
struct InventoryPage {
    after: Option<u64>,
    limit: Option<usize>,
}

async fn inventory(
    State(host): State<Shared>,
    RoutePath(occurrence): RoutePath<u64>,
    Query(page): Query<InventoryPage>,
) -> Response {
    execute(
        host,
        Operation::Inventory {
            occurrence,
            after: page.after,
            limit: page.limit.unwrap_or(16),
        },
    )
    .await
}

#[derive(Deserialize)]
struct ZipSelection {
    key: String,
    ordinals: std::collections::BTreeSet<u64>,
}

async fn attach_zip_members(
    State(host): State<Shared>,
    RoutePath(occurrence): RoutePath<u64>,
    Json(selection): Json<ZipSelection>,
) -> Response {
    execute(
        host,
        Operation::AttachZipMembers {
            occurrence,
            key: selection.key,
            ordinals: selection.ordinals,
        },
    )
    .await
}

#[derive(Deserialize)]
struct Upload {
    key: String,
    #[serde(default)]
    role: SourceRole,
    name: String,
}

async fn attach(State(host): State<Shared>, Query(upload): Query<Upload>, body: Body) -> Response {
    if !valid_name(&upload.name) {
        return problem(StatusCode::BAD_REQUEST, "invalid_upload_name");
    }
    let temporary = match upload_directory(&host.workspace) {
        Ok(temporary) => temporary,
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    };
    let path = temporary.path().join(upload.name);
    match tokio::time::timeout(std::time::Duration::from_secs(120), spool_body(body, &path)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return error,
        Err(_) => return problem(StatusCode::REQUEST_TIMEOUT, "upload_timeout"),
    }
    let result = tokio::task::spawn_blocking(move || {
        let _temporary = temporary;
        host.workspace.admit(&upload.key, upload.role, &path)
    })
    .await;
    match result {
        Ok(Ok(receipt)) => (
            StatusCode::OK,
            Json(serde_json::json!({"version":1,"result":receipt})),
        )
            .into_response(),
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailGateway {
    gateway: String,
    recipient: String,
    allowed_senders: Vec<String>,
    secret_file: PathBuf,
    #[serde(default)]
    pdf_attachments_only: bool,
    #[cfg(feature = "providers")]
    #[serde(default)]
    extraction: Option<crate::extraction_jobs::JobRequest>,
}

#[cfg(feature = "providers")]
fn submit_mail_job(workspace: &Workspace) -> Result<()> {
    let Some(trigger) = crate::mail::trigger_key(workspace)? else {
        return Ok(());
    };
    if std::env::var_os("DOXRAY_MAIL_CONFIG_DIR").is_none() {
        return Ok(());
    }
    let config = MailGateway::load(workspace)?;
    let Some(mut request) = config.extraction else {
        return Ok(());
    };
    if matches!(request.selection, crate::extraction::Selection::Goal { .. })
        || request.revision.is_some()
        || request.occurrences.is_some()
    {
        return Err(RunError::Invalid(
            "mail extraction must use a pinned plan and its configured delivery scope".into(),
        ));
    }
    let recipient = crate::mail::mailbox(&config.recipient)
        .ok_or_else(|| RunError::Invalid("mail gateway recipient is invalid".into()))?;
    let receipts = workspace.receipts()?;
    if receipts
        .iter()
        .filter(|receipt| receipt.parent.is_none())
        .any(|receipt| {
            receipt.mail.as_ref().is_none_or(|mail| {
                mail.gateway != config.gateway
                    || mail.recipient != recipient
                    || mail.pdf_attachments_only != config.pdf_attachments_only
            })
        })
    {
        return Err(RunError::Conflict(
            "mail extraction policy does not match the sealed delivery route".into(),
        ));
    }
    if config.pdf_attachments_only {
        use crate::contracts::{SourceEdge, SourceFormat};

        let parents: std::collections::BTreeSet<_> = receipts
            .iter()
            .filter(|receipt| receipt.parent.is_none())
            .map(|receipt| receipt.occurrence)
            .collect();
        let attachments: Vec<_> = receipts
            .iter()
            .filter(|receipt| {
                receipt.source.as_ref().is_some_and(|source| source.format == SourceFormat::Pdf)
                    && receipt.parent.as_ref().is_some_and(|parent| {
                        parents.contains(&parent.occurrence)
                            && matches!(parent.edge, SourceEdge::MimePart { .. })
                    })
            })
            .map(|receipt| receipt.occurrence)
            .collect();
        if attachments.is_empty() {
            return Ok(());
        }
        request.occurrences = Some(attachments);
    }
    let key = format!("{trigger}-extraction");
    crate::extraction_jobs::Job::open(workspace, &key)?.submit(request)?;
    Ok(())
}

impl MailGateway {
    fn load(workspace: &Workspace) -> Result<Self> {
        use std::io::Read;
        let directory = std::env::var_os("DOXRAY_MAIL_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .ok_or_else(|| RunError::Conflict("mail gateway policy is not configured".into()))?;
        let scope = crate::runtime::Runtime::open(workspace)?.scope()?;
        let file = std::fs::File::open(directory.join(format!("{scope}.json")))?;
        if file.metadata()?.len() > 64 << 10 {
            return Err(RunError::Invalid("mail gateway policy is too large".into()));
        }
        Ok(serde_json::from_reader(file.take(64 << 10))?)
    }

    fn with_policy<T>(
        &self,
        action: impl FnOnce(&crate::mail::Policy<'_>) -> Result<T>,
    ) -> Result<T> {
        use std::io::Read;
        if !self.secret_file.is_absolute() {
            return Err(RunError::Invalid(
                "mail gateway secret must be an absolute file path".into(),
            ));
        }
        let mut secret = Vec::new();
        std::fs::File::open(&self.secret_file)?
            .take(1025)
            .read_to_end(&mut secret)?;
        let allowed_senders: Vec<_> = self.allowed_senders.iter().map(String::as_str).collect();
        action(&crate::mail::Policy {
            gateway: &self.gateway,
            recipient: &self.recipient,
            allowed_senders: &allowed_senders,
            secret: &secret,
        })
    }
}

fn mail_signature(headers: &HeaderMap) -> Option<Vec<u8>> {
    let mut values = headers.get_all("doxray-mail-signature").iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some()
        || value.len() != 64
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

async fn mail_gateway(State(host): State<Shared>, headers: HeaderMap, body: Body) -> Response {
    let mut assertions = headers.get_all("doxray-mail-assertion").iter();
    let assertion = assertions
        .next()
        .and_then(|value| (value.as_bytes().len() <= 4096).then_some(value.as_bytes()))
        .and_then(|value| serde_json::from_slice::<crate::mail::Assertion>(value).ok());
    if assertions.next().is_some() {
        return problem(StatusCode::BAD_REQUEST, "invalid_mail_assertion");
    }
    let (Some(assertion), Some(signature)) = (assertion, mail_signature(&headers)) else {
        return problem(StatusCode::BAD_REQUEST, "invalid_mail_assertion");
    };
    let temporary = match upload_directory(&host.workspace) {
        Ok(temporary) => temporary,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "storage_error"),
    };
    let path = temporary.path().join("delivery.eml");
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        spool_body_limit(body, &path, 4 << 20),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(response)) => return response,
        Err(_) => return problem(StatusCode::REQUEST_TIMEOUT, "upload_timeout"),
    }
    native_reply(
        tokio::task::spawn_blocking(move || {
            let _temporary = temporary;
            let config = MailGateway::load(&host.workspace)?;
            let receipt = config.with_policy(|policy| {
                crate::mail::admit_with_attachment_policy(
                    &host.workspace,
                    &path,
                    &assertion,
                    &signature,
                    policy,
                    config.pdf_attachments_only,
                )
            })?;
            Ok(Some(serde_json::to_value(receipt)?))
        })
        .await,
    )
}

async fn mail_receipts(State(host): State<Shared>) -> Response {
    native_reply(tokio::task::spawn_blocking(move || {
        let config = MailGateway::load(&host.workspace)?;
        let recipient = crate::mail::mailbox(&config.recipient)
            .ok_or_else(|| RunError::Invalid("mail gateway recipient is invalid".into()))?;
        let result = host.workspace.receipts()?.into_iter().filter_map(|receipt| {
            let mail = receipt.mail.filter(|mail| {
                mail.gateway == config.gateway && mail.recipient == recipient
            })?;
            let source = receipt.source?;
            Some(serde_json::json!({"delivery":mail.delivery,"occurrence":receipt.occurrence,"sha256":source.sha256}))
        }).collect::<Vec<_>>();
        Ok(Some(serde_json::to_value(result)?))
    }).await)
}

async fn mcp_endpoint(
    State(host): State<Shared>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    match tokio::task::spawn_blocking(move || crate::mcp::handle_rpc(&host.workspace, &body)).await {
        Ok(Some(resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "mcp_worker_failed"),
    }
}

async fn mail_cutoff(
    State(host): State<Shared>,
    headers: HeaderMap,
    Json(cutoff): Json<crate::mail::Cutoff>,
) -> Response {
    let Some(signature) = mail_signature(&headers) else {
        return problem(StatusCode::BAD_REQUEST, "invalid_mail_assertion");
    };
    native_reply(
        tokio::task::spawn_blocking(move || {
            let config = MailGateway::load(&host.workspace)?;
            let status = config.with_policy(|policy| {
                crate::mail::queue(&host.workspace, &cutoff, &signature, policy)
            })?;
            Ok(Some(serde_json::to_value(status)?))
        })
        .await,
    )
}

fn upload_directory(workspace: &Workspace) -> Result<tempfile::TempDir> {
    workspace.check_storage()?;
    workspace.check_erased()?;
    let root = workspace.root().join("uploads");
    std::fs::create_dir_all(&root)?;
    crate::store::sync_directory(workspace.root())?;
    Ok(tempfile::tempdir_in(root)?)
}

async fn spool_body(body: Body, path: &Path) -> std::result::Result<(), Response> {
    spool_body_limit(body, path, 50 << 20).await
}

async fn spool_body_limit(
    mut body: Body,
    path: &Path,
    limit: usize,
) -> std::result::Result<(), Response> {
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?;
    let mut bytes = 0;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| problem(StatusCode::BAD_REQUEST, "incomplete_upload"))?;
        if let Ok(data) = frame.into_data() {
            bytes += data.len();
            if bytes > limit {
                return Err(problem(StatusCode::PAYLOAD_TOO_LARGE, "upload_size_limit"));
            }
            file.write_all(&data)
                .await
                .map_err(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?;
        }
    }
    file.flush()
        .await
        .map_err(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?;
    Ok(())
}

#[derive(Deserialize)]
struct Review {
    expected: u64,
    key: String,
    reason: String,
    replacements: Vec<ReviewFile>,
}

#[derive(Deserialize)]
struct ReviewFile {
    occurrence: u64,
    name: String,
    utf8: String,
}

async fn review(State(host): State<Shared>, Json(review): Json<Review>) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let temporary = tempfile::tempdir()?;
        let mut replacements = Vec::new();
        for (index, entry) in review.replacements.into_iter().enumerate() {
            if !valid_name(&entry.name) {
                return Err(RunError::Invalid("invalid replacement name".into()));
            }
            let directory = temporary.path().join(index.to_string());
            std::fs::create_dir(&directory)?;
            let path = directory.join(entry.name);
            std::fs::write(&path, entry.utf8)?;
            replacements.push((entry.occurrence, path));
        }
        let publication =
            host.workspace
                .revise(review.expected, &review.key, &review.reason, &replacements)?;
        crate::runtime::Runtime::open(&host.workspace)?.status()?;
        Ok(publication)
    })
    .await;
    match result {
        Ok(Ok(publication)) => {
            Json(serde_json::json!({"version":1,"result":publication})).into_response()
        }
        Ok(Err(error)) => run_error(error),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"),
    }
}

fn valid_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !stem.is_empty()
        && name.len() <= 120
        && !name.ends_with('.')
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

async fn artifact(
    State(host): State<Shared>,
    RoutePath((revision, name)): RoutePath<(u64, String)>,
    headers: HeaderMap,
) -> Response {
    let opened = tokio::task::spawn_blocking(move || {
        Service::open(&host.workspace)?.artifact(revision, &name, None)
    })
    .await;
    let artifact = match opened {
        Ok(Ok(artifact)) => artifact,
        Ok(Err(error)) => return run_error(error),
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"),
    };
    let metadata = artifact.artifact.clone();
    let length = metadata.bytes;
    let range = match headers.get(header::RANGE) {
        None => None,
        Some(range) => match range
            .to_str()
            .ok()
            .and_then(|value| byte_range(value, length))
        {
            Some(range) => Some(range),
            None => {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{length}"))],
                )
                    .into_response();
            }
        },
    };
    let (start, end) = range.unwrap_or((0, length));
    let mut file = tokio::fs::File::from_std(artifact.into_file());
    if file.seek(SeekFrom::Start(start)).await.is_err() {
        return problem(StatusCode::INTERNAL_SERVER_ERROR, "storage_error");
    }
    let mut reply = axum::http::Response::builder()
        .status(if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, end - start)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ETAG, format!("\"{}\"", metadata.sha256))
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", metadata.name),
        );
    if range.is_some() {
        reply = reply.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{length}", end - 1),
        );
    }
    reply
        .body(Body::from_stream(ReaderStream::new(file.take(end - start))))
        .unwrap_or_else(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"))
}

fn byte_range(header: &str, length: u64) -> Option<(u64, u64)> {
    let (first, last) = header.strip_prefix("bytes=")?.split_once('-')?;
    if first.is_empty() {
        let suffix: u64 = last.parse().ok()?;
        return (suffix > 0 && length > 0).then(|| (length.saturating_sub(suffix), length));
    }
    let first = first.parse().ok()?;
    let end = if last.is_empty() {
        length
    } else {
        last.parse::<u64>().ok()?.saturating_add(1).min(length)
    };
    (first < end).then_some((first, end))
}
