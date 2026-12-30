//! Python module: `security/cache.py`.
//!
//! Keeps what was downloaded from the registries of packages, because every sandbox starts empty and asks for the same
//! files again. It only holds answers of the registries themselves, so nothing that runs in a sandbox can change them.

use std::collections::HashSet;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::{self, Stream};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::compat;

const CHUNK: usize = 65536;
const SPECIAL: &[&str] = &["range", "if-none-match", "if-modified-since"];
const CONDITIONS: &[(&str, &str)] = &[
    ("etag", "if-none-match"),
    ("last-modified", "if-modified-since"),
];

static MAX_AGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bmax-age=(\d+)").expect("max-age pattern"));
static INSISTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(no-cache|no-store|max-age=0)\b").expect("cache insist pattern")
});

/// The current time in seconds, `time.time` in Python.
pub type Clock = Arc<dyn Fn() -> f64>;

pub fn system_clock() -> Clock {
    Arc::new(crate::models::now)
}

/// Headers with lower-case names, like `httpx.Headers`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    items: Vec<(String, String)>,
}

impl Headers {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let mut found = self
            .items
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str());
        let first = found.next()?;
        let mut joined = first.to_string();
        for value in found {
            joined.push_str(", ");
            joined.push_str(value);
        }
        Some(joined)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn insert(&mut self, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        self.items.retain(|(key, _)| key != &name);
        self.items.push((name, value.to_string()));
    }

    pub fn append(&mut self, name: &str, value: &str) {
        self.items
            .push((name.to_ascii_lowercase(), value.to_string()));
    }

    pub fn items(&self) -> &[(String, String)] {
        &self.items
    }
}

/// A request as the office sends it to a registry, without a network of its own.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
}

impl HttpRequest {
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers: Headers::new(),
        }
    }
}

/// The stream of a response body.
pub type Body = Pin<Box<dyn Stream<Item = Result<Bytes, TransportError>> + 'static>>;

pub struct HttpResponse {
    pub status: u16,
    pub headers: Headers,
    pub body: Body,
}

pub fn empty_body() -> Body {
    Box::pin(stream::empty())
}

pub fn bytes_body(data: impl Into<Bytes>) -> Body {
    let data = data.into();
    Box::pin(stream::once(async move { Ok(data) }))
}

/// A transport did not answer, `httpx.TransportError` in Python.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TransportError(pub String);

