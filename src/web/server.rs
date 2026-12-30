//! Python module: `web/server.py`.
//!
//! The local web page. It listens on this computer only, and only answers a browser that knows the key.
//!
//! The key matters although nobody else uses this computer: the premium agents run here with network access, and an agent
//! must not be able to approve its own work through the page.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HOST, ORIGIN};
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::config::Settings;
use crate::control::{Control, ControlError};
use crate::db::Database;
use crate::mailbox::mailbox::MailboxError;
use crate::models::{MessageType, now};
use crate::orchestrator::delivery::DeliveryError;
use crate::orchestrator::office::is_open;
use crate::orchestrator::store::StoreError;
use crate::web::data::{self, DataError};

pub const NAME: &str = "AI-Council";
pub static STATIC: LazyLock<PathBuf> = LazyLock::new(|| crate::package_dir().join("web").join("static"));
pub const STATIC_NAMES: [&str; 8] = [
    "app.js", "chart.js", "el.js", "icon.svg", "index.html", "logic.js", "style.css", "view.js",
];
pub const ACTIONS: &[&str] = &["pause", "resume", "stop", "approve", "reject", "retry", "cancel"];
pub const NEEDS_ID: &[&str] = &["approve", "reject", "retry", "cancel"];
pub const MAX_BODY: usize = 64_000;
/// No other site can send it: a browser would ask this server first, which never agrees.
pub const KEY: &str = "X-Council-Key";
pub const HEADERS: [(&str, &str); 4] = [
    (
        "Content-Security-Policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    ),
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

const TIMEOUT_SECS: u64 = 60;
const MAX_HEADER_LINE: usize = 65_536;

#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct Refused {
    pub status: u16,
    pub reason: String,
}

impl Refused {
    pub fn new(status: u16, reason: impl Into<String>) -> Self {
        Refused {
            status,
            reason: reason.into(),
        }
    }
}

/// The same after every start, so that a bookmark stays valid.
pub fn access_key(settings: &Settings) -> Result<String, io::Error> {
    let path = settings.root.join("state").join("web.key");
    loop {
        match fs::read_to_string(&path) {
            Ok(text) => {
                let key = text.trim();
                if !key.is_empty() {
                    return Ok(key.to_string());
                }
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("broken key file: {}", path.display()),
                    ));
                }
            }
            Err(error) => return Err(error),
        }
        let draft = path.with_file_name(format!("web.key.{}", std::process::id()));
        match fs::remove_file(&draft) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = match options.open(&draft) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random);
        file.write_all(token.as_bytes())?;
        drop(file);
        let linked = match fs::hard_link(&draft, &path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        };
        let removed = fs::remove_file(&draft);
        linked?;
        removed?;
    }
}

/// The key stands behind the #, a part that browsers never send. The page adds it to its own requests in a header.
/// A cookie would not do: browsers send those to every port of a host, so also to other programs on this computer.
pub fn address(key: &str, port: i64) -> String {
    format!("http://127.0.0.1:{port}/#key={key}")
}

struct PageShared {
    settings: Rc<Settings>,
    key: String,
    hosts: HashSet<String>,
}

type ResponseBody = UnsyncBoxBody<Bytes, std::io::Error>;
type HttpResponse = Response<ResponseBody>;

struct Running {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

/// Stops the page. It also works without `.await`: dropping it cancels the server at once.
pub struct Shutdown {
    running: Option<Running>,
    cancelled: bool,
}

impl Future for Shutdown {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.as_mut().get_mut();
        if let Some(running) = this.running.as_mut() {
            if !this.cancelled {
                running.cancel.cancel();
                this.cancelled = true;
            }
            match Pin::new(&mut running.task).poll(cx) {
                Poll::Ready(_) => {
                    this.running = None;
                    Poll::Ready(())
                }
                Poll::Pending => Poll::Pending,
            }
        } else {
            Poll::Ready(())
        }
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.cancel.cancel();
            running.task.abort();
        }
    }
}

pub struct Page {
    pub settings: Rc<Settings>,
    pub key: String,
    pub port: i64,
    pub hosts: HashSet<String>,
    listener: RefCell<Option<std::net::TcpListener>>,
    running: RefCell<Option<Running>>,
}

impl Page {
    pub fn new(settings: impl Into<Rc<Settings>>, port: Option<i64>) -> Result<Page, io::Error> {
        let settings = settings.into();
        let requested = port.unwrap_or(settings.web.port);
        if !(0..=65535).contains(&requested) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("port out of range: {requested}"),
            ));
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", requested as u16))?;
        listener.set_nonblocking(true)?;
        let bound = listener.local_addr()?.port() as i64;
        let key = access_key(&settings)?;
        let mut hosts = HashSet::new();
        hosts.insert(format!("127.0.0.1:{bound}"));
        hosts.insert(format!("localhost:{bound}"));
        Ok(Page {
            settings,
            key,
            port: bound,
            hosts,
            listener: RefCell::new(Some(listener)),
            running: RefCell::new(None),
        })
    }

    pub fn url(&self) -> String {
        address(&self.key, self.port)
    }

    pub fn start(&self) -> Result<(), io::Error> {
        if self.running.borrow().is_some() {
            return Ok(());
        }
        let Some(listener) = self.listener.borrow_mut().take() else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the web page is closed",
            ));
        };
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let shared = Rc::new(PageShared {
            settings: Rc::clone(&self.settings),
            key: self.key.clone(),
            hosts: self.hosts.clone(),
        });
        let cancel = CancellationToken::new();
        let server_cancel = cancel.clone();
        let task = tokio::task::spawn_local(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = server_cancel.cancelled() => break,
                    pair = listener.accept() => pair,
                };
                match accepted {
                    Ok((stream, _)) => {
                        let shared = Rc::clone(&shared);
                        let cancel = server_cancel.child_token();
                        tokio::task::spawn_local(async move {
                            serve_connection(stream, shared, cancel).await;
                        });
                    }
                    Err(_) => {
                        if server_cancel.is_cancelled() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        });
        *self.running.borrow_mut() = Some(Running { cancel, task });
        Ok(())
    }

    pub fn shutdown(&self) -> Shutdown {
        let running = self.running.borrow_mut().take();
        Shutdown {
            running,
            cancelled: false,
        }
    }

    pub fn server_close(&self) {
        if let Ok(mut running) = self.running.try_borrow_mut() {
            if let Some(running) = running.take() {
                running.cancel.cancel();
                running.task.abort();
            }
        }
        if let Ok(mut listener) = self.listener.try_borrow_mut() {
            listener.take();
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(running) = self.running.get_mut().take() {
            running.cancel.cancel();
            running.task.abort();
        }
        self.listener.get_mut().take();
    }
}

