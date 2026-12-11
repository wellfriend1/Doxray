//! Loopback, namespace-bound HTTP entry point for independent applications.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as RoutePath, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;

use super::*;

struct Host {
    config: PathBuf,
    namespace: String,
    cluster_id: String,
    operator: String,
    reader: Option<String>,
    requests: Arc<Semaphore>,
}

type Shared = Arc<Host>;

pub fn serve(
    config: &Path,
    address: SocketAddr,
    operator: &str,
    reader: Option<&str>,
) -> Result<()> {
    let token = |value: &str| {
        (32..=256).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
    };
    if !address.ip().is_loopback()
        || address.port() == 0
        || !token(operator)
        || reader.is_some_and(|reader| reader == operator || !token(reader))
    {
        return Err(invalid(
            "quorum HTTP requires loopback and distinct strong bearer tokens",
        ));
    }
    // Check the configuration without constructing a blocking client in an
    // async context. Each admitted operation creates its own coordinator.
    let config = config.canonicalize()?;
    let coordinator = Coordinator::open(&config)?;
    let maintenance = std::env::var_os("DOXRAY_QUORUM_MAINTENANCE_SECONDS")
        .map(|value| {
            value
                .to_str()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| (60..=86_400).contains(value))
                .ok_or_else(|| {
                    invalid("quorum maintenance interval must be between 60 and 86400 seconds")
                })
        })
        .transpose()?;
    let host = Arc::new(Host {
        config,
        namespace: coordinator.config.namespace.clone(),
        cluster_id: coordinator.config.cluster_id.clone(),
        operator: digest(format!("Bearer {operator}")),
        reader: reader.map(|reader| digest(format!("Bearer {reader}"))),
        requests: Arc::new(Semaphore::new(8)),
    });
    drop(coordinator);
    let router = Router::new()
        .route("/v1/batch/status", get(status))
        .route("/v1/batch/summary", get(summary))
        .route("/v1/batch/archives", get(archive_index))
        .route(
            "/v1/batch/partitions/{partition}/pdf/{occurrence}/plan",
            post(pdf_plan).get(pdf_status),
        )
        .route(
            "/v1/batch/partitions/{partition}/pdf/{occurrence}/windows/{window}",
            post(pdf_work).get(pdf_window),
        )
        .route("/v1/batch/publish", post(publish))
        .route("/v1/batch/work-next", post(work_next))
        .route("/v1/batch/partitions/{partition}/native", post(work))
        .route(
            "/v1/batch/partitions/{partition}/native/exceptions",
            get(exceptions),
        )
        .route(
            "/v1/batch/partitions/{partition}/native/artifacts/{artifact}",
            get(native_artifact),
        );
    #[cfg(feature = "providers")]
    let router = router
        .route("/v1/batch/scope", get(scope))
        .route("/v1/batch/usage", get(usage))
        .route("/v1/batch/partitions/{partition}/extraction", post(extract))
        .route(
            "/v1/batch/partitions/{partition}/extraction/fields/{occurrence}/{record}/{field}",
            get(extraction_field),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/ocr-layout/{occurrence}/{record}",
            get(extraction_ocr_layout_status),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/reviews",
            get(latest_extraction_review)
                .post(review_extraction)
                .layer(DefaultBodyLimit::max(256 << 10)),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/reviews/{revision}/artifacts/{artifact}",
            get(extraction_review_artifact),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/outbox",
            get(extraction_outbox),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/outbox/ack",
            post(acknowledge_extraction_outbox),
        )
        .route(
            "/v1/batch/partitions/{partition}/extraction/artifacts/{artifact}",
            get(extraction_artifact),
        );
    #[cfg(feature = "spill")]
    let router = router
        .route("/v1/batch/shuffle/plan", post(shuffle_plan))
        .route(
            "/v1/batch/shuffle/map/{node}/{side}/{partition}",
            post(shuffle_map),
        )
        .route(
            "/v1/batch/shuffle/reduce/{node}/{bucket}",
            post(shuffle_reduce),
        )
        .route(
            "/v1/batch/shuffle/layout/{node}/{bucket}",
            post(shuffle_layout),
        )
        .route(
            "/v1/batch/shuffle/piece/{node}/{bucket}/{piece}",
            post(shuffle_piece),
        )
        .route("/v1/batch/shuffle/publish", post(shuffle_publish))
        .route("/v1/batch/shuffle/index", get(shuffle_index))
        .route(
            "/v1/batch/shuffle/outputs/{node}/{bucket}/{kind}",
            get(shuffle_artifact),
        );
    let router = router
        .layer(DefaultBodyLimit::max(16 << 10))
        .layer(middleware::from_fn_with_state(host.clone(), authorize))
        .with_state(host.clone());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            let listener = tokio::net::TcpListener::bind(address).await?;
            if let Some(seconds) = maintenance {
                tokio::spawn(maintain_periodically(host, Duration::from_secs(seconds)));
            }
            axum::serve(listener, router).await
        })?;
    Ok(())
}

