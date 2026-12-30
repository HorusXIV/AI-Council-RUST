//! Python module: `security/broker.py`.
//!
//! The only way from a sandbox to a model: one Unix socket per attempt, one upstream address, one operation.
//!
//! The API key stays in this process. A sandbox can do no more than ask an allowed model for a chat completion
//! within the budget of its own task.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs::Permissions;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use nix::errno::Errno;
use nix::sys::socket::{MsgFlags, recv};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::io::unix::AsyncFd;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::models::{Usage, now};
use crate::orchestrator::limiter::{SpeedLimiter, speed_of};

pub const MAX_BODY: usize = 24_000_000;
pub const MAX_UPSTREAM_FAILURES: i64 = 6;
pub const FIELDS: &[&str] = &[
    "model",
    "messages",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "temperature",
    "top_p",
    "max_tokens",
    "max_completion_tokens",
    "stream",
    "stop",
    "seed",
    "response_format",
    "reasoning_effort",
    "presence_penalty",
    "frequency_penalty",
];

/// One complete answer of a model, for the statistics.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub seconds: f64,
    pub first_token: f64,
    /// tokens per second
    pub speed: Option<f64>,
    pub in_flight: i64,
    pub usage: Usage,
}

/// Ends the request with an error that clients do not retry.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{reason}")]
pub struct Refused {
    pub reason: String,
    pub status: u16,
}

impl Refused {
    pub fn new(reason: impl Into<String>, status: u16) -> Self {
        Refused {
            reason: reason.into(),
            status,
        }
    }
}

/// What one attempt may use, and what it has used.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub task_id: String,
    pub attempt_id: String,
    pub max_requests: f64,
    pub max_tokens: f64,
    pub models: HashSet<String>,
    pub max_output: i64,
    pub usage: Usage,
    /// upstream failures in a row
    pub failures: i64,
    pub last_failure: String,
    pub exhausted: bool,
    pub retry_at: Option<f64>,
}

impl Grant {
    pub fn new(
        task_id: impl Into<String>,
        attempt_id: impl Into<String>,
        max_requests: f64,
        max_tokens: f64,
        models: HashSet<String>,
    ) -> Self {
        Grant {
            task_id: task_id.into(),
            attempt_id: attempt_id.into(),
            max_requests,
            max_tokens,
            models,
            max_output: 32_000,
            usage: Usage::default(),
            failures: 0,
            last_failure: String::new(),
            exhausted: false,
            retry_at: None,
        }
    }
}

pub type Gate = Rc<dyn Fn(&Grant) -> Option<String>>;
pub type OnAnswer = Rc<dyn Fn(&Grant, &Answer)>;

pub struct BrokerOptions {
    pub gate: Gate,
    pub on_answer: OnAnswer,
    pub read_timeout: f64,
}

impl Default for BrokerOptions {
    fn default() -> Self {
        BrokerOptions {
            gate: Rc::new(|_| None),
            on_answer: Rc::new(|_, _| {}),
            read_timeout: 300.0,
        }
    }
}

struct BrokerShared {
    url: String,
    api_key: String,
    limiter: Rc<SpeedLimiter>,
    gate: Gate,
    on_answer: OnAnswer,
    client: reqwest::Client,
}

struct ServerEntry {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    path: PathBuf,
}

pub struct Broker {
    shared: Rc<BrokerShared>,
    pub limiter: Rc<SpeedLimiter>,
    servers: RefCell<HashMap<String, ServerEntry>>,
}

type ResponseBody = UnsyncBoxBody<Bytes, std::io::Error>;
type HttpResponse = Response<ResponseBody>;
type Monitor = AsyncFd<std::os::unix::net::UnixStream>;

fn build_client(read_timeout: f64) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs_f64(15.0))
        .read_timeout(Duration::from_secs_f64(read_timeout))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("build the HTTP client")
}