#[derive(Clone, Copy)]
enum ChunkState {
    Size,
    Data(u64),
    DataCrlf(bool),
    Trailers,
}

#[derive(Clone, Copy)]
enum ScanState {
    RequestLine,
    Headers,
    Body(u64),
    Chunked(ChunkState),
    Opaque,
    Discard,
}

#[derive(Clone, Copy)]
enum ResponseState {
    Head,
    Body(u64),
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[start..end]
}

struct TimedIo {
    inner: tokio::net::TcpStream,
    read_armed: bool,
    read_timeout: Pin<Box<tokio::time::Sleep>>,
    write_armed: bool,
    write_timeout: Pin<Box<tokio::time::Sleep>>,
    state: ScanState,
    line_len: usize,
    line_buf: Vec<u8>,
    request_line: Vec<u8>,
    header_lines: Vec<(Vec<u8>, bool)>,
    is_post: bool,
    content_length_count: usize,
    content_length_invalid: bool,
    content_length_mismatch: bool,
    content_length: u64,
    has_transfer_encoding: bool,
    chunked: bool,
    pending: Vec<u8>,
    pending_offset: usize,
    body_buffered: usize,
    request_stop: bool,
    in_flight: bool,
    backlog: Vec<u8>,
    read_waker: Option<Waker>,
    response_state: ResponseState,
    response_head: Vec<u8>,
    reject_response: Option<Vec<u8>>,
    reject_offset: usize,
    finished: bool,
}

impl TimedIo {
    fn new(inner: tokio::net::TcpStream) -> TimedIo {
        TimedIo {
            inner,
            read_armed: false,
            read_timeout: Box::pin(tokio::time::sleep(Duration::from_secs(TIMEOUT_SECS))),
            write_armed: false,
            write_timeout: Box::pin(tokio::time::sleep(Duration::from_secs(TIMEOUT_SECS))),
            state: ScanState::RequestLine,
            line_len: 0,
            line_buf: Vec::new(),
            request_line: Vec::new(),
            header_lines: Vec::new(),
            is_post: false,
            content_length_count: 0,
            content_length_invalid: false,
            content_length_mismatch: false,
            content_length: 0,
            has_transfer_encoding: false,
            chunked: false,
            pending: Vec::new(),
            pending_offset: 0,
            body_buffered: 0,
            request_stop: false,
            in_flight: false,
            backlog: Vec::new(),
            read_waker: None,
            response_state: ResponseState::Head,
            response_head: Vec::new(),
            reject_response: None,
            reject_offset: 0,
            finished: false,
        }
    }

    fn clear_request_fields(&mut self) {
        self.request_line.clear();
        self.header_lines.clear();
        self.is_post = false;
        self.content_length_count = 0;
        self.content_length_invalid = false;
        self.content_length_mismatch = false;
        self.content_length = 0;
        self.has_transfer_encoding = false;
        self.chunked = false;
        self.body_buffered = 0;
    }

    fn reject(&mut self, response: Vec<u8>) {
        self.pending.clear();
        self.pending_offset = 0;
        self.reject_response = Some(response);
        self.reject_offset = 0;
        self.state = ScanState::Discard;
    }

