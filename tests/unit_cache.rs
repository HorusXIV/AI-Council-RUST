mod common;

use std::cell::Cell;
use std::collections::HashMap;
use std::fs::{self, FileTimes};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use ai_council::security::cache::{
    Cache, Clock, HttpRequest, HttpResponse, Transport, TransportError, sweep,
};
use ai_council::security::packages::ReqwestTransport;
use async_trait::async_trait;
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const URL: &str = "https://pypi.org/a.whl";

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct Asked {
    method: String,
    url: String,
    headers: HashMap<String, String>,
}

struct State {
    status: u16,
    headers: Vec<(String, String)>,
    parts: Vec<Vec<u8>>,
    away: bool,
    broken: bool,
    slow: bool,
    asked: Vec<Asked>,
    raw: Vec<String>,
    log: Option<Arc<Mutex<Vec<String>>>>,
}

#[derive(Clone)]
struct Registry {
    state: Arc<Mutex<State>>,
    base: String,
}

fn pairs(headers: &[(&str, &str)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.replace('_', "-").to_ascii_lowercase(),
                value.to_string(),
            )
        })
        .collect()
}

impl Registry {
    async fn new(parts: &[&[u8]], status: u16, headers: &[(&str, &str)]) -> Self {
        let state = Arc::new(Mutex::new(State {
            status,
            headers: pairs(headers),
            parts: parts.iter().map(|part| part.to_vec()).collect(),
            away: false,
            broken: false,
            slow: false,
            asked: Vec::new(),
            raw: Vec::new(),
            log: None,
        }));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local registry");
        let addr = listener.local_addr().expect("registry address");
        let serving = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let state = serving.clone();
                tokio::spawn(async move {
                    serve(stream, state).await;
                });
            }
        });
        Self {
            state,
            base: format!("http://{addr}"),
        }
    }

    fn set_status(&self, status: u16) {
        self.state.lock().unwrap().status = status;
    }

    fn set_parts(&self, parts: &[&[u8]]) {
        self.state.lock().unwrap().parts = parts.iter().map(|part| part.to_vec()).collect();
    }

    fn set_headers(&self, headers: &[(&str, &str)]) {
        self.state.lock().unwrap().headers = pairs(headers);
    }

    fn set_away(&self, away: bool) {
        self.state.lock().unwrap().away = away;
    }

    fn set_broken(&self, broken: bool) {
        self.state.lock().unwrap().broken = broken;
    }

    fn set_slow(&self, slow: bool) {
        self.state.lock().unwrap().slow = slow;
    }

    fn set_log(&self, log: Option<Arc<Mutex<Vec<String>>>>) {
        self.state.lock().unwrap().log = log;
    }

    fn asked(&self) -> Vec<Asked> {
        self.state.lock().unwrap().asked.clone()
    }

    fn raw(&self) -> Vec<String> {
        self.state.lock().unwrap().raw.clone()
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 => "Moved Permanently",
        304 => "Not Modified",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) => return,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let (status, headers, parts, away, broken, slow, log) = {
        let mut state = state.lock().unwrap();
        state
            .raw
            .push(String::from_utf8_lossy(&buffer).into_owned());
        (
            state.status,
            state.headers.clone(),
            state.parts.clone(),
            state.away,
            state.broken,
            state.slow,
            state.log.clone(),
        )
    };
    if away {
        return;
    }
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    let has_length = headers.iter().any(|(name, _)| name == "content-length");
    for (name, value) in &headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_length && status != 304 && status != 204 && status != 101 {
        let length = if broken { total + 10 } else { total };
        head.push_str(&format!("content-length: {length}\r\n"));
    }
    head.push_str("connection: close\r\n\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for (index, part) in parts.iter().enumerate() {
        if let Some(log) = &log {
            log.lock()
                .unwrap()
                .push(format!("sent b'{}'", String::from_utf8_lossy(part)));
        }
        if stream.write_all(part).await.is_err() {
            return;
        }
        let _ = stream.flush().await;
        if slow && index + 1 < parts.len() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    let _ = stream.shutdown().await;
}

