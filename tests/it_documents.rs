mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener as StdListener, TcpStream as StdStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ai_council::direct::{Direct, DirectError, DirectOptions};
use ai_council::documents::intake::{Taken, id, take_in};
use ai_council::documents::library::{Entry, Library, Source};
use ai_council::documents::ocr::{Ocr, PictureReader, What};
use ai_council::documents::pages::{Kind, Page};
use ai_council::documents::reader::{PageSource, Reader, ReaderError, Unreadable};
use ai_council::models::parse;
use async_trait::async_trait;
use common::base;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WORDS: &str = "The office finished 42 tasks in December, and more of them are waiting.";
/// One large pixel over the whole page.
const GREY: &str = "q 595 0 0 842 0 0 cm\nBI /W 1 /H 1 /CS /G /BPC 8 ID \x7f EI Q\n";

fn skip(reason: &str) {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn documents_ready() -> bool {
    let missing = base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
        return false;
    }
    if !base::user_session_available() {
        skip("no user session (XDG_RUNTIME_DIR)");
        return false;
    }
    if base::which("pdftotext").is_none() {
        skip("pdftotext is not installed");
        return false;
    }
    true
}

/// A small PDF file with these texts, one for each page; GREY is a picture.
fn pdf(pages: &[&[&str]]) -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            (0..pages.len())
                .map(|index| format!("{} 0 R", 4 + 2 * index))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for (index, page) in pages.iter().enumerate() {
        let mut parts = String::new();
        for (number, part) in page.iter().enumerate() {
            if *part == GREY {
                parts.push_str(GREY);
            } else {
                parts.push_str(&format!(
                    "BT /F1 12 Tf 60 {} Td ({part}) Tj ET\n",
                    700 - 20 * number
                ));
            }
        }
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * index
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}endstream",
            parts.len(),
            parts
        ));
    }
    let mut text = "%PDF-1.4\n".to_string();
    let mut at = Vec::new();
    for (number, content) in objects.iter().enumerate() {
        at.push(text.len());
        text.push_str(&format!("{} 0 obj\n{content}\nendobj\n", number + 1));
    }
    let table: String = at.iter().map(|a| format!("{a:010} 00000 n \n")).collect();
    text.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n{table}",
        at.len() + 1
    ));
    let start = text.find("xref").expect("xref");
    text.push_str(&format!(
        "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        at.len() + 1
    ));
    text.into_bytes()
}

struct Opened {
    reader: Reader,
    file: PathBuf,
    folder: TempDir,
}

fn opened() -> Opened {
    let folder = tempfile::tempdir().expect("create temporary folder");
    let file = folder.path().join("it's a report.pdf");
    let pages: [&[&str]; 4] = [&[WORDS], &[GREY], &[GREY, WORDS], &[]];
    fs::write(&file, pdf(&pages)).expect("write PDF");
    let (_config, mut settings) = base::settings_fixture();
    settings.root = folder.path().to_path_buf();
    settings.slice = base::slice();
    let reader = Reader::new(Rc::new(settings));
    Opened {
        reader,
        file,
        folder,
    }
}

fn unreadable_message(error: &ReaderError) -> Option<&str> {
    match error {
        ReaderError::Unreadable(Unreadable(message)) => Some(message),
        _ => None,
    }
}

#[tokio::test]
async fn test_what_is_on_each_page() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let found = opened.reader.pages(&opened.file).await.expect("read pages");
    let kinds: Vec<Kind> = found.iter().map(|page| page.kind).collect();
    assert_eq!(
        kinds,
        vec![Kind::Text, Kind::Scan, Kind::Mixed, Kind::Empty]
    );
    assert_eq!(found[0].text.trim(), WORDS);
    assert_eq!(found[2].text.trim(), WORDS);
}

#[tokio::test]
async fn test_a_page_as_a_picture() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let picture = opened
        .reader
        .picture(&opened.file, 1)
        .await
        .expect("read page as picture");
    assert!(picture.starts_with(b"\x89PNG"));
    let height = u32::from_be_bytes(picture[20..24].try_into().expect("PNG height"));
    assert_eq!(height, 2200);
    let error = opened
        .reader
        .picture(&opened.file, 99)
        .await
        .expect_err("page 99 does not exist");
    assert!(matches!(error, ReaderError::Unreadable(_)));
}

