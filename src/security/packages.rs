//! Python module: `security/packages.py`.
//!
//! The second way out of a sandbox: downloads from the official registries of packages, and nothing else.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::StreamExt;
use hyper::body::{Body as HyperBody, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tokio::task::AbortHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;

use crate::config::{deserialize_bool, deserialize_string_list, deserialize_table};
use crate::security::cache::{
    Body, Cache, Headers, HttpRequest, HttpResponse, Transport, TransportError, bytes_body,
    empty_body,
};

pub const SOCKET: &str = "packages.sock";
pub const CERTIFICATE: &str = "registries.pem";
pub const FOR_JAVA: &str = "cacerts"; // in the folder of a way
pub const MAX_PATH: usize = 1000;
pub const CONNECT_TIMEOUT: f64 = 20.0;
pub const IDLE_TIMEOUT: f64 = 120.0;

const ASKED: &[&str] = &[
    "accept",
    "accept-encoding",
    "cache-control",
    "range",
    "if-none-match",
    "if-modified-since",
];
const ANSWERED: &[&str] = &[
    "content-type",
    "content-length",
    "content-encoding",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
    "cache-control",
    "location",
];

/// From where agents and checks may download dependencies. Nothing else of the internet can be reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Registries {
    pub enabled: bool,
    pub hosts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistriesRaw {
    #[serde(default, deserialize_with = "deserialize_bool")]
    enabled: bool,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    hosts: Vec<String>,
}

impl<'de> Deserialize<'de> for Registries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: RegistriesRaw = deserialize_table(deserializer, "Registries")?;
        Ok(Self {
            enabled: raw.enabled,
            hosts: raw.hosts,
        })
    }
}

impl Default for Registries {
    fn default() -> Self {
        Self {
            enabled: false,
            hosts: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PackagesError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Certificates(#[from] rcgen::Error),
    #[error("{0}")]
    Tls(#[from] rustls::Error),
    #[error("{0}")]
    Http(String),
}

struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// For one sandbox. `folder` has the socket and the certificate; None if downloads are switched off.
pub struct Way {
    pub folder: Option<PathBuf>,
    /// Registries that did not answer, such as without internet.
    pub unreachable: Rc<RefCell<HashSet<String>>>,
    _guard: Option<WayGuard>,
}

impl Way {
    pub fn unreachable(&self) -> HashSet<String> {
        self.unreachable.borrow().clone()
    }
}

struct WayGuard {
    _folder: tempfile::TempDir,
    cancel: CancellationToken,
    listener: AbortHandle,
    connections: Rc<RefCell<Vec<AbortHandle>>>,
}

impl Drop for WayGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.listener.abort();
        for handle in self.connections.borrow().iter() {
            handle.abort();
        }
    }
}

struct TlsState {
    acceptor: TlsAcceptor,
    public: HashMap<String, Vec<u8>>,
}

/// `kept` is a folder for what was downloaded; `transport` is for tests.
pub struct Packages {
    pub registries: Registries,
    transport: Option<Rc<dyn Transport>>,
    kept: Option<PathBuf>,
    once: Mutex<Option<TlsState>>,
}

/// The real transport: asks the registry with reqwest.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    #[allow(deprecated)]
    pub fn new() -> Result<Self, PackagesError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent(concat!("ai-council/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs_f64(CONNECT_TIMEOUT))
            .read_timeout(Duration::from_secs_f64(IDLE_TIMEOUT))
            .build()
            .map_err(|error| PackagesError::Http(error.to_string()))?;
        Ok(Self { client })
    }

    pub fn with_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

#[async_trait(?Send)]
impl Transport for ReqwestTransport {
    async fn handle_async_request(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| TransportError::new(error.to_string()))?;
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in request.headers.items() {
            let value = reqwest::header::HeaderValue::from_bytes(&header_bytes(value))
                .map_err(|error| TransportError::new(error.to_string()))?;
            builder = builder.header(name, value);
        }
        let answer = builder
            .send()
            .await
            .map_err(|error| TransportError::new(error.to_string()))?;
        let status = answer.status().as_u16();
        let mut headers = Headers::new();
        for (name, value) in answer.headers() {
            let value = latin1(value.as_bytes());
            headers.append(name.as_str(), &value);
        }
        let body = answer
            .bytes_stream()
            .map(|result| result.map_err(|error| TransportError::new(error.to_string())));
        Ok(HttpResponse {
            status,
            headers,
            body: Box::pin(body),
        })
    }
}

impl Packages {
    pub fn new(
        registries: Registries,
        transport: Option<Rc<dyn Transport>>,
        kept: Option<PathBuf>,
    ) -> Self {
        Self {
            registries,
            transport,
            kept,
            once: Mutex::new(None),
        }
    }

    /// Open as long as the sandbox runs.
    pub async fn way(&self) -> Result<Way, PackagesError> {
        if !self.registries.enabled {
            return Ok(Way {
                folder: None,
                unreachable: Rc::new(RefCell::new(HashSet::new())),
                _guard: None,
            });
        }
        let (acceptor, public) = {
            let mut guard = self.once.lock().await;
            if guard.is_none() {
                let (acceptor, public) = certificates(&self.registries.hosts).await?;
                *guard = Some(TlsState { acceptor, public });
            }
            let state = guard.as_ref().expect("certificate state");
            (state.acceptor.clone(), state.public.clone())
        };
        let folder = tempfile::Builder::new().prefix("aic-").tempdir()?;
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700))?;
        for (name, content) in &public {
            fs::write(folder.path().join(name), content)?;
        }
        let base: Rc<dyn Transport> = match &self.transport {
            Some(transport) => transport.clone(),
            None => Rc::new(ReqwestTransport::new()?),
        };
        let transport: Rc<dyn Transport> = match &self.kept {
            Some(folder) => Rc::new(Cache::new(folder.clone(), base, None)),
            None => base,
        };
        let unreachable = Rc::new(RefCell::new(HashSet::new()));
        let connections = Rc::new(RefCell::new(Vec::new()));
        let state = WayState {
            unreachable: unreachable.clone(),
            transport,
            hosts: Rc::new(self.registries.hosts.clone()),
            tls: acceptor,
            handles: connections.clone(),
        };
        let listener = UnixListener::bind(folder.path().join(SOCKET))?;
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let accept_state = state.clone();
        let accept = tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let state = accept_state.clone();
                        let token = token.clone();
                        let connection = tokio::task::spawn_local(async move {
                            tokio::select! {
                                _ = token.cancelled() => {}
                                _ = serve_plain(stream, state) => {}
                            }
                        });
                        accept_state
                            .handles
                            .borrow_mut()
                            .push(connection.abort_handle());
                    }
                }
            }
        });
        let listener_abort = accept.abort_handle();
        Ok(Way {
            folder: Some(folder.path().to_path_buf()),
            unreachable,
            _guard: Some(WayGuard {
                _folder: folder,
                cancel,
                listener: listener_abort,
                connections,
            }),
        })
    }
}