impl TransportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// An HTTP transport below `Cache` and `Packages`, `httpx.AsyncBaseTransport` in Python.
#[async_trait(?Send)]
pub trait Transport {
    async fn handle_async_request(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, TransportError>;

    async fn aclose(&self) {}
}

#[derive(Debug)]
struct Kept {
    headers: Headers,
    checked: f64, // when it was stored, or when the registry said that it is still right
    name: String, // of the file with the body
    body: File,   // already open, so that nobody can take it away any more
}

impl Kept {
    fn lasts(&self) -> u64 {
        let said = self.headers.get("cache-control").unwrap_or_default();
        if said.contains("no-cache") {
            return 0;
        }
        MAX_AGE
            .captures(&said)
            .and_then(|found| found.get(1))
            .map(|value| value.as_str().parse::<u64>().unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// An HTTP transport in front of another one, `behind`, that asks the registries.
///
/// A whole file is kept and used again for as long as the registry allows (`max-age`). After that the registry is asked
/// whether it is still right; if it cannot be reached, the kept one is used. A program that wants a part of a file, has
/// one already or insists on a new one gets the answer of the registry. Nothing that goes wrong with the kept files
/// makes a download fail.
pub struct Cache {
    folder: PathBuf,
    behind: RcTransport,
    clock: Clock,
}

type RcTransport = std::rc::Rc<dyn Transport>;

impl Cache {
    pub fn new(folder: impl Into<PathBuf>, behind: RcTransport, clock: Option<Clock>) -> Self {
        Self {
            folder: folder.into(),
            behind,
            clock: clock.unwrap_or_else(system_clock),
        }
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn find(&self, key: &str) -> Option<Kept> {
        let place = self.folder.join(format!("{key}.json"));
        let text = fs::read_to_string(&place).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let object = value.as_object()?;
        let entries = object.get("headers")?.as_array()?;
        let mut headers = Headers::new();
        for entry in entries {
            let pair = entry.as_array()?;
            if pair.len() != 2 {
                return None;
            }
            headers.append(pair[0].as_str()?, pair[1].as_str()?);
        }
        let checked = match object.get("checked")? {
            Value::Number(number) => number.as_f64()?,
            Value::String(text) => text.parse::<f64>().ok()?,
            _ => return None,
        };
        let name = object.get("body")?.as_str()?.to_string();
        let size = match object.get("size")? {
            Value::Number(number) => number.as_u64()?,
            _ => return None,
        };
        let body = File::open(self.folder.join(&name)).ok()?;
        let actual = body.metadata().ok()?.len();
        if actual == size {
            Some(Kept {
                headers,
                checked,
                name,
                body,
            })
        } else {
            None
        }
    }

    fn use_kept(&self, key: &str, kept: Kept) -> HttpResponse {
        let now = self.now();
        let _ = touch(&self.folder.join(format!("{key}.json")), now); // see `sweep`
        HttpResponse {
            status: 200,
            headers: kept.headers,
            body: file_body(kept.body),
        }
    }

    fn save(&self, key: &str, headers: &Headers, name: &str) {
        save(&self.folder, key, headers, name, &self.clock);
    }
}

#[async_trait(?Send)]
impl Transport for Cache {
    async fn handle_async_request(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        let wanted = &request.headers;
        let control = wanted.get("cache-control").unwrap_or_default();
        let insists = INSISTS.is_match(&control);
        if request.method != "GET" || insists || SPECIAL.iter().any(|name| wanted.contains(name)) {
            return self.behind.handle_async_request(request).await;
        }
        let same = format!(
            "{}\n{}\n{}",
            request.url,
            wanted.get("accept").as_deref().unwrap_or(""),
            wanted.get("accept-encoding").as_deref().unwrap_or("")
        );
        let key = sha256_hex(same.as_bytes());
        let kept = self.find(&key);
        if let Some(found) = &kept {
            if self.now() < found.checked + found.lasts() as f64 {
                let found = kept.expect("kept entry");
                return Ok(self.use_kept(&key, found));
            }
        }
        let outgoing = match &kept {
            Some(found) => if_changed(&request, found),
            None => request,
        };
        let answer = match self.behind.handle_async_request(outgoing).await {
            Ok(answer) => answer,
            Err(error) => {
                if let Some(found) = kept {
                    return Ok(self.use_kept(&key, found));
                }
                return Err(error);
            }
        };
        if let Some(found) = kept {
            if answer.status == 304 {
                drop(answer);
                self.save(&key, &found.headers, &found.name);
                return Ok(self.use_kept(&key, found));
            }
            drop(found);
        }
        if answer.status != 200
            || answer
                .headers
                .get("cache-control")
                .map(|said| said.contains("no-store"))
                .unwrap_or(false)
        {
            return Ok(answer);
        }
        let headers = answer.headers.clone();
        let body = Keeping::new(
            &self.folder,
            self.clock.clone(),
            key,
            headers.clone(),
            answer.body,
        );
        Ok(HttpResponse {
            status: 200,
            headers,
            body: Box::pin(body),
        })
    }

    async fn aclose(&self) {
        self.behind.aclose().await;
    }
}

struct Keeping {
    folder: PathBuf,
    clock: Clock,
    key: String,
    headers: Headers,
    behind: Body,
    path: PathBuf,
    file: Option<File>,
    expected: Option<u64>,
    received: u64,
}

impl Keeping {
    fn new(folder: &Path, clock: Clock, key: String, headers: Headers, behind: Body) -> Self {
        let path = folder.join(format!("{key}-{}.body", Uuid::new_v4().simple()));
        let mut file = None;
        if fs::create_dir_all(folder).is_ok() {
            file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .ok();
        }
        let expected = headers
            .get("content-length")
            .and_then(|value| value.trim().parse::<u64>().ok());
        let mut keeping = Self {
            folder: folder.to_path_buf(),
            clock,
            key,
            headers,
            behind,
            path,
            file,
            expected,
            received: 0,
        };
        if keeping.expected == Some(0) {
            keeping.finish();
        }
        keeping
    }

    fn finish(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            let name = self
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            save(&self.folder, &self.key, &self.headers, &name, &self.clock);
        }
    }

    fn give_up(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            remove(&self.path);
        }
    }
}

impl Stream for Keeping {
    type Item = Result<Bytes, TransportError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.behind).poll_next(cx) {
            Poll::Ready(Some(Ok(part))) => {
                let failed = match self.file.as_mut() {
                    Some(file) => file.write_all(&part).is_err(),
                    None => false,
                };
                if failed {
                    self.give_up();
                } else if self.file.is_some() {
                    self.received += part.len() as u64;
                    if self.expected == Some(self.received) {
                        self.finish();
                    }
                }
                Poll::Ready(Some(Ok(part)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.give_up();
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                if self
                    .expected
                    .is_some_and(|expected| expected != self.received)
                {
                    self.give_up();
                } else {
                    self.finish();
                }
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        self.give_up();
    }
}

fn file_body(file: File) -> Body {
    Box::pin(stream::unfold(Some(file), |state| async move {
        let mut file = state?;
        let mut buffer = vec![0u8; CHUNK];
        match file.read(&mut buffer) {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok(Bytes::from(buffer)), Some(file)))
            }
            Err(error) => Some((Err(TransportError::new(error.to_string())), None)),
        }
    }))
}

fn if_changed(request: &HttpRequest, kept: &Kept) -> HttpRequest {
    let mut headers = request.headers.clone();
    for (has, asks) in CONDITIONS {
        if let Some(value) = kept.headers.get(has) {
            headers.insert(asks, &value);
        }
    }
    HttpRequest {
        method: request.method.clone(),
        url: request.url.clone(),
        headers,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn save(folder: &Path, key: &str, headers: &Headers, name: &str, clock: &Clock) {
    let place = folder.join(format!("{key}.json"));
    let new = folder.join(format!("{key}-{}.new", Uuid::new_v4().simple()));
    let before = fs::read_to_string(&place)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| {
            value
                .get("body")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let result = (|| -> io::Result<()> {
        let size = fs::metadata(folder.join(name))?.len();
        let mut said = Map::new();
        let pairs = headers
            .items()
            .iter()
            .map(|(key, value)| json!([key, value]))
            .collect::<Vec<_>>();
        said.insert("headers".to_string(), Value::Array(pairs));
        said.insert("checked".to_string(), json!((clock)()));
        said.insert("body".to_string(), Value::String(name.to_string()));
        said.insert("size".to_string(), json!(size));
        fs::write(&new, compat::json_dumps(&Value::Object(said)))?;
        touch(&new, (clock)())?;
        fs::rename(&new, &place)?;
        Ok(())
    })();
    if result.is_err() {
        remove(&new);
        return;
    }
    if let Some(before) = before {
        if before != name && before.starts_with(key) {
            remove(&folder.join(before));
        }
    }
}

fn remove(path: &Path) {
    let _ = fs::remove_file(path);
}

fn system_time(seconds: f64) -> io::Result<SystemTime> {
    if !seconds.is_finite() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "time is not finite",
        ));
    }
    let whole = Duration::from_secs_f64(seconds.abs());
    if seconds >= 0.0 {
        UNIX_EPOCH.checked_add(whole)
    } else {
        UNIX_EPOCH.checked_sub(whole)
    }
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "time out of range"))
}

