mod common;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use ai_council::security::cache::{Headers, HttpRequest, HttpResponse, Transport, TransportError};
use ai_council::security::packages::{CERTIFICATE, MAX_PATH, Packages, Registries, SOCKET};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::UnixStream;
use tokio::task::LocalSet;
use tokio_rustls::TlsConnector;

const HOSTS: &[&str] = &["pypi.org", "hackage.haskell.org"];

#[derive(Clone, Debug)]
struct Asked {
    method: String,
    url: String,
    headers: HashMap<String, String>,
}

struct Registry {
    status: u16,
    headers: Vec<(String, String)>,
    away: bool,
    asked: RefCell<Vec<Asked>>,
}

impl Registry {
    fn new(status: u16, headers: &[(&str, &str)], away: bool) -> Rc<Self> {
        Rc::new(Self {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            away,
            asked: RefCell::new(Vec::new()),
        })
    }

    fn plain() -> Rc<Self> {
        Self::new(200, &[], false)
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.borrow().clone()
    }

    fn urls(&self) -> Vec<String> {
        self.asked()
            .into_iter()
            .map(|request| request.url)
            .collect()
    }
}

struct TestTransport {
    registry: Rc<Registry>,
}

#[async_trait(?Send)]
impl Transport for TestTransport {
    async fn handle_async_request(
        &self,
        mut request: HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        if let Ok(parsed) = reqwest::Url::parse(&request.url) {
            if let Some(host) = parsed.host_str() {
                request.headers.insert("host", host);
            }
        }
        self.registry.asked.borrow_mut().push(Asked {
            method: request.method.clone(),
            url: request.url.clone(),
            headers: request.headers.items().iter().cloned().collect(),
        });
        if self.registry.away {
            return Err(TransportError::new("no route"));
        }
        let mut headers = Headers::new();
        for (name, value) in &self.registry.headers {
            headers.append(name, value);
        }
        let body = Box::pin(stream::iter([
            Ok::<_, TransportError>(Bytes::from_static(b"to")),
            Ok(Bytes::from_static(b"ol")),
        ]));
        Ok(HttpResponse {
            status: self.registry.status,
            headers,
            body,
        })
    }
}

fn hosts() -> Registries {
    Registries {
        enabled: true,
        hosts: HOSTS.iter().map(|host| host.to_string()).collect(),
    }
}

fn get(path: &str) -> String {
    get_with(path, &[])
}

fn get_with(path: &str, headers: &[&str]) -> String {
    ask("GET", path, headers)
}

fn ask(method: &str, path: &str, headers: &[&str]) -> String {
    let mut lines = vec![format!("{method} {path} HTTP/1.1"), "Host: x".to_string()];
    for header in headers {
        lines.push((*header).to_string());
    }
    lines.push(String::new());
    lines.push(String::new());
    lines.join("\r\n")
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

enum TalkStream {
    Plain(UnixStream),
    Tls(tokio_rustls::client::TlsStream<UnixStream>),
}

impl AsyncRead for TalkStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TalkStream::Plain(stream) => Pin::new(stream).poll_read(cx, buffer),
            TalkStream::Tls(stream) => Pin::new(stream).poll_read(cx, buffer),
        }
    }
}