struct LocalTransport {
    inner: ReqwestTransport,
    registry: Registry,
}

impl LocalTransport {
    fn new(registry: Registry) -> Self {
        Self {
            inner: ReqwestTransport::new().expect("build local transport"),
            registry,
        }
    }
}

#[async_trait(?Send)]
impl Transport for LocalTransport {
    async fn handle_async_request(
        &self,
        mut request: HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        let parsed = reqwest::Url::parse(&request.url)
            .map_err(|error| TransportError::new(error.to_string()))?;
        if let Some(host) = parsed.host_str() {
            request.headers.insert("host", host);
        }
        {
            let mut state = self.registry.state.lock().unwrap();
            state.asked.push(Asked {
                method: request.method.clone(),
                url: request.url.clone(),
                headers: request.headers.items().iter().cloned().collect(),
            });
        }
        let mut path = parsed.path().to_string();
        if let Some(query) = parsed.query() {
            path.push('?');
            path.push_str(query);
        }
        request.url = format!("{}{}", self.registry.base, path);
        self.inner.handle_async_request(request).await
    }
}

#[derive(Clone)]
struct TestClock {
    now: Rc<Cell<f64>>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            now: Rc::new(Cell::new(1_000_000.0)),
        }
    }

    fn now(&self) -> f64 {
        self.now.get()
    }

    fn advance(&self, seconds: f64) {
        self.now.set(self.now.get() + seconds);
    }

    fn clock(&self) -> Clock {
        let now = self.now.clone();
        Arc::new(move || now.get())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Fetched {
    status: u16,
    body: Vec<u8>,
    headers: HashMap<String, String>,
}

async fn fetch(
    registry: &Registry,
    folder: &Path,
    clock: &TestClock,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Fetched, TransportError> {
    let transport = Rc::new(LocalTransport::new(registry.clone()));
    let cache = Cache::new(folder.to_path_buf(), transport, Some(clock.clock()));
    let mut request = HttpRequest::new(method, url);
    request.headers.insert("accept-encoding", "identity");
    for (name, value) in headers {
        request.headers.insert(&name.replace('_', "-"), value);
    }
    let mut answer = cache.handle_async_request(request).await?;
    let status = answer.status;
    let mut found = HashMap::new();
    for (name, value) in answer.headers.items() {
        found.insert(name.clone(), value.clone());
    }
    let mut body = Vec::new();
    while let Some(part) = answer.body.next().await {
        body.extend_from_slice(&part?);
    }
    Ok(Fetched {
        status,
        body,
        headers: found,
    })
}

async fn get(
    registry: &Registry,
    folder: &Path,
    clock: &TestClock,
    headers: &[(&str, &str)],
) -> Fetched {
    fetch(registry, folder, clock, "GET", URL, headers)
        .await
        .expect("fetch")
}

fn files(folder: &Path) -> Vec<PathBuf> {
    fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(folder) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push(path);
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, &mut found);
    found.sort();
    found
}

fn set_mtime(path: &Path, seconds: f64) {
    let time = UNIX_EPOCH + Duration::from_secs_f64(seconds);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open for mtime");
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time))
        .expect("set mtime");
}

#[tokio::test]
async fn test_the_same_file_is_downloaded_once() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[
            ("cache_control", "public, max-age=600"),
            ("content_type", "a/b"),
            ("x_other", "1"),
        ],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let first = get(&registry, &folder, &clock, &[]).await;
    clock.advance(599.0);
    let second = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(second, first);
    assert_eq!(
        (first.status, first.body.as_slice()),
        (200, b"tool".as_slice())
    );
    assert_eq!(
        first.headers.get("content-type").map(String::as_str),
        Some("a/b")
    );
    assert_eq!(first.headers.get("x-other").map(String::as_str), Some("1"));
    assert_eq!(registry.asked().len(), 1);
}