#[tokio::test]
async fn test_what_cannot_be_read() {
    if !documents_ready() {
        return;
    }
    let mut opened = opened();
    let broken = opened.folder.path().join("broken.pdf");
    fs::write(&broken, b"%PDF-1.4 nothing").expect("write broken PDF");
    let error = opened.reader.pages(&broken).await.expect_err("broken PDF");
    let message = unreadable_message(&error).expect("Unreadable");
    assert!(message.contains("broken.pdf cannot be read"), "{message}");
    opened.reader.max_pages = 3;
    let error = opened
        .reader
        .pages(&opened.file)
        .await
        .expect_err("too many pages");
    let message = unreadable_message(&error).expect("Unreadable");
    assert!(message.contains("4 pages, more than 3"), "{message}");
}

#[tokio::test]
async fn test_what_a_program_leaves_is_not_trusted() {
    if !documents_ready() {
        return;
    }
    for left in [
        "ln -s /etc/passwd info",
        "mkdir info",
        "true",
        "head -c 200 /dev/zero > info",
    ] {
        let mut opened = opened();
        opened.reader.take_apart = left.to_string();
        opened.reader.max_text = 100;
        let error = opened
            .reader
            .pages(&opened.file)
            .await
            .expect_err("untrusted output");
        let message = unreadable_message(&error).expect("Unreadable");
        assert!(message.contains("info"), "{left}: {message}");
    }
}

struct SeenModel;

#[async_trait(?Send)]
impl PictureReader for SeenModel {
    async fn read(&self, png: &[u8]) -> Result<String, DirectError> {
        assert!(png.starts_with(b"\x89PNG"));
        tokio::task::yield_now().await;
        Ok("seen".to_string())
    }
}

struct BrokenModel;

#[async_trait(?Send)]
impl PictureReader for BrokenModel {
    async fn read(&self, _png: &[u8]) -> Result<String, DirectError> {
        Err(DirectError("no answer".to_string()))
    }
}

#[tokio::test]
async fn test_the_way_into_the_library() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let shelf = Library::new(":memory:").expect("library");
    let taken = take_in(&opened.file, &opened.reader, Some(&SeenModel), &shelf, None)
        .await
        .expect("take in");
    let entries = shelf.entries(&taken.document.id).expect("entries");
    assert_eq!(
        entries.iter().map(|entry| entry.source).collect::<Vec<_>>(),
        vec![Source::Native, Source::Ocr, Source::Ocr, Source::None]
    );
    assert_eq!(entries[1].text, "seen");
    assert!(entries[2].text.contains(WORDS) && entries[2].text.ends_with("seen"));
    assert_eq!(
        taken.document.name,
        opened
            .file
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(taken.document.pages, 4);
    assert_eq!(taken.read, 2);
    assert!(taken.missing.is_empty());
    let before = taken.document.id.clone();
    let again = take_in(&opened.file, &opened.reader, Some(&SeenModel), &shelf, None)
        .await
        .expect("take in again");
    assert_eq!(again.document.id, before);
}

async fn nobody_reads(opened: &Opened, ocr: Option<&dyn PictureReader>, why: &str) {
    let shelf = Library::new(":memory:").expect("library");
    let taken = take_in(&opened.file, &opened.reader, ocr, &shelf, None)
        .await
        .expect("take in");
    let missing: Vec<i64> = taken.missing.keys().copied().collect();
    assert_eq!(missing, vec![2, 3]);
    assert!(
        taken.missing.values().all(|said| said.contains(why)),
        "{:?}",
        taken.missing
    );
    let entries = shelf.entries(&taken.document.id).expect("entries");
    assert_eq!(
        entries.iter().map(|entry| entry.source).collect::<Vec<_>>(),
        vec![Source::Native, Source::None, Source::Native, Source::None]
    );
}

#[tokio::test]
async fn test_pictures_that_nobody_reads_are_named() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let broken: &dyn PictureReader = &BrokenModel;
    for (model, why) in [
        (None::<&dyn PictureReader>, "no OCR model may see it"),
        (Some(broken), "no answer"),
    ] {
        nobody_reads(&opened, model, why).await;
    }
}

// -- the commands as a program ---------------------------------------------------------------------

const BIN: &str = env!("CARGO_BIN_EXE_ai-council");
static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("serialize string")
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        if name == "local.toml" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