async fn maintain_periodically(host: Shared, interval: Duration) {
    let start = tokio::time::Instant::now() + interval;
    let mut timer = tokio::time::interval_at(start, interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut after = 0;
    let mut derived = super::MaintenanceCursor::default();
    loop {
        timer.tick().await;
        let result = blocking(host.clone(), move |coordinator| {
            let result = coordinator.maintain(after, 1)?;
            if result.next_after.is_none()
                && let Err(error) = coordinator.maintain_indexes()
            {
                eprintln!("doxray: quorum index maintenance deferred: {error}");
            }
            Ok(result.next_after.unwrap_or(0))
        })
        .await;
        if let Ok(next_after) = result {
            after = next_after;
        }
        let cursor = derived.clone();
        if let Ok(report) = blocking(host.clone(), move |coordinator| {
            coordinator.maintain_derived(cursor, 2)
        })
        .await
        {
            if report.deferred() != 0 {
                eprintln!(
                    "doxray: {} derived publications need maintenance retry",
                    report.deferred()
                );
            }
            derived = report.next.unwrap_or_default();
        }
    }
}

async fn authorize(State(host): State<Shared>, request: Request, next: Next) -> Response {
    let Some(hashed) = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|value| digest(value.as_bytes()))
    else {
        return problem(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let operator = bool::from(hashed.as_bytes().ct_eq(host.operator.as_bytes()));
    let reader = host
        .reader
        .as_ref()
        .is_some_and(|reader| bool::from(hashed.as_bytes().ct_eq(reader.as_bytes())));
    if !(operator || reader) {
        return problem(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if !operator
        && !matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        )
    {
        return problem(StatusCode::FORBIDDEN, "read_only");
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Deserialize)]
struct Page {
    after: Option<u64>,
    limit: Option<u64>,
}

async fn status(State(host): State<Shared>, Query(page): Query<Page>) -> Response {
    run(host, move |coordinator| {
        coordinator.status(page.after.unwrap_or(0), page.limit.unwrap_or(64))
    })
    .await
}

async fn publish(State(host): State<Shared>) -> Response {
    run(host, Coordinator::publish).await
}

async fn archive_index(State(host): State<Shared>) -> Response {
    download(host, "archive-inventory.jsonl".into(), |coordinator, _| {
        coordinator.open_archive_inventory()
    })
    .await
}

async fn pdf_plan(
    State(host): State<Shared>,
    RoutePath((partition, occurrence)): RoutePath<(u64, u64)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.plan_pdf_windows(partition, occurrence)
    })
    .await
}

async fn pdf_status(
    State(host): State<Shared>,
    RoutePath((partition, occurrence)): RoutePath<(u64, u64)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.pdf_window_status(partition, occurrence)
    })
    .await
}

async fn pdf_work(
    State(host): State<Shared>,
    RoutePath((partition, occurrence, window)): RoutePath<(u64, u64, usize)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.work_pdf_window(partition, occurrence, window)
    })
    .await
}

async fn pdf_window(
    State(host): State<Shared>,
    RoutePath((partition, occurrence, window)): RoutePath<(u64, u64, usize)>,
) -> Response {
    download(host, "pdf-window.json".into(), move |coordinator, _| {
        coordinator.open_pdf_window(partition, occurrence, window)
    })
    .await
}

async fn work_next(State(host): State<Shared>, Query(page): Query<Page>) -> Response {
    run(host, move |coordinator| {
        coordinator.work_next(page.after.unwrap_or(0), page.limit.unwrap_or(64))
    })
    .await
}

async fn work(State(host): State<Shared>, RoutePath(partition): RoutePath<u64>) -> Response {
    run(host, move |coordinator| coordinator.work(partition)).await
}

async fn summary(State(host): State<Shared>) -> Response {
    run(host, Coordinator::summary).await
}

async fn exceptions(State(host): State<Shared>, RoutePath(partition): RoutePath<u64>) -> Response {
    download(host, "exceptions.jsonl".into(), move |coordinator, _| {
        coordinator.exception_stream(partition)
    })
    .await
}

async fn native_artifact(
    State(host): State<Shared>,
    RoutePath((partition, name)): RoutePath<(u64, String)>,
) -> Response {
    download(host, name, move |coordinator, name| {
        coordinator.native_artifact(partition, name)
    })
    .await
}