impl Broker {
    pub fn new(
        base_url: &str,
        api_key: &str,
        limiter: Rc<SpeedLimiter>,
        options: BrokerOptions,
    ) -> Self {
        let BrokerOptions {
            gate,
            on_answer,
            read_timeout,
        } = options;
        let shared = Rc::new(BrokerShared {
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            api_key: api_key.to_string(),
            limiter: limiter.clone(),
            gate,
            on_answer,
            client: build_client(read_timeout),
        });
        Broker {
            shared,
            limiter,
            servers: RefCell::new(HashMap::new()),
        }
    }

    pub async fn open(&self, grant: Rc<RefCell<Grant>>, path: &Path) -> std::io::Result<()> {
        let text = path.to_string_lossy();
        if text.chars().count() > 100 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("socket path is too long: {text}"),
            ));
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, Permissions::from_mode(0o600))?;

        let cancel = CancellationToken::new();
        let server_cancel = cancel.clone();
        let shared = self.shared.clone();
        let grant_for_server = grant.clone();
        let task = tokio::task::spawn_local(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = server_cancel.cancelled() => break,
                    result = listener.accept() => result,
                };
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(_) => {
                        if server_cancel.is_cancelled() {
                            break;
                        }
                        tokio::select! {
                            _ = server_cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                        }
                        continue;
                    }
                };
                let std_stream = match stream.into_std() {
                    Ok(stream) => stream,
                    Err(_) => continue,
                };
                let monitor = match std_stream.try_clone() {
                    Ok(clone) => {
                        let _ = clone.set_nonblocking(true);
                        // SAFETY: `clone` owns a valid socket fd for as long as the
                        // AsyncFd lives, and it is never closed or replaced.
                        unsafe { AsyncFd::register(clone).ok() }
                    }
                    Err(_) => None,
                };
                let stream = match UnixStream::from_std(std_stream) {
                    Ok(stream) => stream,
                    Err(_) => continue,
                };
                let connection_cancel = server_cancel.child_token();
                let monitor_slot = Rc::new(RefCell::new(monitor));
                {
                    let shared = shared.clone();
                    let grant = grant_for_server.clone();
                    let cancel = connection_cancel.clone();
                    tokio::task::spawn_local(async move {
                        let service_shared = shared.clone();
                        let service_grant = grant.clone();
                        let service_cancel = cancel.clone();
                        let service_monitor = monitor_slot.clone();
                        let service = service_fn(move |request: Request<Incoming>| {
                            handle_request(
                                service_shared.clone(),
                                service_grant.clone(),
                                request,
                                service_monitor.clone(),
                                service_cancel.clone(),
                            )
                        });
                        let mut builder =
                            hyper::server::conn::http1::Builder::new();
                        builder.timer(hyper_util::rt::TokioTimer::new());
                        builder.header_read_timeout(Duration::from_secs(60));
                        let connection =
                            builder.serve_connection(TokioIo::new(stream), service);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {}
                            _ = connection => {}
                        }
                    });
                }
            }
        });
        self.servers.borrow_mut().insert(
            grant.borrow().attempt_id.clone(),
            ServerEntry {
                cancel,
                task,
                path: path.to_path_buf(),
            },
        );
        Ok(())
    }

    pub async fn close(&self, attempt_id: &str) {
        let entry = self.servers.borrow_mut().remove(attempt_id);
        if let Some(entry) = entry {
            entry.cancel.cancel();
            let _ = entry.task.await;
            match std::fs::remove_file(&entry.path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {}
            }
        }
    }

    pub async fn aclose(&self) {
        let attempts: Vec<String> = self.servers.borrow().keys().cloned().collect();
        for attempt in attempts {
            self.close(&attempt).await;
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                value != 0
            } else if let Some(value) = number.as_u64() {
                value != 0
            } else {
                number.as_f64().map(|value| value != 0.0).unwrap_or(true)
            }
        }
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        other => compat::json_dumps(other),
    }
}

fn python_repr(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(value)) => compat::repr_str(value),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => compat::json_dumps(other),
    }
}

