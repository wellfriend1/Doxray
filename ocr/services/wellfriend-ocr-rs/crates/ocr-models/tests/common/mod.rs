//! A scripted HTTP server on 127.0.0.1 for adapter contract tests: replies
//! are queued per (method, path) and every request is recorded.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use ocr_models::{ImageMediaType, ImagePart, ModelRequest, RecordingSleeper, Role};

pub const TRANSCRIBE_PROMPT_VERSION: &str = "transcribe-v2";

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(status: u16, value: serde_json::Value) -> Self {
        Reply {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: value.to_string().into_bytes(),
        }
    }
    /// A recorded fixture file from `tests/fixtures`.
    pub fn fixture(status: u16, text: &str) -> Self {
        let value: serde_json::Value = serde_json::from_str(text).expect("fixture is JSON");
        Self::json(status, value)
    }
    pub fn raw(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Reply {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        }
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

type Queues = HashMap<(String, String), VecDeque<Reply>>;

#[derive(Clone, Default)]
struct Shared {
    queues: Arc<Mutex<Queues>>,
    recorded: Arc<Mutex<Vec<Recorded>>>,
}

pub struct FixtureServer {
    pub base_url: String,
    shared: Shared,
}

async fn handle(State(shared): State<Shared>, req: Request) -> Response {
    let method = req.method().as_str().to_owned();
    let path = req.uri().path().to_owned();
    let query = req.uri().query().map(str::to_owned);
    let headers = req
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let body = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap_or_default()
        .to_vec();
    shared.recorded.lock().unwrap().push(Recorded {
        method: method.clone(),
        path: path.clone(),
        query,
        headers,
        body,
    });
    let reply = {
        let mut queues = shared.queues.lock().unwrap();
        queues.get_mut(&(method, path)).and_then(|q| {
            if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().cloned()
            }
        })
    };
    let reply = reply.unwrap_or_else(|| {
        Reply::json(
            404,
            serde_json::json!({"error": {"type": "not_found_error", "message": "no fixture"}}),
        )
    });
    let mut resp = Response::new(Body::from(reply.body));
    *resp.status_mut() = StatusCode::from_u16(reply.status).unwrap();
    for (k, v) in reply.headers {
        resp.headers_mut().append(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(&v).unwrap(),
        );
    }
    resp
}

impl FixtureServer {
    pub async fn start() -> Self {
        let shared = Shared::default();
        let app = axum::Router::new()
            .fallback(handle)
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FixtureServer {
            base_url: format!("http://{addr}"),
            shared,
        }
    }

    /// Queues replies for a method and path; the last one repeats.
    pub fn on(&self, method: &str, path: &str, replies: Vec<Reply>) {
        self.shared
            .queues
            .lock()
            .unwrap()
            .insert((method.to_owned(), path.to_owned()), replies.into());
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.shared.recorded.lock().unwrap().clone()
    }

    pub fn requests_to(&self, path: &str) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.path == path)
            .collect()
    }
}

pub fn jpeg(width: u32, height: u32) -> ImagePart {
    ImagePart::new(
        ImageMediaType::Jpeg,
        vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10],
        width,
        height,
    )
}

pub fn transcribe_request() -> ModelRequest {
    ModelRequest::new(
        Role::Transcribe,
        "Transcribe the page exactly.",
        TRANSCRIBE_PROMPT_VERSION,
    )
    .image(jpeg(1200, 1568))
    .text("Page 1 of 1.")
}

pub fn invoice_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "invoice_number": {"type": "string"},
            "total": {"type": "string", "pattern": "^[0-9]+\\.[0-9]{2}$"}
        },
        "required": ["invoice_number", "total"],
        "additionalProperties": false
    })
}

pub fn extract_request() -> ModelRequest {
    ModelRequest::new(Role::Extract, "Extract the invoice fields.", "extract-v1")
        .text("INVOICE INV-001 ... TOTAL 42.00")
        .with_schema("invoice", invoice_schema())
}

pub fn sleeper() -> Arc<RecordingSleeper> {
    Arc::new(RecordingSleeper::default())
}