impl AsyncWrite for TalkStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            TalkStream::Plain(stream) => Pin::new(stream).poll_write(cx, buffer),
            TalkStream::Tls(stream) => Pin::new(stream).poll_write(cx, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TalkStream::Plain(stream) => Pin::new(stream).poll_flush(cx),
            TalkStream::Tls(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TalkStream::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            TalkStream::Tls(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

async fn read_until(
    stream: &mut TalkStream,
    buffer: &mut Vec<u8>,
    marker: &[u8],
) -> Result<(), String> {
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Err("connection closed before the answer was complete".to_string());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if has(buffer, marker) {
            return Ok(());
        }
    }
}

#[derive(Debug)]
struct Talked {
    answers: Vec<Vec<u8>>,
    unreachable: HashSet<String>,
}

#[allow(deprecated)]
async fn talk(
    registry: &Rc<Registry>,
    requests: &[String],
    tunnel: Option<&str>,
    name: Option<&str>,
) -> Result<Talked, String> {
    talk_kept(registry, requests, tunnel, name, None).await
}

#[allow(deprecated)]
async fn talk_kept(
    registry: &Rc<Registry>,
    requests: &[String],
    tunnel: Option<&str>,
    name: Option<&str>,
    kept: Option<&Path>,
) -> Result<Talked, String> {
    let packages = Packages::new(
        hosts(),
        Some(Rc::new(TestTransport {
            registry: registry.clone(),
        })),
        kept.map(Path::to_path_buf),
    );
    let way = packages.way().await.map_err(|error| error.to_string())?;
    let folder = way.folder.clone().expect("way folder");
    let unreachable = way.unreachable.clone();
    let answers = tokio::time::timeout(Duration::from_secs(5), async {
        let stream = UnixStream::connect(folder.join(SOCKET))
            .await
            .map_err(|error| error.to_string())?;
        let mut stream = TalkStream::Plain(stream);
        let mut answers = Vec::new();
        if let Some(tunnel) = tunnel {
            let greeting = format!("CONNECT {tunnel} HTTP/1.1\r\nHost: {tunnel}\r\n\r\n");
            stream
                .write_all(greeting.as_bytes())
                .await
                .map_err(|error| error.to_string())?;
            stream.flush().await.map_err(|error| error.to_string())?;
            let mut opened = Vec::new();
            read_until(&mut stream, &mut opened, b"\r\n\r\n").await?;
            let ok = has(&opened, b" 200 ");
            answers.push(opened);
            if ok {
                let ca = fs::read(folder.join(CERTIFICATE)).map_err(|error| error.to_string())?;
                let cert =
                    CertificateDer::from_pem_slice(&ca).map_err(|error| error.to_string())?;
                let mut roots = rustls::RootCertStore::empty();
                roots.add(cert).map_err(|error| error.to_string())?;
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let config = rustls::ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .map_err(|error| error.to_string())?
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                let connector = TlsConnector::from(Arc::new(config));
                let hostname = name.unwrap_or_else(|| tunnel.split(':').next().unwrap_or(tunnel));
                let server_name = ServerName::try_from(hostname.to_string())
                    .map_err(|error| error.to_string())?;
                let plain = match stream {
                    TalkStream::Plain(stream) => stream,
                    TalkStream::Tls(_) => unreachable!(),
                };
                let tls = connector
                    .connect(server_name, plain)
                    .await
                    .map_err(|error| error.to_string())?;
                stream = TalkStream::Tls(tls);
            }
        }
        for request in requests {
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|error| error.to_string())?;
            stream.flush().await.map_err(|error| error.to_string())?;
            let mut answer = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                let read = stream
                    .read(&mut chunk)
                    .await
                    .map_err(|error| error.to_string())?;
                if read == 0 {
                    break;
                }
                answer.extend_from_slice(&chunk[..read]);
                if answer.ends_with(b"0\r\n\r\n") || answer.ends_with(b"tool") {
                    break;
                }
            }
            answers.push(answer);
        }
        let _ = stream.shutdown().await;
        Ok::<_, String>(answers)
    })
    .await
    .map_err(|_| "timed out".to_string())??;
    let unreachable_values = unreachable.borrow().clone();
    drop(way);
    if folder.exists() {
        return Err("the folder of the way was not removed".to_string());
    }
    Ok(Talked {
        answers,
        unreachable: unreachable_values,
    })
}