fn error_payload(message: &str, kind: &str) -> Value {
    json!({"error": {"message": message, "type": kind}})
}

fn refused_payload(refused: &Refused) -> Value {
    error_payload(&format!("AI-Council: {}", refused.reason), "council_refused")
}

fn json_response(status: u16, payload: &Value) -> HttpResponse {
    let body = compat::json_dumps(payload).into_bytes();
    let length = body.len();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("content-length", length.to_string())
        .header("connection", "close")
        .body(
            Full::new(Bytes::from(body))
                .map_err(|never: Infallible| match never {})
                .boxed_unsync(),
        )
        .expect("valid response")
}

fn empty_response(status: u16) -> HttpResponse {
    Response::builder()
        .status(status)
        .header("content-length", "0")
        .header("connection", "close")
        .body(
            Full::new(Bytes::new())
                .map_err(|never: Infallible| match never {})
                .boxed_unsync(),
        )
        .expect("valid response")
}

fn check(
    shared: &BrokerShared,
    grant: &Rc<RefCell<Grant>>,
    body: &[u8],
) -> Result<Value, Refused> {
    {
        let current = grant.borrow();
        if let Some(reason) = (shared.gate)(&current) {
            return Err(Refused::new(reason, 403));
        }
    }
    {
        let mut current = grant.borrow_mut();
        if current.usage.requests as f64 >= current.max_requests
            || current.usage.total() as f64 >= current.max_tokens
        {
            current.exhausted = true;
            return Err(Refused::new(
                "the inference budget of this task is used up",
                403,
            ));
        }
        if current.failures >= MAX_UPSTREAM_FAILURES {
            return Err(Refused::new("the model service is unavailable", 403));
        }
    }
    let raw: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return Err(Refused::new("the body must be a JSON object", 400)),
    };
    let Value::Object(raw) = raw else {
        return Err(Refused::new("the body must be a JSON object", 400));
    };
    let mut payload = Map::new();
    for (key, value) in raw {
        if FIELDS.contains(&key.as_str()) {
            payload.insert(key, value);
        }
    }
    let model = payload.get("model");
    let allowed = model
        .and_then(Value::as_str)
        .map(|model| grant.borrow().models.contains(model))
        .unwrap_or(false);
    if !allowed {
        return Err(Refused::new(
            format!(
                "model {} is not allowed for this agent",
                python_repr(model)
            ),
            403,
        ));
    }
    let Some(Value::Array(messages)) = payload.get("messages") else {
        return Err(Refused::new("messages must be a list", 400));
    };
    for message in messages {
        let parts = message.as_object().and_then(|message| message.get("content"));
        let Some(Value::Array(parts)) = parts else {
            continue;
        };
        for part in parts {
            let image_url = part.as_object().and_then(|part| part.get("image_url"));
            let url = match image_url {
                Some(Value::Object(value)) => value.get("url"),
                Some(Value::Null) | None => None,
                Some(other) => Some(other),
            };
            let Some(url) = url else { continue };
            if matches!(url, Value::Null) {
                continue;
            }
            if !python_str(url).starts_with("data:") {
                return Err(Refused::new("images must be embedded, not linked", 400));
            }
        }
    }
    let completion = payload.remove("max_completion_tokens");
    let wanted = match completion {
        Some(value) if truthy(&value) => Some(value),
        _ => payload.get("max_tokens").cloned(),
    };
    let max_output = grant.borrow().max_output;
    let capped = match wanted {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_u64().map(|value| value.min(max_output as u64) as i64))
            .map(|value| value.min(max_output)),
        Some(Value::Bool(value)) => Some(if value { 1 } else { 0 }.min(max_output)),
        _ => None,
    };
    payload.insert(
        "max_tokens".to_string(),
        json!(capped.unwrap_or(max_output)),
    );
    if payload.get("stream").map(truthy).unwrap_or(false) {
        payload.insert(
            "stream_options".to_string(),
            json!({"include_usage": true}),
        );
    }
    Ok(Value::Object(payload))
}

