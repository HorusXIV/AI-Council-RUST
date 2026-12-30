mod common;

use std::fs;
use std::future::Future;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use ai_council::config::Settings;
use ai_council::db::Database;
use ai_council::mailbox::mailbox::HUMAN;
use ai_council::models::TaskState as S;
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use ai_council::web::server::{KEY, Page};
use common::base;
use reqwest::header::HOST;
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::LocalSet;

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

struct Fixture {
    _root: TempDir,
    page: Page,
}

fn settings_with_state() -> (TempDir, Rc<Settings>) {
    let (root, mut settings) = base::settings_fixture();
    fs::create_dir_all(root.path().join("state")).unwrap();
    settings.web.port = 0;
    settings.slice = base::slice();
    (root, Rc::new(settings))
}

fn page_fixture() -> Fixture {
    let (root, settings) = settings_with_state();
    let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
    page.start().expect("start web page");
    Fixture {
        _root: root,
        page,
    }
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build client")
}

struct Browser {
    client: Client,
    base: String,
    key: String,
    origin: String,
}

impl Browser {
    fn new(page: &Page) -> Self {
        let base = format!("http://127.0.0.1:{}", page.port);
        let origin = format!("http://127.0.0.1:{}", page.port);
        Browser {
            client: client(),
            base,
            key: page.key.clone(),
            origin,
        }
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{}", self.base, path))
            .header(KEY, &self.key)
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.request(Method::GET, path).header("Origin", &self.origin)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.request(Method::POST, path).header("Origin", &self.origin)
    }

    async fn post_json(&self, path: &str, value: &Value) -> Response {
        self.post(path).json(value).send().await.expect("POST JSON")
    }
}

async fn click(browser: &Browser, action: &str, id_: &str, code: u16) -> Value {
    let reply = browser
        .post_json("/api/action", &json!({"action": action, "id": id_}))
        .await;
    let status = reply.status().as_u16();
    let text = reply.text().await.expect("read reply");
    assert_eq!(status, code, "{text}");
    serde_json::from_str(&text).expect("JSON reply")
}