#[derive(Clone)]
struct WayState {
    unreachable: Rc<RefCell<HashSet<String>>>,
    transport: Rc<dyn Transport>,
    hosts: Rc<Vec<String>>,
    tls: TlsAcceptor,
    handles: Rc<RefCell<Vec<AbortHandle>>>,
}

/// Lets hyper see a valid target for every request, so that an address such as `file:///etc/passwd` is refused by
/// the rules of the office instead of the parser of HTTP. After CONNECT the bytes belong to TLS and pass unchanged.
struct SanitizingIo<S> {
    inner: S,
    raw: Vec<u8>,
    ready: Vec<u8>,
    ready_at: usize,
    passthrough: bool,
    eof: bool,
}

impl<S> SanitizingIo<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            raw: Vec::new(),
            ready: Vec::new(),
            ready_at: 0,
            passthrough: false,
            eof: false,
        }
    }

    fn process_lines(&mut self) {
        if self.passthrough {
            if !self.raw.is_empty() {
                self.ready.append(&mut self.raw);
            }
            return;
        }
        while let Some(at) = self.raw.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.raw.drain(..=at).collect();
            let (out, connect) = sanitize_line(&line);
            self.ready.extend_from_slice(&out);
            if connect {
                self.passthrough = true;
                if !self.raw.is_empty() {
                    self.ready.append(&mut self.raw);
                }
                return;
            }
        }
    }
}