#[tokio::test]
async fn test_compressed_content_stays_as_it_is() {
    let registry = Registry::new(
        &[b"\x1f\x8b not really"],
        200,
        &[
            ("content_encoding", "gzip"),
            ("cache_control", "max-age=600"),
        ],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let first = get(&registry, &folder, &clock, &[]).await;
    let second = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (first.status, first.body.clone()),
        (second.status, second.body)
    );
    assert_eq!(first.body, b"\x1f\x8b not really");
    assert_eq!(registry.asked().len(), 1);
}

#[tokio::test]
async fn test_what_is_old_is_confirmed() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[
            ("cache_control", "max-age=600"),
            ("etag", "\"1\""),
            ("last_modified", "yesterday"),
        ],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    clock.advance(601.0);
    registry.set_status(304);
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
    let asked = registry.asked();
    assert_eq!(
        asked[1].headers.get("if-none-match").map(String::as_str),
        Some("\"1\"")
    );
    assert_eq!(
        asked[1]
            .headers
            .get("if-modified-since")
            .map(String::as_str),
        Some("yesterday")
    );
    clock.advance(599.0);
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
    assert_eq!(registry.asked().len(), 2);
}

#[tokio::test]
async fn test_without_an_age_it_is_always_confirmed() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("etag", "\"1\"")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    registry.set_status(304);
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
    assert_eq!(registry.asked().len(), 2);
}

#[tokio::test]
async fn test_what_changed_replaces_the_old() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[("cache_control", "max-age=600"), ("etag", "\"1\"")],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    clock.advance(601.0);
    registry.set_parts(&[b"new"]);
    registry.set_headers(&[("cache_control", "max-age=600"), ("etag", "\"2\"")]);
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"new");
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"new");
    assert_eq!(registry.asked().len(), 2);
}

#[tokio::test]
async fn test_a_package_that_was_removed() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[("cache_control", "max-age=600"), ("etag", "\"1\"")],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    clock.advance(601.0);
    registry.set_status(404);
    registry.set_parts(&[b"gone"]);
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (404, b"gone".as_slice())
    );
}

#[tokio::test]
async fn test_nothing_to_confirm_it_with() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    registry.set_parts(&[b"new"]);
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"new");
    let asked = registry.asked();
    assert!(!asked[1].headers.contains_key("if-none-match"));
    assert!(!asked[1].headers.contains_key("if-modified-since"));
}

#[tokio::test]
async fn test_without_internet_the_kept_one_is_used() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("etag", "\"1\"")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    clock.advance(1_000_000.0);
    registry.set_away(true);
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
    let other = fetch(
        &registry,
        &folder,
        &clock,
        "GET",
        "https://pypi.org/other",
        &[],
    )
    .await;
    assert!(other.is_err());
}

#[tokio::test]
async fn test_only_whole_files_are_kept() {
    for status in [404u16, 500, 301, 206] {
        let registry =
            Registry::new(&[b"to", b"ol"], status, &[("cache_control", "max-age=600")]).await;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("cache");
        let clock = TestClock::new();
        assert_eq!(get(&registry, &folder, &clock, &[]).await.status, status);
        assert_eq!(get(&registry, &folder, &clock, &[]).await.status, status);
        assert_eq!(registry.asked().len(), 2);
        assert!(files(&folder).is_empty());
    }
}

#[tokio::test]
async fn test_what_must_not_be_kept() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[("cache_control", "no-store, max-age=600")],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    assert!(files(&folder).is_empty());
}

#[tokio::test]
async fn test_other_requests_go_straight_to_the_registry() {
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("GET", vec![("range", "bytes=0-1")]),
        ("GET", vec![("if_none_match", "\"1\"")]),
        ("GET", vec![("if_modified_since", "yesterday")]),
        ("HEAD", vec![]),
    ];
    for (method, special) in cases {
        let registry =
            Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("cache");
        let clock = TestClock::new();
        fetch(&registry, &folder, &clock, method, URL, &special)
            .await
            .unwrap();
        get(&registry, &folder, &clock, &[]).await;
        fetch(&registry, &folder, &clock, method, URL, &special)
            .await
            .unwrap();
        assert_eq!(registry.asked().len(), 3);
        let asked = registry.asked();
        for (name, _) in &special {
            assert!(asked[2].headers.contains_key(&name.replace('_', "-")));
        }
    }
}