#[derive(Clone, Debug)]
struct SeenDocRequest {
    authorization: Option<String>,
    body: Value,
}

struct MockState {
    requests: Mutex<Vec<SeenDocRequest>>,
}

struct MockServer {
    url: String,
    state: Arc<MockState>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn read_doc_request(stream: &mut StdStream) -> Option<(Option<String>, Value)> {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buffer.len() < header_end + length {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = serde_json::from_slice::<Value>(&buffer[header_end..header_end + length]).ok()?;
    let authorization = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("authorization") {
            Some(value.trim().to_string())
        } else {
            None
        }
    });
    Some((authorization, body))
}

fn respond_doc(stream: &mut StdStream, status: u16, content_type: &str, body: &str) {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn handle_doc_request(mut stream: StdStream, state: &MockState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some((authorization, body)) = read_doc_request(&mut stream) else {
        return;
    };
    state.requests.lock().expect("requests").push(SeenDocRequest {
        authorization,
        body: body.clone(),
    });
    let schema = body
        .pointer("/response_format/json_schema/schema/properties")
        .and_then(Value::as_object);
    let content = if schema.is_some_and(|properties| properties.contains_key("answer")) {
        json!({
            "answer": "It is \u{1b}[31m there.",
            "passages": [1, 9],
        })
        .to_string()
    } else {
        "the scanned \u{1b}[31m needle".to_string()
    };
    let answer = json!({
        "choices": [{"message": {"content": content}, "finish_reason": "stop"}],
    })
    .to_string();
    respond_doc(&mut stream, 200, "application/json", &answer);
}

impl MockServer {
    fn new() -> Self {
        let listener = StdListener::bind("127.0.0.1:0").expect("bind mock server");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking listener");
        let state = Arc::new(MockState {
            requests: Mutex::new(Vec::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => handle_doc_request(stream, &thread_state),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        MockServer {
            url: format!("http://{address}/v1"),
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<SeenDocRequest> {
        self.state.requests.lock().expect("requests").clone()
    }

    fn count(&self) -> usize {
        self.state.requests.lock().expect("requests").len()
    }

    fn clear(&self) {
        self.state.requests.lock().expect("requests").clear();
    }

    fn models(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter_map(|request| {
                request
                    .body
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct TestRoot {
    folder: TempDir,
    path: PathBuf,
    gitconfig: PathBuf,
    slice: String,
}

impl TestRoot {
    fn new(server: &MockServer) -> Self {
        let folder = tempfile::tempdir().expect("create root folder");
        let path = folder.path().join("root");
        let real = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for name in ["config", "agents"] {
            copy_folder(&real.join(name), &path.join(name));
        }
        let key = folder.path().join("key");
        fs::write(&key, "sk-secret").expect("write key");
        let number = COUNTER.fetch_add(1, Ordering::SeqCst);
        let slice = format!("aictest{}-{number}.slice", std::process::id());
        fs::write(
            path.join("config/local.toml"),
            format!(
                "slice = {}\n[providers.planet-express]\nbase_url = {}\napi_key_file = {}\n[web]\nport = 0\n",
                toml_string(&slice),
                toml_string(&server.url),
                toml_string(key.to_str().expect("key path")),
            ),
        )
        .expect("write local config");
        let gitconfig = base::write_gitconfig(folder.path());
        TestRoot {
            folder,
            path,
            gitconfig,
            slice,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn local(&self) -> PathBuf {
        self.path.join("config/local.toml")
    }

    fn allow(&self, yes: bool) {
        let text = fs::read_to_string(self.local()).expect("read local config");
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| !line.starts_with("fhnw_allowed = "))
            .collect();
        fs::write(
            self.local(),
            format!("fhnw_allowed = {yes}\n{}\n", kept.join("\n")),
        )
        .expect("write local config");
    }
}

fn call(root: &TestRoot, args: &[&str]) -> (i32, String) {
    let output = Command::new(BIN)
        .args(args)
        .env("AI_COUNCIL_ROOT", root.path())
        .env("GIT_CONFIG_GLOBAL", &root.gitconfig)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run ai-council");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

fn first_id(said: &str) -> String {
    said.lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .last()
        .unwrap_or("")
        .to_string()
}

fn two_words() -> (String, String) {
    let mut words = WORDS.split_whitespace();
    (
        words.next().expect("first word").to_string(),
        words.next().expect("second word").to_string(),
    )
}

#[test]
fn test_the_commands() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let file = opened.file.to_string_lossy().into_owned();
    root.allow(false);
    let (code, said) = call(&root, &["read", &file]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("4 pages"), "{said}");
    assert!(said.contains("2, 3"), "{said}");
    assert!(said.contains("fhnw_allowed"), "{said}");
    assert_eq!(server.count(), 0);
    assert_eq!(
        call(&root, &["find", "needle"]),
        (1, "Nothing found.\n".to_string())
    );
    root.allow(true);
    let (code, said) = call(&root, &["read", &file]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("2 of them read by the OCR model"), "{said}");
    assert_eq!(server.models(), vec!["glm-ocr", "glm-ocr"]);
    let (code, said) = call(&root, &["find", "scanned", "needle"]);
    assert_eq!(code, 0, "{said}");
    assert!(
        said.contains("it's a report.pdf, page 2 (read from a picture)"),
        "{said}"
    );
    assert!(!said.contains('\x1b'), "{said:?}");
    let id_ = first_id(&said);
    let (_, all) = call(&root, &["documents", &id_]);
    assert!(all.contains(WORDS), "{all}");
    let (_, page_two) = call(&root, &["documents", &id_, "--page", "2"]);
    assert!(!page_two.contains(WORDS), "{page_two}");
    let (_, listed) = call(&root, &["documents"]);
    assert!(listed.contains(&id_), "{listed}");
    assert_eq!(call(&root, &["documents", &id_, "--remove"]).0, 0);
    let (_, listed) = call(&root, &["documents"]);
    assert!(!listed.contains(&id_), "{listed}");
    assert_eq!(call(&root, &["documents", &id_]).0, 1);
    assert!(opened.file.exists());
}

#[test]
fn test_a_question() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let file = opened.file.to_string_lossy().into_owned();
    assert_eq!(
        call(&root, &["ask", "Where is the needle?"]),
        (1, "Nothing in the library fits this question.\n".to_string())
    );
    assert_eq!(call(&root, &["read", &file]).0, 0);
    server.clear();
    root.allow(false);
    let (code, said) = call(&root, &["ask", "Where is the needle?"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("Not asked: "), "{said}");
    assert!(said.contains("fhnw_allowed"), "{said}");
    assert_eq!(server.count(), 0);
    root.allow(true);
    let (code, said) = call(&root, &["ask", "Where", "is the needle?"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("It is  [31m there."), "{said}");
    assert_eq!(server.models(), vec!["dsv41-flash"]);
    assert_eq!(
        said.matches("it's a report.pdf, page ").count(),
        1,
        "{said}"
    );
    assert!(said.contains("(read from a picture)"), "{said}");
    let id_ = said
        .split_whitespace()
        .last()
        .expect("document id")
        .to_string();
    assert_eq!(
        call(&root, &["ask", "--document", &id_, "What is this?"]).0,
        0
    );
    assert_eq!(
        call(&root, &["ask", "--document", "missing", "What is this?"]).0,
        1
    );
}

#[test]
fn test_a_job_with_documents() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let file = opened.file.to_string_lossy().into_owned();
    assert_eq!(call(&root, &["read", &file]).0, 0);
    let source = base::init_repo(&opened.folder.path().join("source"), &[]);
    let source_text = source.to_string_lossy().into_owned();
    let nowhere = opened.folder.path().join("nowhere");
    let nowhere_text = nowhere.to_string_lossy().into_owned();
    let (first, second) = two_words();
    let (_, found) = call(&root, &["find", &first, &second]);
    let id_ = first_id(&found);
    let job = [
        "run",
        "--submit-only",
        "--repo",
        &source_text,
        "--data",
        "local_only",
        "Do what it says",
    ];
    let with_doc = |document: &str, extra_repo: Option<&str>| {
        let mut args: Vec<&str> = job.to_vec();
        args.push("--document");
        args.push(document);
        if let Some(repo) = extra_repo {
            args.push("--repo");
            args.push(repo);
        }
        call(&root, &args)
    };
    root.allow(false);
    assert_eq!(with_doc(&id_, None).0, 1, "nobody could read it");
    root.allow(true);
    assert_eq!(with_doc("missing", None).0, 1);
    assert_eq!(with_doc(&id_, Some(&nowhere_text)).0, 1);
    let artifacts = root.path().join("artifacts");
    let nested = fs::read_dir(&artifacts)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| fs::read_dir(entry.path()).map(|inner| inner.count()).unwrap_or(0))
                .sum::<usize>()
        })
        .unwrap_or(0);
    assert_eq!(nested, 0);
    let worktrees = fs::read_dir(root.path().join(".worktrees"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(worktrees, 0);
    let (code, said) = with_doc(&id_, None);
    assert_eq!(code, 0, "{said}");
    let mut handed = Vec::new();
    for entry in fs::read_dir(&artifacts).expect("artifacts") {
        let entry = entry.expect("artifact");
        let documents = entry.path().join("documents");
        if documents.is_dir() {
            for file in fs::read_dir(documents).expect("documents") {
                handed.push(file.expect("handed file").path());
            }
        }
    }
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert_eq!(
        handed[0].file_name().expect("file name").to_string_lossy(),
        "it-s-a-report.txt"
    );
    let text = fs::read_to_string(&handed[0]).expect("read handed document");
    assert!(text.contains(WORDS), "{text}");
}

#[test]
fn test_a_stopped_office_reads_nothing() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let file = opened.file.to_string_lossy().into_owned();
    assert_eq!(call(&root, &["pause", "planet-express"]).0, 0);
    let (code, said) = call(&root, &["read", &file]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("planet-express is paused"), "{said}");
    assert_eq!(server.count(), 0);
    let (first, second) = two_words();
    let (_, found) = call(&root, &["find", &first, &second]);
    let id_ = first_id(&found);
    let (_, asked) = call(
        &root,
        &["ask", "--document", &id_, "What about the words?"],
    );
    assert!(asked.contains("planet-express is paused"), "{asked}");
    let _ = call(&root, &["stop"]);
    assert_eq!(call(&root, &["read", &file]).0, 1);
    assert_eq!(call(&root, &["ask", "What?"]).0, 1);
    assert_eq!(server.count(), 0);
}

#[test]
fn test_one_broken_file_does_not_stop_the_others() {
    if !documents_ready() {
        return;
    }
    let opened = opened();
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let broken = opened.folder.path().join("broken.pdf");
    fs::write(&broken, b"nothing").expect("write broken PDF");
    let missing = opened.folder.path().join("missing.pdf");
    let broken = broken.to_string_lossy().into_owned();
    let missing = missing.to_string_lossy().into_owned();
    let file = opened.file.to_string_lossy().into_owned();
    let (code, said) = call(&root, &["read", &broken, &missing, &file]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("broken.pdf cannot be read"), "{said}");
    assert!(said.contains("missing.pdf"), "{said}");
    assert!(said.contains("4 pages"), "{said}");
}

#[test]
fn test_documents_never_go_to_an_external_provider() {
    let external = MockServer::new();
    let school = MockServer::new();
    let root = TestRoot::new(&school);
    let external_key = root.folder.path().join("external.key");
    let school_key = root.folder.path().join("school.key");
    fs::write(&external_key, "sk-external").expect("write external key");
    fs::write(&school_key, "sk-school").expect("write school key");
    let external_key_text = external_key.to_string_lossy().into_owned();
    let school_key_text = school_key.to_string_lossy().into_owned();
    fs::create_dir_all(root.path().join("state")).expect("create state folder");
    let library = Library::new(root.path().join("state").join("documents.db"))
        .expect("create document library");
    library
        .add(
            "doc1",
            "it's a report.pdf",
            &[Entry {
                number: 1,
                source: Source::Native,
                text: "The scanned needle is here.".to_string(),
            }],
        )
        .expect("add document");
    library.close().expect("close library");

    let only_external = format!(
        "slice = {}\nfhnw_allowed = true\n[providers.planet-express]\nenabled = false\n[providers.a]\nkind = \"claude\"\nreach = \"external\"\nenabled = true\nbase_url = {}\napi_key_file = {}\nmodels = [\"m\"]\n",
        toml_string(&root.slice),
        toml_string(&external.url),
        toml_string(&external_key_text),
    );
    fs::write(root.local(), only_external).expect("write local config");
    let (code, said) = call(&root, &["ask", "Where is the needle?"]);
    assert_eq!(code, 1, "{said}");
    assert!(
        said.contains("no provider with a model is switched on"),
        "{said}"
    );
    assert_eq!(external.count(), 0);
    assert_eq!(school.count(), 0);

    let with_school = format!(
        "slice = {}\nfhnw_allowed = true\n[providers.planet-express]\nenabled = false\n[providers.a]\nkind = \"claude\"\nreach = \"external\"\nenabled = true\nbase_url = {}\napi_key_file = {}\nmodels = [\"m\"]\n[providers.b]\nkind = \"opencode\"\nreach = \"fhnw\"\nenabled = true\nbase_url = {}\napi_key_file = {}\nmodels = [\"m\"]\n",
        toml_string(&root.slice),
        toml_string(&external.url),
        toml_string(&external_key_text),
        toml_string(&school.url),
        toml_string(&school_key_text),
    );
    fs::write(root.local(), with_school).expect("write local config");
    let (code, said) = call(&root, &["ask", "Where is the needle?"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("It is  [31m there."), "{said}");
    assert_eq!(external.count(), 0);
    let asked = school.requests();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        asked[0].authorization.as_deref(),
        Some("Bearer sk-school")
    );
    assert_eq!(asked[0].body["model"], json!("m"));
}

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("documents_intake")
        .join("reference.json");
    serde_json::from_str(&fs::read_to_string(path).expect("read fixture")).expect("parse fixture")
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| {
            let code = ch as u32;
            assert!(code <= 0xff, "not a Latin-1 character: {ch:?}");
            code as u8
        })
        .collect()
}

struct FixtureReader {
    found: Vec<Page>,
    pictures: BTreeMap<i64, Option<String>>,
    seen: RefCell<Vec<i64>>,
}

#[async_trait(?Send)]
impl PageSource for FixtureReader {
    async fn pages(&self, _pdf: &Path) -> Result<Vec<Page>, ReaderError> {
        Ok(self.found.clone())
    }

    async fn picture(&self, _pdf: &Path, number: i64) -> Result<Vec<u8>, ReaderError> {
        self.seen.borrow_mut().push(number);
        if let Some(Some(why)) = self.pictures.get(&number) {
            return Err(Unreadable(why.clone()).into());
        }
        let mut png = b"\x89PNG".to_vec();
        png.extend_from_slice(number.to_string().as_bytes());
        Ok(png)
    }
}

enum FixtureAnswer {
    Text(String),
    Error,
}

struct FixtureOcr {
    answers: BTreeMap<i64, FixtureAnswer>,
}

#[async_trait(?Send)]
impl PictureReader for FixtureOcr {
    async fn read(&self, png: &[u8]) -> Result<String, DirectError> {
        let number: i64 = String::from_utf8_lossy(&png[4..])
            .parse()
            .expect("page number in picture");
        match self.answers.get(&number).expect("answer for page") {
            FixtureAnswer::Text(text) => Ok(text.clone()),
            FixtureAnswer::Error => Err(DirectError("no answer".to_string())),
        }
    }
}

#[tokio::test]
async fn test_ids_and_intake_match_the_reference() {
    let data = fixture();
    let folder = tempfile::tempdir().expect("temporary folder");
    for case in data["id"].as_array().expect("id cases") {
        let path = folder.path().join("id-input");
        fs::write(&path, latin1(case["data"].as_str().expect("data"))).expect("write input");
        assert_eq!(
            id(&path).expect("id"),
            case["id"].as_str().expect("expected id")
        );
    }
    for case in data["take_in"].as_array().expect("take_in cases") {
        let input = &case["input"];
        let path = folder
            .path()
            .join(input["file"].as_str().expect("file name"));
        fs::write(&path, latin1(input["data"].as_str().expect("data"))).expect("write input");
        let found: Vec<Page> = input["pages"]
            .as_array()
            .expect("pages")
            .iter()
            .map(|value| parse(value.clone()).expect("page"))
            .collect();
        let mut pictures = BTreeMap::new();
        if let Some(entries) = input["pictures"].as_object() {
            for (number, value) in entries {
                let number: i64 = number.parse().expect("page number");
                let why = value.get("unreadable").and_then(Value::as_str);
                pictures.insert(number, why.map(str::to_string));
            }
        }
        let reader = FixtureReader {
            found,
            pictures,
            seen: RefCell::new(Vec::new()),
        };
        let ocr = match &input["ocr"] {
            Value::Null => None,
            Value::Object(answers) => {
                let mut parsed = BTreeMap::new();
                for (number, value) in answers {
                    let number: i64 = number.parse().expect("page number");
                    let answer = match value.as_str().expect("answer") {
                        "__error__" => FixtureAnswer::Error,
                        text => FixtureAnswer::Text(text.to_string()),
                    };
                    parsed.insert(number, answer);
                }
                Some(FixtureOcr { answers: parsed })
            }
            other => panic!("unexpected ocr: {other}"),
        };
        let library = Library::new(":memory:").expect("library");
        let at_once = input
            .get("at_once")
            .and_then(Value::as_u64)
            .map(|value| value as usize);
        let taken: Taken = take_in(&path, &reader, ocr.as_ref(), &library, at_once)
            .await
            .expect("take in");
        let result = &case["result"];
        assert_eq!(
            serde_json::to_value(&taken).expect("serialize taken"),
            result["taken"],
            "{}",
            input["name"]
        );
        let entries = library.entries(&taken.document.id).expect("entries");
        assert_eq!(
            serde_json::to_value(&entries).expect("serialize entries"),
            result["entries"],
            "{}",
            input["name"]
        );
        assert_eq!(
            serde_json::to_value(reader.seen.borrow().clone()).expect("serialize pictures"),
            result["pictures"],
            "{}",
            input["name"]
        );
    }
}

#[test]
fn test_the_questions_of_the_ocr_model() {
    assert_eq!(What::Text.to_string(), "Text Recognition:");
    assert_eq!(What::Table.to_string(), "Table Recognition:");
    assert_eq!(What::Formula.to_string(), "Formula Recognition:");
    assert_eq!(What::from_str("Table Recognition:").unwrap(), What::Table);
    assert_eq!(
        serde_json::to_value(What::Formula).expect("serialize"),
        json!("Formula Recognition:")
    );
}

struct SeenRequest {
    request_line: String,
    authorization: Option<String>,
    body: Value,
}

async fn serve_one(answer: &'static str) -> (String, tokio::task::JoinHandle<SeenRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buffer = Vec::new();
        let header_end = loop {
            let mut chunk = [0u8; 4096];
            let read = socket.read(&mut chunk).await.expect("read headers");
            assert!(read > 0, "client closed before headers");
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let headers = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while buffer.len() < header_end + length {
            let mut chunk = [0u8; 4096];
            let read = socket.read(&mut chunk).await.expect("read body");
            assert!(read > 0, "client closed before body");
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body =
            serde_json::from_slice(&buffer[header_end..header_end + length]).expect("JSON body");
        let mut lines = headers.lines();
        let request_line = lines.next().expect("request line").to_string();
        let authorization = headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("authorization") {
                Some(value.trim().to_string())
            } else {
                None
            }
        });
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            answer.len(),
            answer
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write response");
        socket.flush().await.expect("flush");
        SeenRequest {
            request_line,
            authorization,
            body,
        }
    });
    (format!("http://{address}/v1"), handle)
}

#[tokio::test]
async fn test_a_picture() {
    let (base_url, handle) =
        serve_one(r#"{"choices":[{"message":{"content":"Hello"},"finish_reason":"stop"}]}"#).await;
    let direct = Rc::new(Direct::new(&base_url, "sk-test", DirectOptions::default()));
    let ocr = Ocr::new(Rc::clone(&direct), "glm-ocr");
    let answer = ocr
        .read(b"picture", Some(What::Table))
        .await
        .expect("OCR answer");
    assert_eq!(answer, "Hello");
    direct.aclose().await;
    let seen = handle.await.expect("server");
    assert_eq!(seen.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(seen.authorization.as_deref(), Some("Bearer sk-test"));
    assert_eq!(seen.body["model"], json!("glm-ocr"));
    assert_eq!(seen.body["temperature"], json!(0));
    assert_eq!(seen.body["max_tokens"], json!(8000));
    let messages = seen.body["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], json!("user"));
    let content = messages[0]["content"].as_array().expect("content");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], json!("image_url"));
    assert_eq!(
        content[0]["image_url"]["url"],
        json!("data:image/png;base64,cGljdHVyZQ==")
    );
    assert_eq!(
        content[1],
        json!({"type": "text", "text": "Table Recognition:"})
    );
}