fn sanitize_line(line: &[u8]) -> (Vec<u8>, bool) {
    let content_end = if line.ends_with(b"\r\n") {
        line.len() - 2
    } else if line.ends_with(b"\n") {
        line.len() - 1
    } else {
        line.len()
    };
    let content = &line[..content_end];
    let ending = &line[content_end..];
    let mut parts = content.split(|byte| *byte == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return (line.to_vec(), false);
    };
    if method.is_empty() || target.is_empty() || !version.starts_with(b"HTTP/") {
        return (line.to_vec(), false);
    }
    let connect = method == b"CONNECT";
    let valid = std::str::from_utf8(target)
        .ok()
        .and_then(|target| target.parse::<hyper::Uri>().ok())
        .is_some();
    if valid {
        if target.contains(&b'#') {
            let mut out = Vec::with_capacity(line.len());
            out.extend_from_slice(method);
            out.push(b' ');
            out.extend(
                target
                    .iter()
                    .map(|byte| if *byte == b'#' { b'?' } else { *byte }),
            );
            out.push(b' ');
            out.extend_from_slice(version);
            out.extend_from_slice(ending);
            return (out, connect);
        }
        return (line.to_vec(), connect);
    }
    let mut out = Vec::with_capacity(line.len() + 32);
    out.extend_from_slice(method);
    out.push(b' ');
    out.extend_from_slice(b"http://unparsable.invalid/");
    out.push(b' ');
    out.extend_from_slice(version);
    out.extend_from_slice(ending);
    (out, connect)
}

impl<S: AsyncRead + Unpin> AsyncRead for SanitizingIo<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            if this.ready_at < this.ready.len() {
                let available = &this.ready[this.ready_at..];
                let take = available.len().min(buf.remaining());
                buf.put_slice(&available[..take]);
                this.ready_at += take;
                if this.ready_at == this.ready.len() {
                    this.ready.clear();
                    this.ready_at = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if this.eof {
                return Poll::Ready(Ok(()));
            }
            if this.passthrough {
                if !this.raw.is_empty() {
                    let take = this.raw.len().min(buf.remaining());
                    buf.put_slice(&this.raw[..take]);
                    this.raw.drain(..take);
                    return Poll::Ready(Ok(()));
                }
                return Pin::new(&mut this.inner).poll_read(cx, buf);
            }
            this.process_lines();
            if this.ready_at < this.ready.len() {
                continue;
            }
            if this.raw.len() > 65536 {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "line too long",
                )));
            }
            let mut temp = [0u8; 4096];
            let mut read_buf = ReadBuf::new(&mut temp);
            match Pin::new(&mut this.inner).poll_read(cx, &mut read_buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) => {
                    let filled = read_buf.filled();
                    if filled.is_empty() {
                        this.eof = true;
                        if !this.raw.is_empty() {
                            let raw = std::mem::take(&mut this.raw);
                            this.ready.extend_from_slice(&raw);
                        }
                    } else {
                        this.raw.extend_from_slice(filled);
                    }
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for SanitizingIo<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

async fn serve_plain(stream: UnixStream, state: WayState) {
    let host = Rc::new(RefCell::new(None));
    let service_state = state.clone();
    let service = service_fn(move |request: Request<Incoming>| {
        let state = service_state.clone();
        let host = host.clone();
        async move { handle_request(request, state, host).await }
    });
    let io = TokioIo::new(SanitizingIo::new(stream));
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs_f64(IDLE_TIMEOUT));
    let connection = builder.serve_connection(io, service).with_upgrades();
    let _ = connection.await;
}

async fn serve_tls(
    stream: TlsStream<TokioIo<hyper::upgrade::Upgraded>>,
    state: WayState,
    host: Rc<RefCell<Option<String>>>,
) {
    let io = TokioIo::new(SanitizingIo::new(stream));
    let service_state = state.clone();
    let service = service_fn(move |request: Request<Incoming>| {
        let state = service_state.clone();
        let host = host.clone();
        async move { handle_request(request, state, host).await }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs_f64(IDLE_TIMEOUT));
    let _ = builder.serve_connection(io, service).await;
}

struct ProxyBody {
    stream: Body,
}

impl ProxyBody {
    fn new(stream: Body) -> Self {
        Self { stream }
    }

    fn empty() -> Self {
        Self {
            stream: empty_body(),
        }
    }
}

impl HyperBody for ProxyBody {
    type Data = Bytes;
    type Error = TransportError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.stream.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(data))) => Poll::Ready(Some(Ok(Frame::data(data)))),
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn known(hosts: &[String], host: &str) -> Result<String, Refused> {
    if hosts.iter().any(|known| known == host) {
        Ok(host.to_string())
    } else {
        Err(Refused(format!(
            "{host} is not a registry that is known here"
        )))
    }
}

fn refusal(hosts: &[String], reason: impl std::fmt::Display) -> Response<ProxyBody> {
    let text = format!(
        "AI-Council: {reason}. Only downloads from these registries are possible: {}",
        hosts.join(", ")
    );
    text_response(403, &text, true)
}