#[tokio::test]
async fn test_nothing_without_the_key() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let client = client();
        let base = format!("http://127.0.0.1:{}", page.port);
        for path in [
            "/api/state".to_string(),
            "/api/task/t-1".to_string(),
            "/api/other".to_string(),
            "//api/state".to_string(),
            format!("/api/state?key={}", page.key),
        ] {
            let reply = client
                .get(format!("{base}{path}"))
                .send()
                .await
                .expect("GET without key");
            assert_eq!(reply.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        for header in [
            (KEY, "wrong".to_string()),
            (KEY, String::new()),
            ("Cookie", format!("council-{}={}", page.port, page.key)),
        ] {
            let reply = client
                .get(format!("{base}/api/state"))
                .header(header.0, header.1)
                .send()
                .await
                .expect("GET with wrong key");
            assert_eq!(
                reply.status(),
                StatusCode::UNAUTHORIZED,
                "{:?}",
                header.0
            );
        }
        let reply = client
            .post(format!("{base}/api/action"))
            .json(&json!({"action": "stop"}))
            .send()
            .await
            .expect("POST without key");
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        let mode = fs::metadata(page.settings.root.join("state/web.key"))
            .expect("key file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let again = Page::new(Rc::clone(&page.settings), Some(0)).expect("second page");
        assert_eq!(again.key, page.key);
        drop(again);
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_the_key_never_travels_where_another_program_could_get_it() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        assert_eq!(
            page.url(),
            format!("http://127.0.0.1:{}/#key={}", page.port, page.key)
        );
        let client = client();
        for path in ["/", "/app.js"] {
            let reply = client
                .get(format!("http://127.0.0.1:{}{path}", page.port))
                .send()
                .await
                .expect("GET static");
            assert_eq!(reply.status(), StatusCode::OK);
            assert!(!reply.headers().contains_key("set-cookie"));
            let text = reply.text().await.expect("static text");
            assert!(!text.contains(&page.key), "{path}");
        }
        let refused = client
            .request(
                Method::OPTIONS,
                format!("http://127.0.0.1:{}/api/state", page.port),
            )
            .send()
            .await
            .expect("OPTIONS");
        assert!(refused
            .headers()
            .keys()
            .all(|name| !name.as_str().starts_with("access-control")));
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_the_browser_gets_the_page_and_its_state() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let browser = Browser::new(page);
        let reply = browser.get("/").send().await.expect("GET /");
        assert_eq!(reply.status(), StatusCode::OK);
        let csp = reply
            .headers()
            .get("content-security-policy")
            .expect("CSP")
            .to_str()
            .expect("CSP text");
        assert!(csp.contains("script-src 'self'"), "{csp}");
        assert_eq!(
            reply
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            reply
                .headers()
                .get("cache-control")
                .and_then(|value| value.to_str().ok()),
            Some("no-cache")
        );
        let app = browser.get("/app.js").send().await.expect("GET app.js");
        let kind = app
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(kind.contains("javascript"), "{kind}");
        let state = browser
            .get("/api/state")
            .send()
            .await
            .expect("GET state");
        assert_eq!(state.status(), StatusCode::OK);
        let etag = state
            .headers()
            .get("etag")
            .expect("ETag")
            .to_str()
            .expect("ETag text")
            .to_string();
        let value: Value = state.json().await.expect("state JSON");
        assert_eq!(value["office"]["state"], "closed");
        let again = browser
            .get("/api/state")
            .header("If-None-Match", etag)
            .send()
            .await
            .expect("GET state again");
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert!(again.bytes().await.expect("empty body").is_empty());
        let doubled = browser
            .get("//api/state")
            .send()
            .await
            .expect("GET //api/state");
        assert_eq!(doubled.status(), StatusCode::OK);
        let doubled: Value = doubled.json().await.expect("doubled state JSON");
        assert_eq!(doubled["office"]["state"], "closed");
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_other_hosts_sites_and_files_are_refused() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let browser = Browser::new(page);
        for path in ["/", "/api/state"] {
            let reply = browser
                .request(Method::GET, path)
                .header(HOST, "evil.example")
                .send()
                .await
                .expect("GET evil host");
            assert_eq!(reply.status(), StatusCode::FORBIDDEN, "{path}");
        }
        for path in [
            "/api/other",
            "/../server.py",
            "/..%2fserver.py",
            "/server.py",
            "/static/",
            "/etc/passwd",
        ] {
            let reply = browser.get(path).send().await.expect("GET missing");
            assert_eq!(reply.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let act = json!({"action": "pause"});
        let reply = browser
            .request(Method::POST, "/api/action")
            .header("Origin", "http://evil.example")
            .json(&act)
            .send()
            .await
            .expect("POST evil origin");
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
        let reply = browser
            .request(Method::POST, "/api/action")
            .header("Origin", "")
            .json(&act)
            .send()
            .await
            .expect("POST empty origin");
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
        let reply = browser
            .post("/api/action")
            .body("action=pause")
            .send()
            .await
            .expect("POST form");
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let reply = browser
            .post_json("/api/action", &json!(["pause"]))
            .await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let reply = browser
            .post_json("/api/action", &json!({"action": "send"}))
            .await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let reply = browser
            .post_json("/api/action", &json!({"action": "approve"}))
            .await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let mut big = vec![b'{'];
        big.extend_from_slice(&vec![b' '; 70_000]);
        big.push(b'}');
        let reply = browser
            .post("/api/action")
            .header("Content-Type", "application/json")
            .body(big)
            .send()
            .await
            .expect("POST big body");
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_buttons_do_the_same_as_the_cli() {
    local(async {
        let (root, settings) = settings_with_state();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let store = TaskStore::new(Rc::clone(&db));
        let job = base::job(&store);
        let browser = Browser::new(&page);

        let reply = click(&browser, "pause", "", 200).await;
        assert!(reply["message"].is_string());
        assert_eq!(db.flag("paused").unwrap().as_deref(), Some("1"));
        click(&browser, "resume", "", 200).await;
        assert_eq!(db.flag("paused").unwrap(), None);
        click(&browser, "pause", "fhnw", 200).await;
        assert_eq!(
            db.value::<i64>("SELECT paused FROM providers", &[])
                .unwrap(),
            Some(1)
        );
        let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
        let first = ids["a"].clone();
        let second = ids["b"].clone();
        let reply = click(&browser, "retry", &first, 409).await;
        assert!(
            reply["error"]
                .as_str()
                .is_some_and(|message| message.contains("not NEEDS_HELP")),
            "{reply}"
        );
        store
            .transition(&first, S::NeedsHelp, "stuck", TaskFields::default())
            .unwrap();
        click(&browser, "retry", &first, 200).await;
        assert_eq!(store.get(&first).unwrap().state, S::Ready);
        click(&browser, "cancel", &second, 200).await;
        assert_eq!(store.get(&second).unwrap().state, S::Cancelled);
        click(&browser, "cancel", "t-none", 404).await;
        click(&browser, "cancel", &job.id, 200).await;
        assert_eq!(store.get(&first).unwrap().state, S::Cancelled);

        drop(browser);
        page.shutdown().await;
        drop(store);
        drop(db);
        drop(root);
    })
    .await;
}

#[tokio::test]
async fn test_writing_to_an_agent() {
    local(async {
        let (root, settings) = settings_with_state();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let store = TaskStore::new(Rc::clone(&db));
        let job = base::job(&store);
        let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
        let browser = Browser::new(&page);
        let message = json!({"task": task, "to": "ada", "body": "Use tabs"});
        let reply = browser.post_json("/api/message", &message).await;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(
            reply.json::<Value>().await.expect("message JSON"),
            json!({"message": "Sent to ada."})
        );
        let rows = db.all("SELECT * FROM messages", &[]).unwrap();
        let found: Vec<(String, String)> = rows
            .iter()
            .map(|row| (row.get("sender"), row.get("body")))
            .collect();
        assert_eq!(found, vec![(HUMAN.to_string(), "Use tabs".to_string())]);
        let mut wrong = message.clone();
        wrong["to"] = json!("nobody");
        let reply = browser.post_json("/api/message", &wrong).await;
        assert_eq!(reply.status(), StatusCode::CONFLICT);

        drop(browser);
        page.shutdown().await;
        drop(store);
        drop(db);
        drop(root);
    })
    .await;
}


struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn test_an_empty_key_file_is_replaced() {
    local(async {
        let (root, settings) = settings_with_state();
        let state = root.path().join("state");
        fs::write(state.join("web.key"), " \n\t").unwrap();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        assert!(!page.key.trim().is_empty());
        assert!(page.key.len() >= 32, "{}", page.key);
        let client = client();
        let reply = client
            .get(format!("http://127.0.0.1:{}/api/state", page.port))
            .send()
            .await
            .expect("GET state without key");
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        let mode = fs::metadata(state.join("web.key"))
            .expect("key file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_static_backup_files_are_not_served() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let directory = &*ai_council::web::server::STATIC;
        let mut created = None;
        for attempt in 0..100 {
            let candidate = directory.join(format!(
                "unserved-{}-{attempt}.bak",
                std::process::id()
            ));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(mut file) => {
                    file.write_all(b"secret").unwrap();
                    created = Some(RemoveOnDrop(candidate));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create unique probe file: {error}"),
            }
        }
        let guard = created.expect("unique probe file");
        let name = guard.0.file_name().unwrap().to_str().unwrap().to_string();
        let reply = client()
            .get(format!("http://127.0.0.1:{}/{name}", page.port))
            .send()
            .await
            .expect("GET static backup");
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        drop(guard);
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_an_oversized_header_is_refused() {
    local(async {
        let fixture = page_fixture();
        let port = fixture.page.port;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        let mut request = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Pad: ").into_bytes();
        request.extend(std::iter::repeat_n(b'a', 70_000));
        request.extend_from_slice(b"\r\n\r\n");
        let _ = stream.write_all(&request).await;
        let mut response = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response)).await;
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 431"), "{text:?}");
        fixture.page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_two_large_headers_are_accepted() {
    local(async {
        let fixture = page_fixture();
        let port = fixture.page.port;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        let mut request = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-A: "
        )
        .into_bytes();
        request.extend(std::iter::repeat_n(b'a', 34_000));
        request.extend_from_slice(b"\r\nX-B: ");
        request.extend(std::iter::repeat_n(b'b', 34_000));
        request.extend_from_slice(b"\r\n\r\n");
        stream.write_all(&request).await.expect("write request");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
            .await
            .expect("response in time")
            .expect("read response");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");
        fixture.page.shutdown().await;
    })
    .await;
}

async fn raw_request(port: i64, request: &[u8]) -> String {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
        .await
        .expect("connect");
    stream.write_all(request).await.expect("write request");
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
        .await
        .expect("response in time")
        .expect("read response");
    String::from_utf8_lossy(&response).into_owned()
}

#[tokio::test]
async fn test_an_oversized_request_line_is_refused() {
    local(async {
        let fixture = page_fixture();
        let port = fixture.page.port;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        let request = vec![b'A'; 65_537];
        stream.write_all(&request).await.expect("write request");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
            .await
            .expect("response in time")
            .expect("read response");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 414"), "{text:?}");
        fixture.page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_a_malformed_content_length_gets_the_json_refusal() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let body = b"{\n \"action\": \"pause\"\n}";
        let mut authenticated = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: abc\r\nConnection: close\r\n\r\n",
            page.key
        )
        .into_bytes();
        authenticated.extend_from_slice(body);
        let text = raw_request(port, &authenticated).await;
        assert!(text.starts_with("HTTP/1.1 400"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(lowered.contains("cache-control: no-cache"), "{text:?}");
        assert!(text.contains("a small JSON object is needed"), "{text:?}");

        let mut unknown_host = format!(
            "POST /api/action HTTP/1.1\r\nHost: evil.example\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: abc\r\n\r\n",
            page.key
        )
        .into_bytes();
        unknown_host.extend_from_slice(body);
        let text = raw_request(port, &unknown_host).await;
        assert!(text.starts_with("HTTP/1.1 403"), "{text:?}");

        let mut missing_key = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: abc\r\n\r\n"
        )
        .into_bytes();
        missing_key.extend_from_slice(body);
        let text = raw_request(port, &missing_key).await;
        assert!(text.starts_with("HTTP/1.1 401"), "{text:?}");
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_a_bom_before_json_is_accepted() {
    local(async {
        let (root, settings) = settings_with_state();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let browser = Browser::new(&page);
        let mut body = b"\xEF\xBB\xBF".to_vec();
        body.extend_from_slice(br#"{"action":"pause"}"#);
        let reply = browser
            .post("/api/action")
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .expect("POST BOM JSON");
        assert_eq!(reply.status(), StatusCode::OK);
        let value: Value = reply.json().await.expect("JSON reply");
        assert!(value["message"].is_string(), "{value}");
        assert_eq!(db.flag("paused").unwrap().as_deref(), Some("1"));
        drop(browser);
        page.shutdown().await;
        drop(db);
        drop(root);
    })
    .await;
}

#[tokio::test]
async fn test_more_than_99_headers_are_refused() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let mut accepted =
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n").into_bytes();
        for index in 0..97 {
            accepted.extend_from_slice(format!("X-H{index}: v\r\n").as_bytes());
        }
        accepted.extend_from_slice(b"\r\n");
        let text = raw_request(port, &accepted).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");

        let mut refused =
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n").into_bytes();
        for index in 0..98 {
            refused.extend_from_slice(format!("X-H{index}: v\r\n").as_bytes());
        }
        refused.extend_from_slice(b"\r\n");
        let text = raw_request(port, &refused).await;
        assert!(text.starts_with("HTTP/1.1 431"), "{text:?}");
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_a_comma_content_length_gets_the_json_refusal() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let body = b"{}";
        let mut authenticated = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 12,13\r\nConnection: close\r\n\r\n",
            page.key
        )
        .into_bytes();
        authenticated.extend_from_slice(body);
        let text = raw_request(port, &authenticated).await;
        assert!(text.starts_with("HTTP/1.1 400"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(lowered.contains("cache-control: no-cache"), "{text:?}");
        assert!(text.contains("a small JSON object is needed"), "{text:?}");

        let mut unknown_host = format!(
            "POST /api/action HTTP/1.1\r\nHost: evil.example\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 12,13\r\n\r\n",
            page.key
        )
        .into_bytes();
        unknown_host.extend_from_slice(body);
        let text = raw_request(port, &unknown_host).await;
        assert!(text.starts_with("HTTP/1.1 403"), "{text:?}");

        let mut missing_key = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 12,13\r\n\r\n"
        )
        .into_bytes();
        missing_key.extend_from_slice(body);
        let text = raw_request(port, &missing_key).await;
        assert!(text.starts_with("HTTP/1.1 401"), "{text:?}");
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_key_draft_symlink_is_not_followed() {
    local(async {
        let (root, settings) = settings_with_state();
        let state = root.path().join("state");
        let victim = root.path().join("victim.txt");
        fs::write(&victim, b"original").unwrap();
        let draft = state.join(format!("web.key.{}", std::process::id()));
        std::os::unix::fs::symlink(&victim, &draft).unwrap();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        assert_eq!(fs::read(&victim).unwrap(), b"original");
        assert!(!page.key.is_empty());
        assert!(!draft.exists());
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_an_existing_key_draft_is_replaced_safely() {
    local(async {
        let (root, settings) = settings_with_state();
        let state = root.path().join("state");
        let draft = state.join(format!("web.key.{}", std::process::id()));
        fs::write(&draft, b"old key").unwrap();
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o644)).unwrap();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        assert_ne!(page.key, "old key");
        assert!(!draft.exists());
        let mode = fs::metadata(state.join("web.key"))
            .expect("key file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_pipelined_request_before_a_refused_one_is_processed() {
    local(async {
        let (root, settings) = settings_with_state();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let port = page.port;
        let body = br#"{"action":"pause"}"#;
        let mut combined = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n",
            page.key,
            body.len()
        )
        .into_bytes();
        combined.extend_from_slice(body);
        combined.extend_from_slice(
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n").as_bytes(),
        );
        for index in 0..100 {
            combined.extend_from_slice(format!("X-H{index}: v\r\n").as_bytes());
        }
        combined.extend_from_slice(b"\r\n");
        let text = raw_request(port, &combined).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");
        assert_eq!(db.flag("paused").unwrap().as_deref(), Some("1"));

        let mut get_combined = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\nGET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
        )
        .into_bytes();
        for index in 0..100 {
            get_combined.extend_from_slice(format!("X-H{index}: v\r\n").as_bytes());
        }
        get_combined.extend_from_slice(b"\r\n");
        let text = raw_request(port, &get_combined).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");
        assert!(text.contains("HTTP/1.1 431"), "{text:?}");

        page.shutdown().await;
        drop(db);
        drop(root);
    })
    .await;
}

#[tokio::test]
async fn test_duplicate_zero_content_lengths_do_not_disable_limits() {
    local(async {
        let fixture = page_fixture();
        let port = fixture.page.port;
        let mut request = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n\
             GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Pad: "
        )
        .into_bytes();
        request.extend(std::iter::repeat_n(b'a', 70_000));
        request.extend_from_slice(b"\r\n\r\n");
        let text = raw_request(port, &request).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");
        assert!(text.contains("HTTP/1.1 431"), "{text:?}");
        fixture.page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_blank_lines_do_not_bypass_eof_or_hang() {
    local(async {
        let fixture = page_fixture();
        let port = fixture.page.port;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        stream
            .write_all(b"\r\n\r\n")
            .await
            .expect("write blank lines");
        stream.shutdown().await.expect("shutdown write half");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
            .await
            .expect("server closes after blank lines and EOF")
            .expect("read response");
        assert!(response.is_empty(), "{:?}", String::from_utf8_lossy(&response));

        let request = format!(
            "\r\n\r\nGET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        let text = raw_request(port, request.as_bytes()).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text:?}");
        fixture.page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_dangling_key_symlink_fails_cleanly() {
    local(async {
        let (root, settings) = settings_with_state();
        let state = root.path().join("state");
        let missing = root.path().join("does-not-exist");
        std::os::unix::fs::symlink(&missing, state.join("web.key")).unwrap();
        let error = match Page::new(Rc::clone(&settings), None) {
            Ok(_) => panic!("expected dangling web.key symlink to fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_conflicting_content_lengths_check_host_and_key_first() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let body = b"{}";

        let mut unknown_host = format!(
            "POST /api/action HTTP/1.1\r\nHost: evil.example\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 5\r\nContent-Length: 6\r\nConnection: close\r\n\r\n",
            page.key
        )
        .into_bytes();
        unknown_host.extend_from_slice(body);
        let text = raw_request(port, &unknown_host).await;
        assert!(text.starts_with("HTTP/1.1 403"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(lowered.contains("cache-control: no-cache"), "{text:?}");

        let mut missing_key = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 5\r\nContent-Length: 6\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        missing_key.extend_from_slice(body);
        let text = raw_request(port, &missing_key).await;
        assert!(text.starts_with("HTTP/1.1 401"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(lowered.contains("cache-control: no-cache"), "{text:?}");

        let mut authenticated = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 5\r\nContent-Length: 6\r\nConnection: close\r\n\r\n",
            page.key
        )
        .into_bytes();
        authenticated.extend_from_slice(body);
        let text = raw_request(port, &authenticated).await;
        assert!(text.starts_with("HTTP/1.1 400"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(lowered.contains("cache-control: no-cache"), "{text:?}");
        assert!(text.contains("a small JSON object is needed"), "{text:?}");

        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_utf16_json_with_bom_is_accepted() {
    local(async {
        let (root, settings) = settings_with_state();
        let page = Page::new(Rc::clone(&settings), None).expect("bind web page");
        page.start().expect("start web page");
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let browser = Browser::new(&page);

        let mut le_body = b"\xFF\xFE".to_vec();
        for unit in r#"{"action":"pause"}"#.encode_utf16() {
            le_body.extend_from_slice(&unit.to_le_bytes());
        }
        let reply = browser
            .post("/api/action")
            .header("Content-Type", "application/json")
            .body(le_body)
            .send()
            .await
            .expect("POST UTF-16 LE JSON");
        assert_eq!(reply.status(), StatusCode::OK);
        let value: Value = reply.json().await.expect("JSON reply");
        assert!(value["message"].is_string(), "{value}");
        assert_eq!(db.flag("paused").unwrap().as_deref(), Some("1"));

        let mut be_body = b"\xFE\xFF".to_vec();
        for unit in r#"{"action":"resume"}"#.encode_utf16() {
            be_body.extend_from_slice(&unit.to_be_bytes());
        }
        let reply = browser
            .post("/api/action")
            .header("Content-Type", "application/json")
            .body(be_body)
            .send()
            .await
            .expect("POST UTF-16 BE JSON");
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(db.flag("paused").unwrap(), None);

        let reply = browser
            .post("/api/action")
            .header("Content-Type", "application/json")
            .body(vec![0xFF, 0xFE, 0x7B])
            .send()
            .await
            .expect("POST truncated UTF-16 JSON");
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);

        drop(browser);
        page.shutdown().await;
        drop(db);
        drop(root);
    })
    .await;
}

#[tokio::test]
async fn test_an_oversized_post_body_is_refused_before_it_is_read() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let request = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: 100000000\r\n\r\n",
            page.key
        );
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write headers");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
            .await
            .expect("refused before the body arrives")
            .expect("read response");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 400"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(text.contains("a small JSON object is needed"), "{text:?}");
        page.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn test_a_chunked_post_is_refused_before_it_is_read() {
    local(async {
        let fixture = page_fixture();
        let page = &fixture.page;
        let port = page.port;
        let request = format!(
            "POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Council-Key: {}\r\n\
             Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\n\r\n",
            page.key
        );
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
            .await
            .expect("connect");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write headers");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
            .await
            .expect("refused before the chunked body arrives")
            .expect("read response");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 400"), "{text:?}");
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("content-security-policy:"), "{text:?}");
        assert!(text.contains("a small JSON object is needed"), "{text:?}");
        page.shutdown().await;
    })
    .await;
}