async fn handle_request(
    shared: Rc<BrokerShared>,
    grant: Rc<RefCell<Grant>>,
    request: Request<Incoming>,
    monitor_slot: Rc<RefCell<Option<Monitor>>>,
    cancel: CancellationToken,
) -> Result<HttpResponse, Infallible> {
    let (parts, mut incoming) = request.into_parts();
    let method = parts.method;
    let target = parts.uri.to_string();
    let mut body = Vec::new();
    loop {
        let frame = match tokio::time::timeout(
            Duration::from_secs(60),
            incoming.frame(),
        )
        .await
        {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) => break,
            Ok(Some(Err(_))) => return Ok(empty_response(400)),
            Err(_) => return Ok(empty_response(408)),
        };
        if let Ok(data) = frame.into_data() {
            if body.len() + data.len() > MAX_BODY {
                return Ok(json_response(
                    413,
                    &refused_payload(&Refused::new("request too large", 413)),
                ));
            }
            body.extend_from_slice(&data);
        }
    }
    if method == Method::GET && target == "/v1/models" {
        let mut models: Vec<String> = grant.borrow().models.iter().cloned().collect();
        models.sort();
        let data: Vec<Value> = models
            .into_iter()
            .map(|model| json!({"id": model, "object": "model"}))
            .collect();
        return Ok(json_response(
            200,
            &json!({"object": "list", "data": data}),
        ));
    }
    if method != Method::POST || target != "/v1/chat/completions" {
        return Ok(json_response(
            404,
            &refused_payload(&Refused::new(
                "only POST /v1/chat/completions is available",
                404,
            )),
        ));
    }
    let payload = match check(&shared, &grant, &body) {
        Ok(payload) => payload,
        Err(refused) => return Ok(json_response(refused.status, &refused_payload(&refused))),
    };

    let client_gone = CancellationToken::new();
    let forward_cancel = cancel.child_token();
    let monitor_cancel = CancellationToken::new();
    let monitor_abort = if let Some(monitor) = monitor_slot.borrow_mut().take() {
        let gone = client_gone.clone();
        let forward = forward_cancel.clone();
        let stop = monitor_cancel.clone();
        let attempt = cancel.clone();
        let handle = tokio::task::spawn_local(async move {
            let mut byte = [0u8; 1];
            loop {
                let ready = tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = attempt.cancelled() => break,
                    result = monitor.readable() => result,
                };
                match ready {
                    Ok(mut guard) => {
                        let fd = guard.get_ref().as_raw_fd();
                        match recv(
                            fd,
                            &mut byte,
                            MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT,
                        ) {
                            Ok(_) => {
                                gone.cancel();
                                forward.cancel();
                                break;
                            }
                            Err(Errno::EAGAIN) => {
                                guard.clear_ready();
                            }
                            Err(_) => {
                                gone.cancel();
                                forward.cancel();
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        gone.cancel();
                        forward.cancel();
                        break;
                    }
                }
            }
        });
        Some(handle.abort_handle())
    } else {
        None
    };

    let (start_tx, mut start_rx) = oneshot::channel();
    let (chunk_tx, chunk_rx) = mpsc::channel::<Bytes>(1);
    let finished = Arc::new(AtomicBool::new(false));
    let task = tokio::task::spawn_local(forward(
        shared.clone(),
        grant.clone(),
        payload,
        Some(start_tx),
        chunk_tx,
        finished.clone(),
        forward_cancel.clone(),
    ));
    let outcome = tokio::select! {
        biased;
        _ = client_gone.cancelled() => None,
        result = &mut start_rx => Some(result),
    };
    match outcome {
        None => {
            forward_cancel.cancel();
            let _ = task.await;
            monitor_cancel.cancel();
            if let Some(handle) = &monitor_abort {
                handle.abort();
            }
            Ok(empty_response(499))
        }
        Some(Ok(Start::Reply { status, payload })) => {
            let _ = task.await;
            monitor_cancel.cancel();
            if let Some(handle) = &monitor_abort {
                handle.abort();
            }
            Ok(json_response(status, &payload))
        }
        Some(Ok(Start::Stream { content_type })) => {
            let body = ChannelBody {
                rx: chunk_rx,
                finished,
                cancel: forward_cancel,
                monitor_cancel,
                monitor_abort,
            };
            let response = Response::builder()
                .status(200)
                .header("content-type", content_type)
                .header("connection", "close")
                .body(body.boxed_unsync())
                .expect("valid response");
            drop(task);
            Ok(response)
        }
        Some(Err(_)) => {
            let _ = task.await;
            monitor_cancel.cancel();
            if let Some(handle) = &monitor_abort {
                handle.abort();
            }
            Ok(empty_response(499))
        }
    }
}