    fn record_header(&mut self, line: Vec<u8>) {
        if self.header_lines.len() >= 99 {
            self.reject(too_many_headers_response());
            return;
        }
        let mut body = &line[..];
        if body.ends_with(b"\n") {
            body = &body[..body.len() - 1];
        }
        if body.ends_with(b"\r") {
            body = &body[..body.len() - 1];
        }
        let Some(colon) = body.iter().position(|&byte| byte == b':') else {
            self.header_lines.push((line, false));
            return;
        };
        let name = trim_ascii(&body[..colon]);
        let value = trim_ascii(&body[colon + 1..]);
        let is_length = name.eq_ignore_ascii_case(b"content-length");
        if is_length {
            self.content_length_count += 1;
            let parsed = if !value.is_empty() && value.iter().all(|byte| byte.is_ascii_digit()) {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|text| text.parse::<u64>().ok())
            } else {
                None
            };
            match parsed {
                Some(length) => {
                    if self.content_length_count == 1 {
                        self.content_length = length;
                    } else if !self.content_length_invalid && length != self.content_length {
                        self.content_length_mismatch = true;
                    }
                }
                None => self.content_length_invalid = true,
            }
        }
        if name.eq_ignore_ascii_case(b"transfer-encoding") {
            self.has_transfer_encoding = true;
            self.chunked = value
                .split(|byte| *byte == b',')
                .any(|part| trim_ascii(part).eq_ignore_ascii_case(b"chunked"));
        }
        self.header_lines.push((line, is_length));
    }

    fn finish_headers(&mut self, blank_line: Vec<u8>) {
        let strip_length_headers = self.is_post
            && (self.has_transfer_encoding
                || (self.content_length_count > 0
                    && (self.content_length_invalid || self.content_length_mismatch)));
        let has_transfer_encoding = self.has_transfer_encoding;
        let chunked = self.chunked;
        let length_count = self.content_length_count;
        let length_invalid = self.content_length_invalid;
        let length_mismatch = self.content_length_mismatch;
        let length = self.content_length;
        let is_post = self.is_post;
        let mut block = std::mem::take(&mut self.request_line);
        for (line, is_length) in std::mem::take(&mut self.header_lines) {
            if strip_length_headers && is_length {
                continue;
            }
            block.extend_from_slice(&line);
        }
        block.extend_from_slice(&blank_line);
        self.clear_request_fields();
        self.pending.extend_from_slice(&block);
        self.line_len = 0;
        self.line_buf.clear();
        if strip_length_headers {
            self.state = ScanState::Discard;
            self.request_stop = true;
        } else if has_transfer_encoding {
            if chunked {
                self.state = ScanState::Chunked(ChunkState::Size);
            } else {
                self.state = ScanState::Opaque;
            }
        } else if length_count == 0 {
            self.state = ScanState::RequestLine;
            self.request_stop = true;
        } else if !length_invalid && !length_mismatch {
            if length == 0 {
                self.state = ScanState::RequestLine;
                self.request_stop = true;
            } else if is_post && length > MAX_BODY as u64 {
                self.state = ScanState::Discard;
                self.request_stop = true;
            } else {
                self.state = ScanState::Body(length);
            }
        } else {
            self.state = ScanState::Opaque;
        }
    }

    fn scan_byte(&mut self, byte: u8) {
        match self.state {
            ScanState::RequestLine => {
                self.line_len += 1;
                if self.line_len > MAX_HEADER_LINE {
                    self.reject(request_line_too_large_response());
                    return;
                }
                self.line_buf.push(byte);
                if byte == b'\n' {
                    let line = std::mem::take(&mut self.line_buf);
                    self.line_len = 0;
                    if line == b"\r\n" || line == b"\n" {
                        return;
                    }
                    let method = line
                        .split(|byte| *byte == b' ' || *byte == b'\t')
                        .next()
                        .unwrap_or(&[]);
                    self.is_post = method == b"POST";
                    self.request_line = line;
                    self.state = ScanState::Headers;
                }
            }
            ScanState::Headers => {
                self.line_len += 1;
                if self.line_len > MAX_HEADER_LINE {
                    self.reject(header_too_large_response());
                    return;
                }
                self.line_buf.push(byte);
                if byte == b'\n' {
                    let line = std::mem::take(&mut self.line_buf);
                    self.line_len = 0;
                    if line == b"\n" || line == b"\r\n" {
                        self.finish_headers(line);
                    } else {
                        self.record_header(line);
                    }
                }
            }
            ScanState::Body(remaining) => {
                if self.body_buffered >= MAX_BODY {
                    self.state = ScanState::Discard;
                    self.request_stop = true;
                    return;
                }
                self.body_buffered += 1;
                self.pending.push(byte);
                if remaining <= 1 {
                    self.state = ScanState::RequestLine;
                    self.line_len = 0;
                    self.request_stop = true;
                } else {
                    self.state = ScanState::Body(remaining - 1);
                }
            }
            ScanState::Chunked(chunk) => {
                if self.body_buffered >= MAX_BODY {
                    self.state = ScanState::Discard;
                    self.request_stop = true;
                    return;
                }
                self.body_buffered += 1;
                match chunk {
                    ChunkState::Size => {
                        self.pending.push(byte);
                        self.line_len += 1;
                        self.line_buf.push(byte);
                        if byte == b'\n' {
                            let line = std::mem::take(&mut self.line_buf);
                            let mut body = &line[..];
                            if body.ends_with(b"\n") {
                                body = &body[..body.len() - 1];
                            }
                            if body.ends_with(b"\r") {
                                body = &body[..body.len() - 1];
                            }
                            let size_text = trim_ascii(body)
                                .split(|byte| *byte == b';')
                                .next()
                                .unwrap_or(&[]);
                            let size = std::str::from_utf8(size_text)
                                .ok()
                                .and_then(|text| u64::from_str_radix(text, 16).ok());
                            self.line_len = 0;
                            self.state = match size {
                                Some(0) => ScanState::Chunked(ChunkState::Trailers),
                                Some(size) => ScanState::Chunked(ChunkState::Data(size)),
                                None => ScanState::Opaque,
                            };
                        }
                    }
                    ChunkState::Data(remaining) => {
                        self.pending.push(byte);
                        if remaining <= 1 {
                            self.state = ScanState::Chunked(ChunkState::DataCrlf(false));
                        } else {
                            self.state = ScanState::Chunked(ChunkState::Data(remaining - 1));
                        }
                    }
                    ChunkState::DataCrlf(seen_cr) => {
                        self.pending.push(byte);
                        if byte == b'\n' {
                            self.state = ScanState::Chunked(ChunkState::Size);
                            self.line_len = 0;
                        } else if !seen_cr && byte == b'\r' {
                            self.state = ScanState::Chunked(ChunkState::DataCrlf(true));
                        } else {
                            self.state = ScanState::Chunked(ChunkState::DataCrlf(false));
                        }
                    }
                    ChunkState::Trailers => {
                        self.pending.push(byte);
                        self.line_buf.push(byte);
                        if byte == b'\n' {
                            let line = std::mem::take(&mut self.line_buf);
                            if line == b"\n" || line == b"\r\n" {
                                self.state = ScanState::RequestLine;
                                self.line_len = 0;
                                self.request_stop = true;
                            }
                        }
                    }
                }
            }
            ScanState::Opaque => {
                if self.body_buffered >= MAX_BODY {
                    self.state = ScanState::Discard;
                    self.request_stop = true;
                    return;
                }
                self.body_buffered += 1;
                self.pending.push(byte);
            }
            ScanState::Discard => {}
        }
    }

    fn process_bytes(&mut self, data: &[u8]) {
        for (index, &byte) in data.iter().enumerate() {
            self.scan_byte(byte);
            if self.reject_response.is_some() || self.finished {
                break;
            }
            if self.request_stop {
                if index + 1 < data.len() {
                    self.backlog.extend_from_slice(&data[index + 1..]);
                }
                break;
            }
        }
        if self.request_stop {
            self.request_stop = false;
            self.in_flight = true;
        }
    }

    fn response_written(&mut self, data: &[u8]) {
        if !self.in_flight || data.is_empty() {
            return;
        }
        match self.response_state {
            ResponseState::Head => {
                self.response_head.extend_from_slice(data);
                let Some(position) = self
                    .response_head
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                else {
                    return;
                };
                let body_length = response_body_length(&self.response_head[..position]);
                let extra = (self.response_head.len() - position - 4) as u64;
                if extra >= body_length {
                    self.response_complete();
                } else {
                    self.response_state = ResponseState::Body(body_length - extra);
                    self.response_head.clear();
                }
            }
            ResponseState::Body(remaining) => {
                let written = data.len() as u64;
                if written >= remaining {
                    self.response_complete();
                } else {
                    self.response_state = ResponseState::Body(remaining - written);
                }
            }
        }
    }

    fn response_complete(&mut self) {
        self.in_flight = false;
        self.response_state = ResponseState::Head;
        self.response_head.clear();
        if let Some(waker) = self.read_waker.take() {
            waker.wake();
        }
    }

    fn poll_rejection(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            let Some(response) = self.reject_response.as_ref() else {
                self.finished = true;
                return Poll::Ready(Ok(()));
            };
            if self.reject_offset >= response.len() {
                self.reject_response = None;
                self.finished = true;
                return Poll::Ready(Ok(()));
            }
            let result = {
                let response = self.reject_response.as_ref().expect("response");
                Pin::new(&mut self.inner).poll_write(cx, &response[self.reject_offset..])
            };
            match result {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "could not write error response",
                    )));
                }
                Poll::Ready(Ok(written)) => {
                    self.reject_offset += written;
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn poll_read_with_timeout<T>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        match result {
            Poll::Ready(result) => {
                self.read_armed = false;
                Poll::Ready(result)
            }
            Poll::Pending => {
                if !self.read_armed {
                    self.read_timeout.as_mut().reset(
                        tokio::time::Instant::now() + Duration::from_secs(TIMEOUT_SECS),
                    );
                    self.read_armed = true;
                }
                if self.read_timeout.as_mut().poll(cx).is_ready() {
                    self.read_armed = false;
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "read timed out",
                    )))
                } else {
                    Poll::Pending
                }
            }
        }
    }

    fn poll_with_timeout<T>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        match result {
            Poll::Ready(result) => {
                self.write_armed = false;
                Poll::Ready(result)
            }
            Poll::Pending => {
                if !self.write_armed {
                    self.write_timeout.as_mut().reset(
                        tokio::time::Instant::now() + Duration::from_secs(TIMEOUT_SECS),
                    );
                    self.write_armed = true;
                }
                if self.write_timeout.as_mut().poll(cx).is_ready() {
                    self.write_armed = false;
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "write timed out",
                    )))
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