#[tokio::test]
async fn test_what_makes_requests_different() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    get(&registry, &folder, &clock, &[("accept", "text/html")]).await;
    get(&registry, &folder, &clock, &[("accept_encoding", "gzip")]).await;
    fetch(
        &registry,
        &folder,
        &clock,
        "GET",
        &format!("{URL}.metadata"),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(registry.asked().len(), 4);
    get(
        &registry,
        &folder,
        &clock,
        &[("accept", "text/html"), ("user_agent", "another")],
    )
    .await;
    assert_eq!(registry.asked().len(), 4);
}

#[tokio::test]
async fn test_what_breaks_off_is_not_kept() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    registry.set_broken(true);
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let broken = fetch(&registry, &folder, &clock, "GET", URL, &[]).await;
    assert!(broken.is_err());
    assert!(files(&folder).is_empty());
    registry.set_broken(false);
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"tool");
}

#[tokio::test]
async fn test_a_reader_that_stops_early() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    registry.set_slow(true);
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let transport = Rc::new(LocalTransport::new(registry.clone()));
    let cache = Cache::new(folder.clone(), transport, Some(clock.clock()));
    let mut request = HttpRequest::new("GET", URL);
    request.headers.insert("accept-encoding", "identity");
    let mut answer = cache.handle_async_request(request).await.unwrap();
    let first = answer.body.next().await;
    assert!(matches!(first, Some(Ok(_))));
    drop(answer);
    assert!(files(&folder).is_empty());
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"tool");
}

#[tokio::test]
async fn test_the_body_is_passed_on_while_it_arrives() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let registry = Registry::new(&[b"1", b"2"], 200, &[("cache_control", "max-age=600")]).await;
    registry.set_slow(true);
    registry.set_log(Some(log.clone()));
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let transport = Rc::new(LocalTransport::new(registry.clone()));
    let cache = Cache::new(folder, transport, Some(clock.clock()));
    let mut request = HttpRequest::new("GET", URL);
    request.headers.insert("accept-encoding", "identity");
    let mut answer = cache.handle_async_request(request).await.unwrap();
    while let Some(part) = answer.body.next().await {
        let part = part.unwrap();
        log.lock()
            .unwrap()
            .push(format!("got b'{}'", String::from_utf8_lossy(&part)));
    }
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen, vec!["sent b'1'", "got b'1'", "sent b'2'", "got b'2'"]);
}

#[tokio::test]
async fn test_damaged_files_do_no_harm() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    for file in files(&folder) {
        fs::write(&file, b"\xff").unwrap();
    }
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
}

#[tokio::test]
async fn test_a_folder_that_cannot_be_written() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    fs::write(&folder, "a file").unwrap();
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    let clock = TestClock::new();
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"tool".as_slice())
    );
}

#[tokio::test]
async fn test_sweeping() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[("cache_control", "max-age=9000000")],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    fetch(&registry, &folder, &clock, "GET", &format!("{URL}2"), &[])
        .await
        .unwrap();
    clock.advance(1000.0);
    get(&registry, &folder, &clock, &[]).await;
    assert_eq!(sweep(&folder, clock.now() - 500.0), 1);
    assert_eq!(registry.asked().len(), 2);
    get(&registry, &folder, &clock, &[]).await;
    assert_eq!(registry.asked().len(), 2);
    fetch(&registry, &folder, &clock, "GET", &format!("{URL}2"), &[])
        .await
        .unwrap();
    assert_eq!(registry.asked().len(), 3);
    assert_eq!(sweep(&folder, clock.now() + 1.0), 2);
    assert!(files(&folder).is_empty());
    assert_eq!(sweep(&temp.path().join("none"), clock.now()), 0);
}