enum Start {
    Reply { status: u16, payload: Value },
    Stream { content_type: String },
}

struct ChannelBody {
    rx: mpsc::Receiver<Bytes>,
    /// set only after a complete answer; a channel that closes without it was cut off
    finished: Arc<AtomicBool>,
    cancel: CancellationToken,
    monitor_cancel: CancellationToken,
    monitor_abort: Option<AbortHandle>,
}

impl Drop for ChannelBody {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.monitor_cancel.cancel();
        if let Some(handle) = &self.monitor_abort {
            handle.abort();
        }
    }
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) if self.finished.load(Ordering::Acquire) => Poll::Ready(None),
            Poll::Ready(None) => Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the model service did not finish its answer",
            )))),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct UsageGuard {
    grant: Rc<RefCell<Grant>>,
    meter: Rc<RefCell<Meter>>,
}

impl Drop for UsageGuard {
    fn drop(&mut self) {
        let used = self.meter.borrow_mut().usage();
        let mut grant = self.grant.borrow_mut();
        let current = grant.usage.clone();
        grant.usage = current + used;
    }
}

fn send_start(sender: &mut Option<oneshot::Sender<Start>>, start: Start) {
    if let Some(sender) = sender.take() {
        let _ = sender.send(start);
    }
}

fn failure(
    shared: &BrokerShared,
    grant: &Rc<RefCell<Grant>>,
    detail: String,
    retry_after: Option<f64>,
) {
    {
        let mut current = grant.borrow_mut();
        current.failures += 1;
        current.last_failure = detail;
    }
    shared.limiter.congested(retry_after);
}

fn reqwest_error_name(error: &reqwest::Error) -> &'static str {
    if error.is_connect() && error.is_timeout() {
        "ConnectTimeout"
    } else if error.is_connect() {
        "ConnectError"
    } else if error.is_timeout() {
        "ReadTimeout"
    } else if error.is_body() || error.is_decode() {
        "ReadError"
    } else if error.is_request() {
        "RemoteProtocolError"
    } else {
        "HTTPError"
    }
}

fn retry_after_seconds(value: &str) -> Option<f64> {
    if value.is_empty() {
        return None;
    }
    let digits = value.replacen('.', "", 1);
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    value.parse::<f64>().ok()
}

/// The start of an upstream error. The service may quote the key, so it is removed before the text is cut.
fn error_text(body: &[u8], api_key: &str) -> String {
    let mut text = String::from_utf8_lossy(body).into_owned();
    if !api_key.is_empty() {
        text = text.replace(api_key, "[API key]");
    }
    String::from_utf8_lossy(&text.as_bytes()[..text.len().min(2000)]).into_owned()
}