#[tokio::test]
async fn test_downloads_through_a_tunnel() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(200, &[("etag", "\"1\""), ("set-cookie", "a=b")], false);
            let more = get_with(
                "/b",
                &[
                    "Accept: text/html",
                    "Cookie: code",
                    "X-Stolen: code",
                    "User-Agent: code",
                ],
            );
            let talked = talk(
                &registry,
                &[get("/simple/a/"), more],
                Some("pypi.org:443"),
                None,
            )
            .await
            .unwrap();
            let opened = &talked.answers[0];
            let first = &talked.answers[1];
            let second = &talked.answers[2];
            assert!(opened.starts_with(b"HTTP/1.1 200 "));
            assert!(first.starts_with(b"HTTP/1.1 200 "));
            assert!(has(second, b"to"));
            assert!(has(first, b"etag: \"1\""));
            assert!(!has(first, b"set-cookie"));
            assert_eq!(
                registry.urls(),
                vec!["https://pypi.org/simple/a/", "https://pypi.org/b"]
            );
            assert!(talked.unreachable.is_empty());
            let asked = registry.asked();
            assert_eq!(
                asked[0].headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
            assert_eq!(
                asked[1].headers.get("accept").map(String::as_str),
                Some("text/html")
            );
            assert!(!format!("{:?}", asked[1].headers).contains("code"));
        })
        .await;
}

#[tokio::test]
async fn test_another_customer_of_the_same_network_cannot_be_reached() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::plain();
            talk(
                &registry,
                &["GET /stolen HTTP/1.1\r\nHost: evil.example\r\n\r\n".to_string()],
                Some("pypi.org:443"),
                None,
            )
            .await
            .unwrap();
            let asked = registry.asked();
            assert_eq!(asked.len(), 1);
            let request = &asked[0];
            let parsed = reqwest::Url::parse(&request.url).unwrap();
            assert_eq!(parsed.host_str(), Some("pypi.org"));
            assert_eq!(
                request.headers.get("host").map(String::as_str),
                Some("pypi.org")
            );
        })
        .await;
}

#[tokio::test]
async fn test_the_certificate_is_only_for_registries() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::plain();
            let error = talk(&registry, &[], Some("pypi.org:443"), Some("evil.example"))
                .await
                .expect_err("the certificate must be refused for another name");
            let lower = error.to_lowercase();
            assert!(
                lower.contains("certificate") || lower.contains("name"),
                "unexpected error: {error}"
            );
            assert!(registry.asked().is_empty());
        })
        .await;
}

#[tokio::test]
async fn test_tunnels_that_are_refused() {
    LocalSet::new()
        .run_until(async {
            for tunnel in [
                "evil.example:443",
                "pypi.org:22",
                "pypi.org",
                "pypi.org.evil.example:443",
                "10.0.0.1:443",
                "me@pypi.org:443",
            ] {
                let registry = Registry::plain();
                let talked = talk(&registry, &[], Some(tunnel), None).await.unwrap();
                assert_eq!(talked.answers.len(), 1);
                assert!(talked.answers[0].starts_with(b"HTTP/1.1 403 "));
                assert!(registry.asked().is_empty());
            }
        })
        .await;
}

#[tokio::test]
async fn test_downloads_without_tls_are_asked_for_with_it() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(200, &[("content-length", "4")], false);
            let wanted = get_with(
                "http://hackage.haskell.org/package/a.tar.gz",
                &["Range: bytes=0-3"],
            );
            let again = get("http://PyPI.org:80/b");
            let talked = talk(&registry, &[wanted, again], None, None).await.unwrap();
            let answer = &talked.answers[0];
            let again = &talked.answers[1];
            assert!(answer.starts_with(b"HTTP/1.1 200 ") && answer.ends_with(b"\r\n\r\ntool"));
            assert!(again.ends_with(b"tool"));
            assert_eq!(
                registry.urls(),
                vec![
                    "https://hackage.haskell.org/package/a.tar.gz",
                    "https://pypi.org/b"
                ]
            );
            assert_eq!(
                registry.asked()[0].headers.get("range").map(String::as_str),
                Some("bytes=0-3")
            );
        })
        .await;
}