#[cfg(feature = "providers")]
async fn scope(State(host): State<Shared>) -> Response {
    run(host, Coordinator::extraction_scope).await
}

#[cfg(feature = "providers")]
async fn usage(State(host): State<Shared>) -> Response {
    run(host, Coordinator::extraction_usage).await
}

#[cfg(feature = "providers")]
async fn extract(State(host): State<Shared>, RoutePath(partition): RoutePath<u64>) -> Response {
    run(host, move |coordinator| coordinator.extract(partition)).await
}

#[cfg(feature = "providers")]
async fn extraction_artifact(
    State(host): State<Shared>,
    RoutePath((partition, name)): RoutePath<(u64, String)>,
) -> Response {
    download(host, name, move |coordinator, name| {
        coordinator
            .open_extraction(partition, name)
            .map(|(_, file)| file)
    })
    .await
}

#[cfg(feature = "providers")]
async fn extraction_field(
    State(host): State<Shared>,
    RoutePath((partition, occurrence, record, field)): RoutePath<(u64, u64, usize, String)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.extraction_field(partition, occurrence, record, &field)
    }).await
}

#[cfg(feature = "providers")]
async fn extraction_ocr_layout_status(
    State(host): State<Shared>,
    RoutePath((partition, occurrence, record)): RoutePath<(u64, u64, usize)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.extraction_ocr_layout_status(partition, occurrence, record)
    })
    .await
}

#[cfg(feature = "providers")]
async fn latest_extraction_review(
    State(host): State<Shared>,
    RoutePath(partition): RoutePath<u64>,
) -> Response {
    run(host, move |coordinator| coordinator.latest_extraction_review(partition)).await
}

#[cfg(feature = "providers")]
async fn review_extraction(
    State(host): State<Shared>,
    RoutePath(partition): RoutePath<u64>,
    Json(review): Json<crate::extraction_review::Review>,
) -> Response {
    run(host, move |coordinator| coordinator.review_extraction(partition, review)).await
}

#[cfg(feature = "providers")]
async fn extraction_review_artifact(
    State(host): State<Shared>,
    RoutePath((partition, revision, name)): RoutePath<(u64, u64, String)>,
) -> Response {
    download(host, name, move |coordinator, name| {
        coordinator.open_extraction_review_artifact(partition, revision, name)
    })
    .await
}

#[cfg(feature = "providers")]
#[derive(Deserialize)]
struct ExtractionOutboxPage {
    subscriber: String,
    limit: Option<usize>,
}

#[cfg(feature = "providers")]
#[derive(Deserialize)]
struct ExtractionAck {
    subscriber: String,
    cursor: String,
}

#[cfg(feature = "providers")]
async fn extraction_outbox(
    State(host): State<Shared>,
    RoutePath(partition): RoutePath<u64>,
    axum::extract::Query(page): axum::extract::Query<ExtractionOutboxPage>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.extraction_outbox(partition, &page.subscriber, page.limit.unwrap_or(64))
    })
    .await
}

#[cfg(feature = "providers")]
async fn acknowledge_extraction_outbox(
    State(host): State<Shared>,
    RoutePath(partition): RoutePath<u64>,
    Json(ack): Json<ExtractionAck>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.acknowledge_extraction(partition, &ack.subscriber, &ack.cursor)
    })
    .await
}

#[cfg(feature = "spill")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShufflePlan {
    buckets: u64,
    scratch_bytes: u64,
}