async fn forward(
    shared: Rc<BrokerShared>,
    grant: Rc<RefCell<Grant>>,
    payload: Value,
    mut start_tx: Option<oneshot::Sender<Start>>,
    chunk_tx: mpsc::Sender<Bytes>,
    finished: Arc<AtomicBool>,
    cancel: CancellationToken,
) {
    let limiter = shared.limiter.clone();
    let slot = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        slot = limiter.slot() => slot,
    };
    let reason = {
        let current = grant.borrow();
        (shared.gate)(&current)
    };
    if let Some(reason) = reason {
        let refused = Refused::new(reason, 403);
        send_start(
            &mut start_tx,
            Start::Reply {
                status: refused.status,
                payload: refused_payload(&refused),
            },
        );
        return;
    }
    let prompt_chars = compat::json_dumps(
        payload.get("messages").unwrap_or(&Value::Null),
    )
    .len();
    let meter = Rc::new(RefCell::new(Meter::new(prompt_chars)));
    let usage_guard = UsageGuard {
        grant: grant.clone(),
        meter: meter.clone(),
    };
    grant.borrow_mut().usage.requests += 1;
    let started = Instant::now();
    let others = limiter.in_flight();
    let request = shared
        .client
        .post(&shared.url)
        .bearer_auth(&shared.api_key)
        .json(&payload)
        .send();
    let sent = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = request => result,
    };
    let mut response = match sent {
        Ok(response) => response,
        Err(error) => {
            let detail = format!(
                "{} from the model service",
                reqwest_error_name(&error)
            );
            failure(&shared, &grant, detail, None);
            meter.borrow_mut().nothing();
            send_start(
                &mut start_tx,
                Start::Reply {
                    status: 503,
                    payload: error_payload(
                        "the model service did not answer",
                        "unavailable",
                    ),
                },
            );
            return;
        }
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if status != 200 {
        let bytes = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = response.bytes() => result,
        };
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                let detail = format!(
                    "{} from the model service",
                    reqwest_error_name(&error)
                );
                failure(&shared, &grant, detail, None);
                meter.borrow_mut().nothing();
                send_start(
                    &mut start_tx,
                    Start::Reply {
                        status: 503,
                        payload: error_payload(
                            "the model service did not answer",
                            "unavailable",
                        ),
                    },
                );
                return;
            }
        };
        let text = error_text(&bytes, &shared.api_key);
        if status == 401 || status == 403 {
            {
                let mut current = grant.borrow_mut();
                current.failures = MAX_UPSTREAM_FAILURES;
                current.last_failure =
                    "the model service rejected the API key".to_string();
            }
            let refused = Refused::new(
                "the model service rejected the API key",
                403,
            );
            send_start(
                &mut start_tx,
                Start::Reply {
                    status: refused.status,
                    payload: refused_payload(&refused),
                },
            );
            return;
        }
        if status == 429 || status >= 500 || (300..400).contains(&status) {
            let seconds = retry_after_seconds(&retry_after);
            failure(
                &shared,
                &grant,
                format!("HTTP {status} from the model service"),
                seconds,
            );
            if let Some(seconds) = seconds {
                if seconds != 0.0 {
                    grant.borrow_mut().retry_at = Some(now() + seconds);
                }
            }
            let message: String = text.chars().take(500).collect();
            send_start(
                &mut start_tx,
                Start::Reply {
                    status: if status == 429 { 429 } else { 503 },
                    payload: error_payload(&message, "unavailable"),
                },
            );
            meter.borrow_mut().nothing();
            return;
        }
        send_start(
            &mut start_tx,
            Start::Reply {
                status,
                payload: error_payload(&text, "upstream"),
            },
        );
        meter.borrow_mut().nothing();
        return;
    }
    let mut begun = false;
    let mut first_token = 0.0;
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = response.chunk() => result,
        };
        match next {
            Ok(Some(bytes)) => {
                if !begun {
                    first_token = started.elapsed().as_secs_f64();
                    send_start(
                        &mut start_tx,
                        Start::Stream {
                            content_type: content_type.clone(),
                        },
                    );
                    begun = true;
                }
                meter.borrow_mut().feed(&bytes);
                let sent = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    result = chunk_tx.send(bytes) => result,
                };
                if sent.is_err() {
                    return;
                }
            }
            Ok(None) => {
                if !begun {
                    send_start(
                        &mut start_tx,
                        Start::Stream { content_type },
                    );
                }
                break;
            }
            Err(error) => {
                let detail = format!(
                    "{} from the model service",
                    reqwest_error_name(&error)
                );
                failure(&shared, &grant, detail, None);
                meter.borrow_mut().nothing();
                if !begun {
                    send_start(
                        &mut start_tx,
                        Start::Reply {
                            status: 503,
                            payload: error_payload(
                                "the model service did not answer",
                                "unavailable",
                            ),
                        },
                    );
                }
                return;
            }
        }
    }
    {
        let mut current = grant.borrow_mut();
        current.failures = 0;
        current.last_failure.clear();
    }
    let seconds = started.elapsed().as_secs_f64();
    let used = meter.borrow_mut().usage();
    let stream = payload.get("stream").map(truthy).unwrap_or(false);
    let exact = stream && meter.borrow().exact();
    let speed = if exact {
        speed_of(first_token, seconds, used.output_tokens)
    } else {
        None
    };
    let most = others.max(limiter.in_flight());
    limiter.answered(speed, most, seconds);
    {
        let current = grant.borrow();
        (shared.on_answer)(
            &current,
            &Answer {
                seconds,
                first_token,
                speed,
                in_flight: most,
                usage: used.clone(),
            },
        );
    }
    drop(usage_guard);
    drop(slot);
    finished.store(true, Ordering::Release);
    drop(chunk_tx);
}