impl AsyncRead for TimedIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if self.pending_offset < self.pending.len() {
                let this = self.as_mut().get_mut();
                let available = &this.pending[this.pending_offset..];
                let amount = available.len().min(buf.remaining());
                buf.put_slice(&available[..amount]);
                this.pending_offset += amount;
                if this.pending_offset == this.pending.len() {
                    this.pending.clear();
                    this.pending_offset = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if self.reject_response.is_some() {
                return self.as_mut().get_mut().poll_rejection(cx);
            }
            if self.finished {
                return Poll::Ready(Ok(()));
            }
            if buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            let this = self.as_mut().get_mut();
            if this.in_flight {
                this.read_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            if !this.backlog.is_empty() {
                let data = std::mem::take(&mut this.backlog);
                this.process_bytes(&data);
                continue;
            }
            let mut scratch = [0u8; 8192];
            let mut read_buf = ReadBuf::new(&mut scratch);
            let result = Pin::new(&mut this.inner).poll_read(cx, &mut read_buf);
            match this.poll_read_with_timeout(cx, result) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) => {
                    let filled = read_buf.filled();
                    if filled.is_empty() {
                        this.finished = true;
                        return Poll::Ready(Ok(()));
                    }
                    this.process_bytes(filled);
                }
            }
        }
    }
}