#[cfg(feature = "spill")]
async fn shuffle_plan(State(host): State<Shared>, Json(plan): Json<ShufflePlan>) -> Response {
    run(host, move |coordinator| {
        coordinator.start_shuffle(plan.buckets, plan.scratch_bytes)
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_map(
    State(host): State<Shared>,
    RoutePath((node, side, partition)): RoutePath<(String, String, u64)>,
) -> Response {
    let right = match side.as_str() {
        "left" => false,
        "right" => true,
        _ => return problem(StatusCode::BAD_REQUEST, "invalid_side"),
    };
    run(host, move |coordinator| {
        coordinator.shuffle_map(&node, right, partition)
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_reduce(
    State(host): State<Shared>,
    RoutePath((node, bucket)): RoutePath<(String, u64)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.shuffle_reduce(&node, bucket)
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_layout(
    State(host): State<Shared>,
    RoutePath((node, bucket)): RoutePath<(String, u64)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.shuffle_layout(&node, bucket)
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_piece(
    State(host): State<Shared>,
    RoutePath((node, bucket, piece)): RoutePath<(String, u64, usize)>,
) -> Response {
    run(host, move |coordinator| {
        coordinator.shuffle_piece(&node, bucket, piece)
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_publish(State(host): State<Shared>) -> Response {
    run(host, Coordinator::publish_shuffle).await
}

#[cfg(feature = "spill")]
async fn shuffle_index(State(host): State<Shared>) -> Response {
    download(host, "buckets.jsonl".into(), |coordinator, _| {
        coordinator.open_shuffle_index()
    })
    .await
}

#[cfg(feature = "spill")]
async fn shuffle_artifact(
    State(host): State<Shared>,
    RoutePath((node, bucket, kind)): RoutePath<(String, u64, String)>,
) -> Response {
    if !matches!(kind.as_str(), "rows" | "lineage") {
        return problem(StatusCode::BAD_REQUEST, "invalid_shuffle_output");
    }
    let lineage = kind == "lineage";
    download(host, format!("{kind}.jsonl"), move |coordinator, _| {
        coordinator.open_shuffle_export(&node, bucket, lineage)
    })
    .await
}

async fn run<T: Serialize + Send + 'static>(
    host: Shared,
    operation: impl FnOnce(&Coordinator) -> Result<T> + Send + 'static,
) -> Response {
    match blocking(host, operation).await {
        Ok(result) => Json(serde_json::json!({"version":1,"result":result})).into_response(),
        Err(response) => response,
    }
}

async fn download(
    host: Shared,
    name: String,
    open: impl FnOnce(&Coordinator, &str) -> Result<File> + Send + 'static,
) -> Response {
    if name.is_empty()
        || name.len() > 80
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
    {
        return problem(StatusCode::BAD_REQUEST, "invalid_artifact_name");
    }
    let filename = name.clone();
    let Ok(permit) = host.requests.clone().try_acquire_owned() else {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "namespace_busy");
    };
    match execute(host, move |coordinator| {
        Ok((open(coordinator, &name)?, permit))
    })
    .await
    {
        Ok((file, permit)) => {
            let length = match file.metadata() {
                Ok(metadata) => metadata.len(),
                Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "artifact_unavailable"),
            };
            let stream = ReaderStream::new(StreamFile {
                file: tokio::fs::File::from_std(file),
                _permit: permit,
            });
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{filename}\""),
                    ),
                    (header::CONTENT_LENGTH, length.to_string()),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                ],
                Body::from_stream(stream),
            )
                .into_response()
        }
        Err(response) => response,
    }
}

async fn blocking<T: Send + 'static>(
    host: Shared,
    operation: impl FnOnce(&Coordinator) -> Result<T> + Send + 'static,
) -> std::result::Result<T, Response> {
    let Ok(permit) = host.requests.clone().try_acquire_owned() else {
        return Err(problem(StatusCode::SERVICE_UNAVAILABLE, "namespace_busy"));
    };
    execute(host, move |coordinator| {
        let _permit = permit;
        operation(coordinator)
    })
    .await
}

async fn execute<T: Send + 'static>(
    host: Shared,
    operation: impl FnOnce(&Coordinator) -> Result<T> + Send + 'static,
) -> std::result::Result<T, Response> {
    let result = tokio::task::spawn_blocking(move || {
        let coordinator = Coordinator::open(&host.config)?;
        if coordinator.config.namespace != host.namespace
            || coordinator.config.cluster_id != host.cluster_id
        {
            return Err(conflict(
                "HTTP service is bound to its startup namespace and cluster",
            ));
        }
        operation(&coordinator)
    })
    .await;
    match result {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(RunError::Invalid(detail))) => Err((StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"version":1,"error":{"code":"invalid_request","message":detail}}))).into_response()),
        Ok(Err(RunError::Conflict(detail))) => Err((StatusCode::CONFLICT,
            Json(serde_json::json!({"version":1,"error":{"code":"conflict","message":detail}}))).into_response()),
        Ok(Err(RunError::Io(error))) if error.kind() == io::ErrorKind::NotFound => Err(problem(StatusCode::NOT_FOUND, "not_found")),
        _ => Err(problem(StatusCode::SERVICE_UNAVAILABLE, "quorum_operation_unavailable")),
    }
}

struct StreamFile {
    file: tokio::fs::File,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl tokio::io::AsyncRead for StreamFile {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        tokio::io::AsyncRead::poll_read(
            std::pin::Pin::new(&mut self.get_mut().file),
            context,
            buffer,
        )
    }
}

fn problem(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(serde_json::json!({"version":1,"error":{"code":code}})),
    )
        .into_response()
}