fn refused() -> Vec<String> {
    vec![
        get("/a?stolen=code"),
        get("/a#stolen=code"),
        get(&format!("/{}", "a".repeat(MAX_PATH))),
        format!("{}code", get_with("/a", &["Content-Length: 4"])),
        format!(
            "{}4\r\ncode\r\n0\r\n\r\n",
            get_with("/a", &["Transfer-Encoding: chunked"])
        ),
        format!("{}code", ask("POST", "/a", &["Content-Length: 4"])),
        ask("DELETE", "/a", &[]),
    ]
}

#[tokio::test]
async fn test_what_is_refused_within_a_tunnel() {
    LocalSet::new()
        .run_until(async {
            let mut requests = refused();
            requests.push(get("http://evil.example/"));
            requests.push(ask("CONNECT", "evil.example:443", &[]));
            for request in requests {
                let registry = Registry::plain();
                let talked = talk(&registry, &[request], Some("pypi.org:443"), None)
                    .await
                    .unwrap();
                assert_eq!(talked.answers.len(), 2);
                let answer = &talked.answers[1];
                assert!(answer.starts_with(b"HTTP/1.1 403 "));
                assert!(has(answer, b"pypi.org, hackage.haskell.org"));
                assert!(registry.asked().is_empty());
            }
        })
        .await;
}

#[tokio::test]
async fn test_what_is_refused_without_a_tunnel() {
    LocalSet::new()
        .run_until(async {
            let mut requests = refused()
                .into_iter()
                .map(|request| request.replacen(" /", " http://pypi.org/", 1))
                .collect::<Vec<_>>();
            for request in [
                get("http://evil.example/"),
                get("http://me@pypi.org/"),
                get("http://pypi.org:8080/"),
                get("https://pypi.org/"),
                get("file:///etc/passwd"),
                get("/etc/passwd"),
            ] {
                requests.push(request);
            }
            for request in requests {
                let registry = Registry::plain();
                let talked = talk(&registry, &[request.clone()], None, None)
                    .await
                    .unwrap();
                assert_eq!(talked.answers.len(), 1);
                assert!(
                    talked.answers[0].starts_with(b"HTTP/1.1 403 "),
                    "request {request:?} answered {:?}",
                    String::from_utf8_lossy(&talked.answers[0])
                );
                assert!(registry.asked().is_empty());
            }
        })
        .await;
}

#[tokio::test]
async fn test_a_question_about_a_file_has_no_content() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(200, &[("content-length", "4")], false);
            let request = ask("HEAD", "http://pypi.org/a", &["Connection: close"]);
            let talked = talk(&registry, &[request], None, None).await.unwrap();
            let answer = &talked.answers[0];
            let lower = String::from_utf8_lossy(answer).to_ascii_lowercase();
            assert!(lower.contains("content-length: 4"));
            assert!(answer.ends_with(b"\r\n\r\n"));
            assert_eq!(registry.asked()[0].method, "HEAD");
        })
        .await;
}

#[tokio::test]
async fn test_registries_that_do_not_answer_are_noticed() {
    LocalSet::new()
        .run_until(async {
            let cases = [
                (Registry::new(200, &[], true), 502u16),
                (Registry::new(503, &[], false), 503),
                (Registry::new(404, &[("retry-after", "86400")], false), 404),
            ];
            for (registry, status) in cases {
                let request = get_with("http://pypi.org/a", &["Connection: close"]);
                let talked = talk(&registry, &[request], None, None).await.unwrap();
                assert!(talked.answers[0].starts_with(format!("HTTP/1.1 {status} ").as_bytes()));
                assert_eq!(talked.unreachable, HashSet::from(["pypi.org".to_string()]));
            }
        })
        .await;
}

#[tokio::test]
async fn test_a_missing_package_is_no_problem_of_the_registry() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(404, &[], false);
            let talked = talk(&registry, &[get("http://pypi.org/a")], None, None)
                .await
                .unwrap();
            assert!(talked.unreachable.is_empty());
        })
        .await;
}