impl AsyncWrite for TimedIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.as_mut().get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        match this.poll_with_timeout(cx, result) {
            Poll::Ready(Ok(written)) => {
                this.response_written(&buf[..written]);
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.as_mut().get_mut();
        let result = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        match this.poll_with_timeout(cx, result) {
            Poll::Ready(Ok(written)) => {
                let mut left = written;
                for buf in bufs {
                    if left == 0 {
                        break;
                    }
                    let amount = left.min(buf.len());
                    this.response_written(&buf[..amount]);
                    left -= amount;
                }
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        self.poll_with_timeout(cx, result)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.poll_with_timeout(cx, result)
    }
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    shared: Rc<PageShared>,
    cancel: CancellationToken,
) {
    let db_slot: Rc<RefCell<Option<Rc<Database>>>> = Rc::new(RefCell::new(None));
    let service_shared = Rc::clone(&shared);
    let service_db = Rc::clone(&db_slot);
    let service = service_fn(move |request: Request<Incoming>| {
        let shared = Rc::clone(&service_shared);
        let db_slot = Rc::clone(&service_db);
        async move { Ok::<_, Infallible>(handle_request(request, shared, db_slot).await) }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(TokioTimer::new());
    builder.header_read_timeout(None);
    builder.max_headers(99);
    builder.max_buf_size(100 * MAX_HEADER_LINE + 8192);
    {
        let connection =
            builder.serve_connection(TokioIo::new(TimedIo::new(stream)), service);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {}
            _ = connection => {}
        }
    }
    let db = db_slot.borrow_mut().take();
    if let Some(db) = db {
        if let Ok(db) = Rc::try_unwrap(db) {
            let _ = db.close();
        }
    }
}

struct Reply {
    status: u16,
    body: Option<Vec<u8>>,
    kind: Option<String>,
    extra: Vec<(String, String)>,
    close: bool,
}

impl Reply {
    fn json(status: u16, value: &Value, close: bool) -> Reply {
        Reply {
            status,
            body: Some(compat::json_dumps(value).into_bytes()),
            kind: Some("application/json".to_string()),
            extra: Vec::new(),
            close,
        }
    }
}

enum Failure {
    Refused(Refused),
    NotFound(String),
    Conflict(String),
    Connection,
    Internal(String),
}

impl From<Refused> for Failure {
    fn from(error: Refused) -> Self {
        Failure::Refused(error)
    }
}

fn bad_json() -> Failure {
    Failure::Refused(Refused::new(400, "a small JSON object is needed"))
}

fn map_pull(error: crate::orchestrator::pull_requests::PullError) -> Failure {
    use crate::orchestrator::pull_requests::PullError;
    match error {
        PullError::Store(error) => map_store(error),
        PullError::Mailbox(error) => map_mailbox(error),
        PullError::Source(error) => Failure::Conflict(error.to_string()),
        PullError::Workspace(crate::workspace::WorkspaceError::Source(error)) => {
            Failure::Conflict(error.to_string())
        }
        PullError::Form(error) => Failure::Conflict(error.to_string()),
        other => Failure::Internal(other.to_string()),
    }
}

fn map_data(error: DataError) -> Failure {
    match error {
        DataError::NotFound(message) => Failure::NotFound(message),
        DataError::Store(error) => map_store(error),
        DataError::Pull(error) => map_pull(error),
        other => Failure::Internal(other.to_string()),
    }
}

fn map_store(error: StoreError) -> Failure {
    match error {
        StoreError::NotFound(message) => Failure::NotFound(message),
        StoreError::IllegalTransition(error) => Failure::Conflict(error.to_string()),
        StoreError::DelegationRefused(error) => Failure::Conflict(error.to_string()),
        StoreError::Invalid(message) => Failure::Conflict(message),
        StoreError::Db(error) => Failure::Internal(error.to_string()),
    }
}

fn map_mailbox(error: MailboxError) -> Failure {
    match error {
        MailboxError::Db(error) => Failure::Internal(error.to_string()),
        MailboxError::Store(error) => map_store(error),
        MailboxError::MessageRefused(error) => Failure::Conflict(error.to_string()),
        MailboxError::CircularWait(error) => Failure::Conflict(error.to_string()),
        MailboxError::Invalid(message) => Failure::Conflict(message),
    }
}

fn map_delivery(error: DeliveryError) -> Failure {
    match error {
        DeliveryError::NotPossible(error) => Failure::Conflict(error.to_string()),
        DeliveryError::Db(error) => Failure::Internal(error.to_string()),
        DeliveryError::Store(error) => map_store(error),
        DeliveryError::Mailbox(error) => map_mailbox(error),
        DeliveryError::Workspace(error) => match error {
            crate::workspace::WorkspaceError::Source(error) => Failure::Conflict(error.to_string()),
            other => Failure::Internal(other.to_string()),
        },
        DeliveryError::Git(error) => Failure::Internal(error.to_string()),
        DeliveryError::Io(error) => Failure::Internal(error.to_string()),
    }
}

fn map_control(error: ControlError) -> Failure {
    match error {
        ControlError::Db(error) => Failure::Internal(error.to_string()),
        ControlError::Store(error) => map_store(error),
        ControlError::Mailbox(error) => map_mailbox(error),
        ControlError::NotPossible(error) => Failure::Conflict(error.to_string()),
        ControlError::Delivery(error) => map_delivery(error),
        ControlError::Workspace(error) => match error {
            crate::workspace::WorkspaceError::Source(error) => Failure::Conflict(error.to_string()),
            other => Failure::Internal(other.to_string()),
        },
        ControlError::Source(error) => Failure::Conflict(error.to_string()),
        ControlError::Sandbox(error) => Failure::Internal(error.to_string()),
    }
}

fn failure_reply(failure: Failure, path: &str, close: bool) -> Reply {
    match failure {
        Failure::Refused(error) => Reply::json(error.status, &json!({"error": error.reason}), close),
        Failure::NotFound(message) => Reply::json(404, &json!({"error": message}), close),
        Failure::Conflict(message) => Reply::json(409, &json!({"error": message}), close),
        Failure::Connection => Reply {
            status: 400,
            body: Some(Vec::new()),
            kind: Some("application/json".to_string()),
            extra: Vec::new(),
            close: true,
        },
        Failure::Internal(message) => {
            log::error!("web page: {path}: {message}");
            Reply::json(
                500,
                &json!({"error": "internal error, see the log of the program"}),
                close,
            )
        }
    }
}

fn http_date() -> String {
    chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn build_response(reply: Reply) -> HttpResponse {
    let mut builder = Response::builder().status(reply.status);
    builder = builder.header("Server", NAME);
    builder = builder.header("Date", http_date());
    for (name, value) in HEADERS {
        builder = builder.header(name, value);
    }
    builder = builder.header("Cache-Control", "no-cache");
    for (name, value) in reply.extra {
        builder = builder.header(name, value);
    }
    if let Some(body) = reply.body {
        builder = builder.header(
            "Content-Type",
            reply.kind.as_deref().unwrap_or("text/plain"),
        );
        builder = builder.header("Content-Length", body.len().to_string());
        if reply.close {
            builder = builder.header("Connection", "close");
        }
        return builder
            .body(body_from(Bytes::from(body)))
            .expect("valid response");
    }
    if reply.close {
        builder = builder.header("Connection", "close");
    }
    builder
        .body(body_from(Bytes::new()))
        .expect("valid response")
}

fn response_body_length(head: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if status == 304 || status == 204 || (100..200).contains(&status) {
        return 0;
    }
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                return value.trim().parse::<u64>().unwrap_or(0);
            }
        }
    }
    0
}

fn request_line_too_large_response() -> Vec<u8> {
    let body = "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
         <style type=\"text/css\">\n            :root {\n                color-scheme: light dark;\n            }\n        \
         </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        \
         <h1>Error response</h1>\n        <p>Error code: 414</p>\n        \
         <p>Message: Request-URI Too Long.</p>\n        \
         <p>Error code explanation: 414 - Request-URI Too Long.</p>\n    </body>\n</html>\n";
    format!(
        "HTTP/1.1 414 Request-URI Too Long\r\nServer: {NAME}\r\nDate: {}\r\nConnection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        http_date(),
        body.len()
    )
    .into_bytes()
}

fn too_many_headers_response() -> Vec<u8> {
    let body = "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
         <style type=\"text/css\">\n            :root {\n                color-scheme: light dark;\n            }\n        \
         </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        \
         <h1>Error response</h1>\n        <p>Error code: 431</p>\n        \
         <p>Message: Too many headers.</p>\n        \
         <p>Error code explanation: 431 - got more than 100 headers.</p>\n    </body>\n</html>\n";
    format!(
        "HTTP/1.1 431 Request Header Fields Too Large\r\nServer: {NAME}\r\nDate: {}\r\nConnection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        http_date(),
        body.len()
    )
    .into_bytes()
}

fn header_too_large_response() -> Vec<u8> {
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
         <style type=\"text/css\">\n            :root {{\n                color-scheme: light dark;\n            }}\n        \
         </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        \
         <h1>Error response</h1>\n        <p>Error code: 431</p>\n        \
         <p>Message: Line too long.</p>\n        \
         <p>Error code explanation: 431 - got more than {MAX_HEADER_LINE} bytes when reading header line.</p>\n    </body>\n</html>\n"
    );
    format!(
        "HTTP/1.1 431 Request Header Fields Too Large\r\nServer: {NAME}\r\nDate: {}\r\nConnection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        http_date(),
        body.len()
    )
    .into_bytes()
}