/// Token counts as reported by the service, or a rough estimate if the stream ended without a report.
struct Meter {
    prompt_chars: i64,
    received: i64,
    buffer: Vec<u8>,
    reported: Option<Usage>,
}

impl Meter {
    fn new(prompt_chars: usize) -> Self {
        Meter {
            prompt_chars: prompt_chars as i64,
            received: 0,
            buffer: Vec::new(),
            reported: None,
        }
    }

    fn exact(&self) -> bool {
        self.reported.is_some()
    }

    fn nothing(&mut self) {
        if self.reported.is_none() && self.received == 0 {
            self.reported = Some(Usage::default());
        }
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.received += chunk.len() as i64;
        let mut combined = std::mem::take(&mut self.buffer);
        combined.extend_from_slice(chunk);
        let mut parts: Vec<&[u8]> =
            combined.split(|byte| *byte == b'\n').collect();
        let remainder = parts.pop().unwrap_or(&[]).to_vec();
        for line in parts {
            self.parse(line);
        }
        self.buffer = remainder;
    }

    fn parse(&mut self, line: &[u8]) {
        if !line.windows(7).any(|window| window == b"\"usage\"") {
            return;
        }
        let line = line.strip_prefix(b"data:").unwrap_or(line);
        let Ok(parsed) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(object) = parsed.as_object() else {
            return;
        };
        let Some(found) = object.get("usage") else {
            return;
        };
        if !truthy(found) {
            return;
        }
        let Some(found) = found.as_object() else {
            return;
        };
        let Some(input) = python_int(found.get("prompt_tokens")) else {
            return;
        };
        let Some(output) = python_int(found.get("completion_tokens")) else {
            return;
        };
        self.reported = Some(Usage {
            requests: 0,
            input_tokens: input,
            output_tokens: output,
        });
    }

    fn usage(&mut self) -> Usage {
        let buffered = std::mem::take(&mut self.buffer);
        self.parse(&buffered);
        self.buffer = buffered;
        if let Some(reported) = &self.reported {
            return reported.clone();
        }
        Usage {
            requests: 0,
            input_tokens: self.prompt_chars / 4,
            output_tokens: self.received / 200,
        }
    }
}

fn python_int(value: Option<&Value>) -> Option<i64> {
    let Some(value) = value else {
        return Some(0);
    };
    if !truthy(value) {
        return Some(0);
    }
    match value {
        Value::Bool(value) => Some(if *value { 1 } else { 0 }),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| {
                number
                    .as_u64()
                    .and_then(|value| i64::try_from(value).ok())
            })
            .or_else(|| number.as_f64().map(|value| value.trunc() as i64)),
        Value::String(value) => value.trim().parse::<i64>().ok(),
        _ => None,
    }
}