fn touch(path: &Path, seconds: f64) -> io::Result<()> {
    let time = system_time(seconds)?;
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time))
}

fn modified(path: &Path) -> Option<f64> {
    let time = fs::metadata(path).ok()?.modified().ok()?;
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => Some(duration.as_secs_f64()),
        Err(error) => Some(-error.duration().as_secs_f64()),
    }
}

/// Remove what was not used since this time (`time.time()`), and return how many answers that were.
pub fn sweep(folder: &Path, before: f64) -> usize {
    let mut old = Vec::new();
    let mut used = HashSet::new();
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.ends_with(".json") {
                continue;
            }
            let mut name = String::new();
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    if let Some(body) = value.get("body").and_then(Value::as_str) {
                        if let Some(base) = Path::new(body).file_name() {
                            name = base.to_string_lossy().into_owned();
                        }
                    }
                }
            }
            if let Some(time) = modified(&path) {
                if time < before {
                    old.push(path);
                    remove(&folder.join(&name));
                } else {
                    used.insert(name);
                }
            }
        }
    }
    for path in &old {
        remove(path);
    }
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !(file_name.ends_with(".body") || file_name.ends_with(".new")) {
                continue;
            }
            if used.contains(&file_name) {
                continue;
            }
            if let Some(time) = modified(&path) {
                if time < before {
                    remove(&path);
                }
            }
        }
    }
    old.len()
}