#[tokio::test]
async fn test_no_key_lies_next_to_the_certificate() {
    LocalSet::new()
        .run_until(async {
            let packages = Packages::new(hosts(), None, None);
            let way = packages.way().await.unwrap();
            let folder = way.folder.clone().expect("way folder");
            let found = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<HashSet<_>>();
            let allowed = [SOCKET, CERTIFICATE, "cacerts"]
                .into_iter()
                .map(str::to_string)
                .collect::<HashSet<_>>();
            assert!(found.is_subset(&allowed));
            let mode = fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
            let certificate = fs::read(folder.join(CERTIFICATE)).unwrap();
            assert!(!has(&certificate, b"PRIVATE"));
            drop(way);
            assert!(!folder.exists());
        })
        .await;
}

#[tokio::test]
async fn test_switched_off() {
    LocalSet::new()
        .run_until(async {
            let packages = Packages::new(Registries::default(), None, None);
            let way = packages.way().await.unwrap();
            assert!(way.folder.is_none());
        })
        .await;
}

#[tokio::test]
async fn test_a_download_with_a_length_is_kept_through_the_proxy() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(
                200,
                &[("content-length", "4"), ("cache-control", "max-age=600")],
                false,
            );
            let temp = tempfile::tempdir().unwrap();
            let kept = temp.path().join("packages");
            let request = get("http://pypi.org/a.whl");
            for _ in 0..2 {
                let talked = talk_kept(&registry, &[request.clone()], None, None, Some(&kept))
                    .await
                    .unwrap();
                assert!(talked.answers[0].starts_with(b"HTTP/1.1 200 "));
                assert!(talked.answers[0].ends_with(b"tool"));
            }
            assert_eq!(registry.asked().len(), 1);
            let names: Vec<String> = fs::read_dir(&kept)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names.iter().filter(|name| name.ends_with(".json")).count(),
                1
            );
            assert_eq!(
                names.iter().filter(|name| name.ends_with(".body")).count(),
                1
            );
        })
        .await;
}

#[tokio::test]
async fn test_a_request_without_accept_has_the_default_key() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(
                200,
                &[("content-length", "4"), ("cache-control", "max-age=600")],
                false,
            );
            let temp = tempfile::tempdir().unwrap();
            let kept = temp.path().join("packages");
            let default = get("http://pypi.org/a.whl");
            let explicit = get_with("http://pypi.org/a.whl", &["Accept: */*"]);
            talk_kept(&registry, &[default], None, None, Some(&kept))
                .await
                .unwrap();
            let talked = talk_kept(&registry, &[explicit], None, None, Some(&kept))
                .await
                .unwrap();
            assert!(talked.answers[0].ends_with(b"tool"));
            assert_eq!(registry.asked().len(), 1);
            let asked = registry.asked();
            assert_eq!(
                asked[0].headers.get("accept").map(String::as_str),
                Some("*/*")
            );
            assert_eq!(
                asked[0].headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
        })
        .await;
}

#[tokio::test]
async fn test_a_url_is_normalised_for_the_cache() {
    LocalSet::new()
        .run_until(async {
            let registry = Registry::new(
                200,
                &[("content-length", "4"), ("cache-control", "max-age=600")],
                false,
            );
            let temp = tempfile::tempdir().unwrap();
            let kept = temp.path().join("packages");
            let plain = get("http://pypi.org/a.whl");
            let dotted = get("http://pypi.org/dir/../a.whl");
            talk_kept(&registry, &[plain], None, None, Some(&kept))
                .await
                .unwrap();
            let talked = talk_kept(&registry, &[dotted], None, None, Some(&kept))
                .await
                .unwrap();
            assert!(talked.answers[0].ends_with(b"tool"));
            assert_eq!(registry.asked().len(), 1);
            assert_eq!(registry.asked()[0].url, "https://pypi.org/a.whl");
        })
        .await;
}