fn text_response(status: u16, text: &str, close: bool) -> Response<ProxyBody> {
    let bytes = Bytes::copy_from_slice(text.as_bytes());
    let mut builder = Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .header("content-length", bytes.len().to_string());
    if close {
        builder = builder.header("connection", "close");
    }
    builder
        .body(ProxyBody::new(bytes_body(bytes)))
        .expect("text response")
}

fn response_from(status: u16, headers: &Headers, body: Body) -> Response<ProxyBody> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers.items() {
        let name = hyper::header::HeaderName::from_bytes(name.as_bytes());
        let value = hyper::header::HeaderValue::from_bytes(&header_bytes(value));
        if let (Ok(name), Ok(value)) = (name, value) {
            builder = builder.header(name, value);
        }
    }
    builder.body(ProxyBody::new(body)).expect("proxy response")
}

fn request_has_body(request: &Request<Incoming>) -> bool {
    if request
        .headers()
        .contains_key(hyper::header::TRANSFER_ENCODING)
    {
        return true;
    }
    match request.headers().get(hyper::header::CONTENT_LENGTH) {
        Some(value) => value
            .to_str()
            .map(|text| text.trim() != "0")
            .unwrap_or(true),
        None => false,
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

fn header_bytes(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(value.len());
    for character in value.chars() {
        if (character as u32) <= 0xFF {
            bytes.push(character as u8);
        } else {
            let mut encoded = [0u8; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
        }
    }
    bytes
}

fn asked_headers(request: &Request<Incoming>) -> Headers {
    let mut incoming = HashMap::new();
    for (name, value) in request.headers() {
        incoming.insert(name.as_str().to_ascii_lowercase(), latin1(value.as_bytes()));
    }
    let mut asked = Headers::new();
    let identity = incoming
        .get("accept-encoding")
        .cloned()
        .unwrap_or_else(|| "identity".to_string());
    asked.append("accept-encoding", &identity);
    let accept = incoming
        .get("accept")
        .cloned()
        .unwrap_or_else(|| "*/*".to_string());
    asked.append("accept", &accept);
    for name in ASKED {
        if *name == "accept-encoding" || *name == "accept" {
            continue;
        }
        if let Some(value) = incoming.get(*name) {
            asked.append(name, value);
        }
    }
    asked
}

async fn handle_request(
    mut request: Request<Incoming>,
    state: WayState,
    host: Rc<RefCell<Option<String>>>,
) -> Result<Response<ProxyBody>, Infallible> {
    let method = request.method().as_str().to_string();
    let target = request.uri().to_string();
    let current_host = host.borrow().clone();
    if method == "CONNECT" && current_host.is_none() {
        let lower = target.to_lowercase();
        let (name, port) = match lower.rfind(':') {
            Some(at) => (&lower[..at], &lower[at + 1..]),
            None => ("", lower.as_str()),
        };
        if port != "443" {
            return Ok(refusal(
                &state.hosts,
                format!("{target} is not the port for TLS"),
            ));
        }
        let name = match known(&state.hosts, name) {
            Ok(name) => name,
            Err(error) => return Ok(refusal(&state.hosts, error)),
        };
        *host.borrow_mut() = Some(name);
        let on_upgrade = hyper::upgrade::on(&mut request);
        let tls_state = state.clone();
        let tls_host = host.clone();
        let task = tokio::task::spawn_local(async move {
            let Ok(upgraded) = on_upgrade.await else {
                return;
            };
            let acceptor = tls_state.tls.clone();
            let io = TokioIo::new(upgraded);
            let timeout = Duration::from_secs_f64(CONNECT_TIMEOUT);
            if let Ok(Ok(stream)) = tokio::time::timeout(timeout, acceptor.accept(io)).await {
                serve_tls(stream, tls_state.clone(), tls_host).await;
            }
        });
        state.handles.borrow_mut().push(task.abort_handle());
        return Ok(Response::builder()
            .status(200)
            .body(ProxyBody::empty())
            .expect("tunnel response"));
    }
    let (at, path) = match current_host {
        Some(host_name) => (host_name, target.clone()),
        None => {
            let (scheme, rest) = match target.find("://") {
                Some(at) => (&target[..at], &target[at + 3..]),
                None => (target.as_str(), ""),
            };
            let (name, path) = match rest.find('/') {
                Some(at) => (&rest[..at], &rest[at + 1..]),
                None => (rest, ""),
            };
            let candidate = if scheme == "http" {
                let lowered = name.to_lowercase();
                lowered.strip_suffix(":80").unwrap_or(&lowered).to_string()
            } else {
                target.clone()
            };
            let at = match known(&state.hosts, &candidate) {
                Ok(at) => at,
                Err(error) => return Ok(refusal(&state.hosts, error)),
            };
            (at, format!("/{path}"))
        }
    };
    if method != "GET" && method != "HEAD" {
        return Ok(refusal(&state.hosts, format!("{method} is not possible")));
    }
    if !path.starts_with('/')
        || path.contains('?')
        || path.contains('#')
        || path.chars().count() > MAX_PATH
    {
        return Ok(refusal(
            &state.hosts,
            "a download has a path of ordinary length and no query",
        ));
    }
    if request_has_body(&request) {
        return Ok(refusal(&state.hosts, "a download has no body"));
    }
    let url = format!("https://{at}{path}");
    let url = match reqwest::Url::parse(&url) {
        Ok(parsed) => parsed.to_string(),
        Err(error) => return Ok(refusal(&state.hosts, error)),
    };
    let asked = asked_headers(&request);
    let wanted = HttpRequest {
        method: method.clone(),
        url,
        headers: asked,
    };
    let answer = match state.transport.handle_async_request(wanted).await {
        Ok(answer) => answer,
        Err(_) => {
            state.unreachable.borrow_mut().insert(at.clone());
            return Ok(text_response(
                502,
                &format!("AI-Council: {at} cannot be reached at the moment"),
                true,
            ));
        }
    };
    if answer.status >= 500 || answer.headers.contains("retry-after") {
        state.unreachable.borrow_mut().insert(at.clone());
    }
    let mut headers = Headers::new();
    for name in ANSWERED {
        if let Some(value) = answer.headers.get(name) {
            headers.append(name, &value);
        }
    }
    let body: Body = if method == "GET" {
        let unreachable = state.unreachable.clone();
        let host = at.clone();
        Box::pin(answer.body.map(move |result| {
            if result.is_err() {
                unreachable.borrow_mut().insert(host.clone());
            }
            result
        }))
    } else {
        empty_body()
    };
    Ok(response_from(answer.status, &headers, body))
}

#[allow(deprecated)]
async fn certificates(
    hosts: &[String],
) -> Result<(TlsAcceptor, HashMap<String, Vec<u8>>), PackagesError> {
    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "AI-Council sandbox");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    let mut leaf_params = CertificateParams::default();
    leaf_params.distinguished_name = DistinguishedName::new();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "registries of packages");
    leaf_params.subject_alt_names = hosts
        .iter()
        .map(|host| {
            let name = rcgen::Ia5String::try_from(host.as_str())?;
            Ok::<_, PackagesError>(SanType::DnsName(name))
        })
        .collect::<Result<Vec<_>, _>>()?;
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.use_authority_key_identifier_extension = true;
    let leaf_key = KeyPair::generate()?;
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key)?;

    let cert_der = CertificateDer::from(leaf_cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let ca_pem = ca_cert.pem().into_bytes();
    let mut public = HashMap::new();
    public.insert(CERTIFICATE.to_string(), ca_pem.clone());
    match make_cacerts(&ca_pem).await {
        Ok(bytes) => {
            public.insert(FOR_JAVA.to_string(), bytes);
        }
        Err(error) => log::warn!("Java cannot download packages: {error}"),
    }
    Ok((acceptor, public))
}

async fn make_cacerts(ca_pem: &[u8]) -> Result<Vec<u8>, PackagesError> {
    let folder = tempfile::Builder::new().prefix("aic-").tempdir()?;
    fs::write(folder.path().join(CERTIFICATE), ca_pem)?;
    openssl(
        folder.path(),
        &[
            "pkcs12",
            "-export",
            "-nokeys",
            "-in",
            CERTIFICATE,
            "-out",
            FOR_JAVA,
            "-passout",
            "pass:",
            "-jdktrust",
            "anyExtendedKeyUsage",
            "-certpbe",
            "NONE",
            "-nomac",
        ],
    )
    .await?;
    Ok(fs::read(folder.path().join(FOR_JAVA))?)
}

async fn openssl(folder: &Path, args: &[&str]) -> Result<(), PackagesError> {
    let output = tokio::process::Command::new("openssl")
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim();
        let tail: String = said
            .chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(PackagesError::Io(std::io::Error::other(format!(
            "openssl {}: {tail}",
            args.first().copied().unwrap_or("")
        ))));
    }
    Ok(())
}