fn unsupported_method(method: &str) -> HttpResponse {
    let mut escaped = String::new();
    for ch in format!("Unsupported method ('{method}')").chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
         <style type=\"text/css\">\n            :root {{\n                color-scheme: light dark;\n            }}\n        \
         </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        \
         <h1>Error response</h1>\n        <p>Error code: 501</p>\n        \
         <p>Message: {escaped}.</p>\n        \
         <p>Error code explanation: 501 - Server does not support this operation.</p>\n    </body>\n</html>\n"
    );
    Response::builder()
        .status(501)
        .header("Server", NAME)
        .header("Date", http_date())
        .header("Connection", "close")
        .header("Content-Type", "text/html;charset=utf-8")
        .header("Content-Length", body.len().to_string())
        .body(body_from(Bytes::from(body)))
        .expect("valid response")
}

fn body_from(bytes: Bytes) -> ResponseBody {
    Full::new(bytes)
        .map_err(|never: Infallible| match never {})
        .boxed_unsync()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

fn check_host(headers: &hyper::header::HeaderMap, shared: &PageShared) -> Result<(), Failure> {
    let host = headers.get(HOST).and_then(|value| value.to_str().ok());
    if !host.is_some_and(|host| shared.hosts.contains(host)) {
        return Err(Refused::new(403, "wrong host name").into());
    }
    Ok(())
}

fn check_key(headers: &hyper::header::HeaderMap, shared: &PageShared) -> Result<(), Failure> {
    let supplied = headers
        .get(KEY)
        .map(|value| value.as_bytes())
        .unwrap_or(&[]);
    if !constant_time_eq(supplied, shared.key.as_bytes()) {
        return Err(Refused::new(
            401,
            "Open the address that `ai-council web` prints.",
        )
        .into());
    }
    Ok(())
}

fn database(
    slot: &Rc<RefCell<Option<Rc<Database>>>>,
    settings: &Settings,
) -> Result<Rc<Database>, Failure> {
    let mut borrowed = slot.borrow_mut();
    if let Some(db) = borrowed.as_ref() {
        return Ok(Rc::clone(db));
    }
    let db = Rc::new(
        Database::open(&settings.database()).map_err(|error| Failure::Internal(error.to_string()))?,
    );
    *borrowed = Some(Rc::clone(&db));
    Ok(db)
}

fn guess_type(name: &str) -> String {
    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let base: &str = match extension.as_deref() {
        Some("html") | Some("htm") => "text/html",
        Some("js") | Some("mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        Some("txt") => "text/plain",
        _ => mime_guess::from_path(name)
            .first_raw()
            .unwrap_or("application/octet-stream"),
    };
    if base.starts_with("text/") {
        format!("{base}; charset=utf-8")
    } else {
        base.to_string()
    }
}

fn static_reply(name: &str) -> Result<Reply, Failure> {
    if !STATIC_NAMES.contains(&name) {
        return Err(Refused::new(404, "there is no such page").into());
    }
    let path = STATIC.join(name);
    if !path.is_file() {
        return Err(Refused::new(404, "there is no such page").into());
    }
    let bytes = fs::read(&path).map_err(|error| Failure::Internal(error.to_string()))?;
    Ok(Reply {
        status: 200,
        body: Some(bytes),
        kind: Some(guess_type(name)),
        extra: Vec::new(),
        close: false,
    })
}

async fn handle_get(
    path: &str,
    request: &Request<Incoming>,
    shared: &PageShared,
    db_slot: &Rc<RefCell<Option<Rc<Database>>>>,
) -> Result<Reply, Failure> {
    check_host(request.headers(), shared)?;
    if !path.starts_with("/api/") {
        let name = if path == "/" {
            "index.html"
        } else {
            path.strip_prefix('/').unwrap_or(path)
        };
        return static_reply(name);
    }
    check_key(request.headers(), shared)?;
    if path == "/api/state" {
        let db = database(db_slot, &shared.settings)?;
        let open_ = is_open(&shared.settings);
        let revision = data::revision(&db).map_err(map_data)?;
        let tag = format!("\"{}-{}\"", revision, if open_ { 1 } else { 0 });
        let matching = request
            .headers()
            .get("if-none-match")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value == tag);
        if matching {
            return Ok(Reply {
                status: 304,
                body: None,
                kind: None,
                extra: vec![("ETag".to_string(), tag)],
                close: false,
            });
        }
        let state = data::state(&db, &shared.settings, open_, now()).map_err(map_data)?;
        let body = serde_json::to_vec(&state).map_err(|error| Failure::Internal(error.to_string()))?;
        return Ok(Reply {
            status: 200,
            body: Some(body),
            kind: Some("application/json".to_string()),
            extra: vec![("ETag".to_string(), tag)],
            close: false,
        });
    }
    if let Some(task_id) = path.strip_prefix("/api/task/") {
        let db = database(db_slot, &shared.settings)?;
        let detail = data::task_detail(&db, &shared.settings, task_id).map_err(map_data)?;
        let body = serde_json::to_vec(&detail).map_err(|error| Failure::Internal(error.to_string()))?;
        return Ok(Reply {
            status: 200,
            body: Some(body),
            kind: Some("application/json".to_string()),
            extra: Vec::new(),
            close: false,
        });
    }
    Err(Refused::new(404, "there is no such page").into())
}

async fn perform_action(
    control: &Control,
    action: &str,
    id_: Option<&str>,
) -> Result<String, Failure> {
    if !ACTIONS.contains(&action) || (NEEDS_ID.contains(&action) && id_.is_none()) {
        let reason = format!(
            "unknown action {}, or it needs an id",
            compat::repr_str(action)
        );
        return Err(Refused::new(400, reason).into());
    }
    let result = match (action, id_) {
        ("stop", _) => control.stop().await,
        ("pause", Some(id_)) => control.pause(Some(id_)),
        ("pause", None) => control.pause(None),
        ("resume", Some(id_)) => control.resume(Some(id_)),
        ("resume", None) => control.resume(None),
        ("approve", Some(id_)) => control.approve(id_),
        ("reject", Some(id_)) => control.reject(id_),
        ("retry", Some(id_)) => control.retry(id_),
        ("cancel", Some(id_)) => control.cancel(id_),
        _ => {
            let reason = format!(
                "unknown action {}, or it needs an id",
                compat::repr_str(action)
            );
            return Err(Refused::new(400, reason).into());
        }
    };
    result.map_err(map_control)
}

async fn read_body(request: Request<Incoming>, length: usize) -> Result<Vec<u8>, Failure> {
    let mut incoming = request.into_body();
    let mut bytes = Vec::with_capacity(length.min(MAX_BODY));
    loop {
        let next = tokio::time::timeout(Duration::from_secs(TIMEOUT_SECS), incoming.frame())
            .await
            .map_err(|_| Failure::Connection)?;
        let Some(frame) = next else {
            break;
        };
        let frame = frame.map_err(|_| Failure::Connection)?;
        if let Ok(data) = frame.into_data() {
            if bytes.len() + data.len() > MAX_BODY {
                return Err(bad_json());
            }
            bytes.extend_from_slice(&data);
        }
    }
    Ok(bytes)
}

fn decode_utf16(bytes: &[u8], be: bool) -> Result<Vec<u8>, Failure> {
    if bytes.len() % 2 != 0 {
        return Err(bad_json());
    }
    let units = bytes.chunks_exact(2).map(|pair| {
        if be {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    let text = char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| bad_json())?;
    Ok(text.into_bytes())
}

fn decode_utf32(bytes: &[u8], be: bool) -> Result<Vec<u8>, Failure> {
    if bytes.len() % 4 != 0 {
        return Err(bad_json());
    }
    let mut text = String::with_capacity(bytes.len() / 4);
    for quad in bytes.chunks_exact(4) {
        let code = if be {
            u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]])
        } else {
            u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]])
        };
        let ch = char::from_u32(code).ok_or_else(bad_json)?;
        text.push(ch);
    }
    Ok(text.into_bytes())
}