#[tokio::test]
async fn test_sweeping_leaves_a_download_that_is_still_running() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    clock.advance(1000.0);
    let running = folder.join("running.body");
    fs::write(&running, b"half").unwrap();
    assert_eq!(sweep(&folder, clock.now()), 1);
    assert_eq!(files(&folder), vec![running]);
}

#[tokio::test]
async fn test_a_program_can_insist_on_a_new_one() {
    for said in ["no-cache", "max-age=0", "no-transform, no-store"] {
        let registry =
            Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("cache");
        let clock = TestClock::new();
        get(&registry, &folder, &clock, &[]).await;
        registry.set_parts(&[b"new"]);
        let answer = get(&registry, &folder, &clock, &[("cache_control", said)]).await;
        assert_eq!(answer.body, b"new");
        let answer = get(
            &registry,
            &folder,
            &clock,
            &[("cache_control", "no-transform")],
        )
        .await;
        assert_eq!(answer.body, b"tool");
        assert_eq!(registry.asked().len(), 2);
    }
}

#[tokio::test]
async fn test_a_file_that_was_cut_off_is_downloaded_again() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[("cache_control", "max-age=600")]).await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    let body = files(&folder)
        .into_iter()
        .find(|path| path.extension().is_some_and(|ext| ext == "body"))
        .expect("body file");
    fs::write(&body, b"to").unwrap();
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"tool");
    assert_eq!(registry.asked().len(), 2);
}

#[tokio::test]
async fn test_sweeping_leaves_an_old_file_that_is_still_used() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[("cache_control", "max-age=9000000")],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    get(&registry, &folder, &clock, &[]).await;
    let body = files(&folder)
        .into_iter()
        .find(|path| path.extension().is_some_and(|ext| ext == "body"))
        .expect("body file");
    set_mtime(&body, clock.now());
    clock.advance(1000.0);
    get(&registry, &folder, &clock, &[]).await;
    assert_eq!(sweep(&folder, clock.now() - 500.0), 0);
    assert_eq!(get(&registry, &folder, &clock, &[]).await.body, b"tool");
    assert_eq!(registry.asked().len(), 1);
}

#[tokio::test]
async fn test_repeated_headers_are_joined() {
    let registry = Registry::new(
        &[b"to", b"ol"],
        200,
        &[
            ("cache_control", "max-age=600"),
            ("cache_control", "no-store"),
        ],
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("cache");
    let clock = TestClock::new();
    let answer = get(&registry, &folder, &clock, &[]).await;
    assert_eq!(answer.body, b"tool");
    assert!(files(&folder).is_empty());
}

#[tokio::test]
async fn test_the_transport_does_not_follow_redirects() {
    let registry = Registry::new(&[b"to", b"ol"], 302, &[("location", "/elsewhere")]).await;
    let transport = ReqwestTransport::new().expect("transport");
    let answer = transport
        .handle_async_request(HttpRequest::new("GET", format!("{}/a", registry.base)))
        .await
        .expect("answer");
    assert_eq!(answer.status, 302);
    assert_eq!(
        answer.headers.get("location").as_deref(),
        Some("/elsewhere")
    );
    let raw = registry.raw();
    assert_eq!(raw.len(), 1);
    let lower = raw[0].to_lowercase();
    assert!(lower.contains(&format!(
        "user-agent: ai-council/{}",
        env!("CARGO_PKG_VERSION")
    )));
}

#[tokio::test]
async fn test_the_transport_reports_a_short_body() {
    let registry = Registry::new(&[b"to", b"ol"], 200, &[]).await;
    registry.set_broken(true);
    let transport = ReqwestTransport::new().expect("transport");
    let mut answer = transport
        .handle_async_request(HttpRequest::new("GET", format!("{}/a", registry.base)))
        .await
        .expect("headers");
    let mut failed = false;
    while let Some(part) = answer.body.next().await {
        if part.is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed);
}