fn decode_json_bytes(body: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, Failure> {
    if let Some(rest) = body.strip_prefix(b"\x00\x00\xFE\xFF") {
        return decode_utf32(rest, true).map(std::borrow::Cow::Owned);
    }
    if let Some(rest) = body.strip_prefix(b"\xFF\xFE\x00\x00") {
        return decode_utf32(rest, false).map(std::borrow::Cow::Owned);
    }
    if let Some(rest) = body.strip_prefix(b"\xFE\xFF") {
        return decode_utf16(rest, true).map(std::borrow::Cow::Owned);
    }
    if let Some(rest) = body.strip_prefix(b"\xFF\xFE") {
        return decode_utf16(rest, false).map(std::borrow::Cow::Owned);
    }
    if let Some(rest) = body.strip_prefix(b"\xEF\xBB\xBF") {
        return Ok(std::borrow::Cow::Borrowed(rest));
    }
    if body.len() >= 4 {
        if body[0] == 0 {
            return if body[1] != 0 {
                decode_utf16(body, true)
            } else {
                decode_utf32(body, true)
            }
            .map(std::borrow::Cow::Owned);
        }
        if body[1] == 0 {
            return if body[2] != 0 || body[3] != 0 {
                decode_utf16(body, false)
            } else {
                decode_utf32(body, false)
            }
            .map(std::borrow::Cow::Owned);
        }
    } else if body.len() == 2 {
        if body[0] == 0 {
            return decode_utf16(body, true).map(std::borrow::Cow::Owned);
        }
        if body[1] == 0 {
            return decode_utf16(body, false).map(std::borrow::Cow::Owned);
        }
    }
    Ok(std::borrow::Cow::Borrowed(body))
}

async fn handle_post(
    path: &str,
    request: Request<Incoming>,
    shared: &PageShared,
    db_slot: &Rc<RefCell<Option<Rc<Database>>>>,
) -> Result<Reply, Failure> {
    check_host(request.headers(), shared)?;
    check_key(request.headers(), shared)?;
    let origin = request
        .headers()
        .get(ORIGIN)
        .map(|value| value.as_bytes())
        .unwrap_or(&[]);
    let origin_host = origin.strip_prefix(b"http://").unwrap_or(origin);
    if !shared
        .hosts
        .iter()
        .any(|host| host.as_bytes() == origin_host)
    {
        return Err(Refused::new(403, "this request came from another site").into());
    }
    let content_type = request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("text/plain");
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let length_text = request
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let valid_length =
        !length_text.is_empty() && length_text.bytes().all(|byte| byte.is_ascii_digit());
    let length = if valid_length {
        length_text.parse::<usize>().ok()
    } else {
        None
    };
    let Some(length) = length else {
        return Err(bad_json());
    };
    if media != "application/json" || length > MAX_BODY {
        return Err(bad_json());
    }
    let body = read_body(request, length).await?;
    let input = decode_json_bytes(&body)?;
    let value: Value = serde_json::from_slice(&input).map_err(|_| bad_json())?;
    let Value::Object(map) = value else {
        return Err(bad_json());
    };
    let fields: HashMap<String, String> = map
        .into_iter()
        .filter_map(|(key, value)| match value {
            Value::String(text) => Some((key, text)),
            _ => None,
        })
        .collect();
    let field = |name: &str| fields.get(name).map(String::as_str).unwrap_or("");
    let db = database(db_slot, &shared.settings)?;
    let control = Control::new(Rc::clone(&shared.settings), Rc::clone(&db));
    let said = match path {
        "/api/action" => {
            let id_ = fields
                .get("id")
                .map(String::as_str)
                .filter(|value| !value.is_empty());
            perform_action(&control, field("action"), id_).await?
        }
        "/api/message" => {
            let reply_to = fields
                .get("reply_to")
                .map(String::as_str)
                .filter(|value| !value.is_empty());
            let kind = if reply_to.is_some() {
                MessageType::Answer
            } else {
                MessageType::Finding
            };
            let sent = control
                .send(
                    field("task"),
                    field("to"),
                    field("body"),
                    Some(kind),
                    reply_to,
                )
                .map_err(map_control)?;
            format!("Sent to {}.", sent.recipient)
        }
        _ => return Err(Refused::new(404, "there is no such page").into()),
    };
    Ok(Reply::json(200, &json!({"message": said}), true))
}

async fn handle_request(
    request: Request<Incoming>,
    shared: Rc<PageShared>,
    db_slot: Rc<RefCell<Option<Rc<Database>>>>,
) -> HttpResponse {
    let method = request.method().clone();
    let raw_path = request.uri().path();
    let path = if raw_path.starts_with("//") {
        format!("/{}", raw_path.trim_start_matches('/'))
    } else {
        raw_path.to_string()
    };
    if method != Method::GET && method != Method::POST {
        return unsupported_method(method.as_str());
    }
    let close = method == Method::POST;
    let result = if method == Method::GET {
        handle_get(&path, &request, &shared, &db_slot).await
    } else {
        handle_post(&path, request, &shared, &db_slot).await
    };
    let reply = match result {
        Ok(reply) => reply,
        Err(failure) => failure_reply(failure, &path, close),
    };
    build_response(reply)
}
