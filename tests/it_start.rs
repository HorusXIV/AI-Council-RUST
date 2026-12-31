//! `ai-council start`: a talk, and then work without the person.

mod common;

use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ai_council::cli::start::{Choices, ChoiceResult, Terminal, choices, look};
use ai_council::db::Database;
use ai_council::models::{DataPolicy, TaskKind};
use ai_council::outline::{Outline, Person};
use ai_council::orchestrator::store::TaskStore;
use ai_council::references::place;
use common::base;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_ai-council");
static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Lea {
    answers: VecDeque<String>,
    asked: Vec<String>,
}

impl Lea {
    fn new(answers: &[&str]) -> Self {
        Lea {
            answers: answers.iter().map(|answer| (*answer).to_string()).collect(),
            asked: Vec::new(),
        }
    }
}

impl Person for Lea {
    fn say(&mut self, _text: &str) {}

    fn ask(&mut self, question: &str, _suggestion: &str) -> String {
        self.asked.push(question.to_string());
        self.answers.pop_front().expect("an answer")
    }

    fn show(&mut self, _outline: &Outline) {}
}

#[test]
fn test_all_ways_for_a_result() {
    let (folder, db) = base::db();
    let source = folder.path().join("project");
    let mut lea = Lea::new(&["1", "3", "2"]);
    let found: Choices = choices(&db, &source, &mut lea, false).expect("choices");
    assert_eq!(found.result, "github");
    assert!(found.copilot);
    assert_eq!(found.data, DataPolicy::ExternalAllowed);

    let mut lea = Lea::new(&["2", "2"]);
    let again = choices(&db, &source, &mut lea, true).expect("choices again");
    assert_eq!(again.result, "later");
    assert_eq!(again.data, DataPolicy::LocalOnly);
    assert!(!lea.asked[1].contains("GitHub"));
}

#[tokio::test]
async fn test_look_keeps_the_committed_project_and_references_and_leaves_no_clone() {
    let (_root, mut settings) = base::settings_fixture();
    let folder = tempfile::tempdir().expect("temporary folder");
    let source = base::init_repo(
        &folder.path().join("source"),
        &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")],
    );
    base::git(&source, &["config", "user.name", "Lea"]);
    base::git(&source, &["config", "user.email", "lea@example.org"]);
    fs::write(source.join("secret.txt"), "not committed").expect("write untracked file");
    let old = folder.path().join("old");
    fs::create_dir_all(&old).expect("create reference");
    fs::write(old.join("README.md"), "It adds numbers.").expect("write reference readme");
    fs::write(old.join("add.py"), "def add(): ...").expect("write reference program");
    fs::write(old.join(".env"), "PASSWORD=x").expect("write reference secret");
    settings.slice = base::slice();
    let tools: Vec<String> = Vec::new();
    let (commit, text) = tokio::task::LocalSet::new()
        .run_until(look(&settings, &source, &tools, &[old]))
        .await
        .expect("look at the project");
    assert!(!commit.is_empty());
    assert!(text.contains("app.py") && !text.contains("secret.txt"));
    assert!(text.contains("/references/old/add.py"));
    assert!(text.contains("It adds numbers.") && !text.contains("PASSWORD"));
    assert_eq!(
        fs::read_dir(settings.worktrees())
            .expect("worktrees folder")
            .count(),
        0,
        "the clone for the talk is gone"
    );
}

#[test]
fn test_the_person_sees_that_the_model_is_at_it() {
    let terminal = Terminal::new(Vec::<String>::new());
    let waiting = terminal.waiting();
    waiting.heard(6000);
    let out = terminal.output();
    assert!(out.contains("One moment"));
    assert!(out.contains("0 s, about 1000 words"));
}

// -- the command as a program ---------------------------------------------------------------------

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

struct TestRoot {
    _folder: tempfile::TempDir,
    path: PathBuf,
    gitconfig: PathBuf,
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
        let gitconfig = folder.path().join("gitconfig");
        fs::write(
            &gitconfig,
            "[user]\n\tname = Lea\n\temail = lea@example.org\n",
        )
        .expect("write gitconfig");
        TestRoot {
            _folder: folder,
            path,
            gitconfig,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn local(&self) -> PathBuf {
        self.path.join("config/local.toml")
    }
}

fn outline_json() -> String {
    json!({
        "objective": "--Add a \u{1b}[31mcache",
        "specification": "At most [b]10[/b].",
        "permitted_paths": ["src/**"],
        "checks": ["make test"],
        "acceptance_criteria": ["It is faster."],
    })
    .to_string()
}

struct MockState {
    requests: Mutex<Vec<Value>>,
    questions: AtomicUsize,
    script: Mutex<VecDeque<bool>>,
    always_fail: AtomicBool,
}

struct MockServer {
    url: String,
    state: Arc<MockState>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn read_request(stream: &mut TcpStream) -> Option<(Option<String>, Value)> {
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

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn handle_start_request(mut stream: TcpStream, state: &MockState) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some((authorization, body)) = read_request(&mut stream) else {
        return;
    };
    if authorization.as_deref() != Some("Bearer sk-secret") {
        respond(&mut stream, 401, "text/plain", "bad key");
        return;
    }
    let scripted = state.script.lock().expect("script").pop_front();
    if state.always_fail.load(Ordering::SeqCst) || scripted.unwrap_or(false) {
        respond(&mut stream, 400, "text/plain", "HTTP 503");
        return;
    }
    state.requests.lock().expect("requests").push(body.clone());
    let is_questions = body
        .pointer("/response_format/json_schema/schema/properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key("questions"));
    let content = if is_questions {
        let number = state.questions.fetch_add(1, Ordering::SeqCst);
        if number == 0 {
            json!({"questions": [{"question": "How big?", "suggestion": "ten"}]}).to_string()
        } else {
            json!({"questions": []}).to_string()
        }
    } else {
        outline_json()
    };
    let streaming = body
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if streaming {
        let piece = json!({
            "choices": [{"delta": {"content": content}, "finish_reason": null}],
        })
        .to_string();
        let stop = json!({
            "choices": [{"delta": {}, "finish_reason": "stop"}],
        })
        .to_string();
        let sse = format!("data: {piece}\n\ndata: {stop}\n\ndata: [DONE]\n\n");
        respond(&mut stream, 200, "text/event-stream", &sse);
    } else {
        let answer = json!({
            "choices": [{"message": {"content": content}, "finish_reason": "stop"}],
        })
        .to_string();
        respond(&mut stream, 200, "application/json", &answer);
    }
}

impl MockServer {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking listener");
        let state = Arc::new(MockState {
            requests: Mutex::new(Vec::new()),
            questions: AtomicUsize::new(0),
            script: Mutex::new(VecDeque::new()),
            always_fail: AtomicBool::new(false),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => handle_start_request(stream, &thread_state),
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

    fn reset_questions(&self) {
        self.state.questions.store(0, Ordering::SeqCst);
    }

    fn set_script(&self, flags: &[bool]) {
        *self.state.script.lock().expect("script") = flags.iter().copied().collect();
    }

    fn fail_always(&self) {
        self.state.always_fail.store(true, Ordering::SeqCst);
    }

    fn prompts(&self) -> Vec<String> {
        self.state
            .requests
            .lock()
            .expect("requests")
            .iter()
            .filter_map(|body| {
                body.pointer("/messages/0/content")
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

fn run_cli(
    root: &TestRoot,
    args: &[String],
    envs: &[(&str, String)],
    stdin: Option<&str>,
) -> (i32, String, String) {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env("AI_COUNCIL_ROOT", root.path())
        .env("GIT_CONFIG_GLOBAL", &root.gitconfig)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in envs {
        command.env(name, value);
    }
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().expect("start ai-council");
    if let Some(text) = stdin {
        let mut pipe = child.stdin.take().expect("stdin");
        let _ = pipe.write_all(text.as_bytes());
    }
    let output = child.wait_with_output().expect("wait for ai-council");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn init_db(root: &TestRoot) -> Rc<Database> {
    let (code, out, _) = run_cli(root, &["init".to_string()], &[], None);
    assert_eq!(code, 0, "{out}");
    Rc::new(Database::open(&root.path().join("state/council.db")).expect("open database"))
}

fn begin(
    server: &MockServer,
    root: &TestRoot,
    source: &Path,
    answers: &[&str],
    extra_args: &[&str],
    envs: &[(&str, String)],
) -> (i32, String) {
    server.reset_questions();
    let mut args = vec![
        "start".to_string(),
        "--repo".to_string(),
        source.to_string_lossy().into_owned(),
    ];
    args.extend(extra_args.iter().map(|arg| (*arg).to_string()));
    let stdin = if answers.is_empty() {
        None
    } else {
        let mut text = answers.join("\n");
        text.push('\n');
        Some(text)
    };
    let (code, out, _stderr) = run_cli(root, &args, envs, stdin.as_deref());
    assert_eq!(
        out.matches("> ").count(),
        answers.len(),
        "not everything was asked: code {code}\n{out}"
    );
    (code, out)
}

fn make_source(tmp: &Path) -> PathBuf {
    base::init_repo(
        &tmp.join("source"),
        &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")],
    )
}

fn files_under(folder: &Path) -> Vec<String> {
    fn walk(base: &Path, current: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(current).expect("read folder") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, found);
            } else if path.is_file() {
                found.push(
                    path.strip_prefix(base)
                        .expect("inside folder")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, folder, &mut found);
    found.sort();
    found
}

struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Finishes the next job as soon as it is stored, like the test double of the office in the reference tests. If the
/// person agreed to a branch, it records that result too and leaves the rest to the real work that follows.
fn watch_and_finish(database: &Path) -> Watcher {
    use rusqlite::OptionalExtension;

    let database = database.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            let job = match rusqlite::Connection::open(&database) {
                Ok(connection) => {
                    let _ = connection.busy_timeout(Duration::from_millis(50));
                    let result: Result<Option<String>, rusqlite::Error> = (|| {
                        let mut statement = connection.prepare(
                            "SELECT id FROM jobs WHERE state = 'ACTIVE' ORDER BY created_at DESC LIMIT 1",
                        )?;
                        let found: Option<String> = statement
                            .query_row([], |row| row.get(0))
                            .optional()?;
                        Ok(found)
                    })();
                    result.ok().flatten()
                }
                Err(_) => None,
            };
            let Some(job) = job else {
                thread::sleep(Duration::from_millis(1));
                continue;
            };
            let Ok(mut connection) = rusqlite::Connection::open(&database) else {
                thread::sleep(Duration::from_millis(1));
                continue;
            };
            let _ = connection.busy_timeout(Duration::from_millis(50));
            let done: Result<bool, rusqlite::Error> = (|| {
                let tx = connection.transaction()?;
                let changed = tx.execute(
                    "UPDATE jobs SET state = 'FINISHED' WHERE id = ? AND state = 'ACTIVE'",
                    [&job],
                )?;
                if changed == 0 {
                    tx.commit()?;
                    return Ok(false);
                }
                let flag = format!("deliver:{job}");
                let agreed: i64 = tx.query_row(
                    "SELECT count(*) FROM flags WHERE name = ?",
                    [&flag],
                    |row| row.get(0),
                )?;
                if agreed > 0 {
                    tx.execute("DELETE FROM flags WHERE name = ?", [&flag])?;
                    let data = json!({"branch": "feat/cache"}).to_string();
                    tx.execute(
                        "INSERT INTO events (at, kind, job_id, data) VALUES (?, 'job.delivered', ?, ?)",
                        rusqlite::params![ai_council::models::now(), job, data],
                    )?;
                }
                tx.commit()?;
                Ok(true)
            })();
            if matches!(done, Ok(true)) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
    });
    Watcher {
        stop,
        thread: Some(thread),
    }
}

#[test]
fn test_a_talk_becomes_a_job() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    fs::write(source.join("secret.txt"), "not committed").expect("write untracked file");
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["9", "1", "1", "a cache", "", ""],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Please type a number from 1 to 2."), "{out}");
    assert!(out.contains("[b]10[/b]"), "{out}");
    assert!(!out.contains("\u{1b}[31m"), "{out}");
    let store = TaskStore::new(Rc::clone(&db));
    let jobs = store.jobs().expect("jobs");
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let tasks = store.tasks(Some(&job.id), &[]).expect("tasks");
    assert_eq!(tasks.len(), 1);
    let contract = &tasks[0].contract;
    assert_eq!(
        (
            job.data_policy,
            job.mode.as_str(),
            job.github,
            job.source_repo.as_str()
        ),
        (
            DataPolicy::ExternalAllowed,
            "automatic",
            false,
            source.to_str().expect("source path")
        )
    );
    assert_eq!(
        (
            contract.kind,
            contract.permitted_paths.clone(),
            contract.acceptance_criteria.clone()
        ),
        (
            TaskKind::Plan,
            vec!["src/**".to_string()],
            vec!["It is faster.".to_string()]
        )
    );
    assert_eq!(contract.specification, "At most [b]10[/b].");
    let checks: Vec<&str> = contract
        .validation
        .iter()
        .map(|check| check.run.as_str())
        .collect();
    assert_eq!(checks, vec!["make test"]);
    let prompts = server.prompts();
    assert!(prompts[0].contains("app.py"), "{}", prompts[0]);
    assert!(!prompts[0].contains("secret.txt"), "{}", prompts[0]);
    assert!(prompts[2].contains("- How big?\n  ten"), "{}", prompts[2]);
    let left: Vec<String> = fs::read_dir(root.path().join(".worktrees"))
        .expect("worktrees folder")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, vec![job.id.clone()], "the clone for the talk is gone");
}

#[test]
fn test_a_reference_is_part_of_the_talk_and_of_the_job() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    let home = tempfile::tempdir().expect("home folder");
    let old = home.path().join("old");
    fs::create_dir_all(&old).expect("create reference");
    fs::write(old.join("README.md"), "It adds numbers.").expect("write readme");
    fs::write(old.join("add.py"), "def add(): ...").expect("write program");
    fs::write(old.join(".env"), "PASSWORD=x").expect("write secret");
    let envs = [("HOME", home.path().to_string_lossy().into_owned())];
    let old_text = old.to_string_lossy().into_owned();
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1", "a port", "", ""],
        &["--submit-only", "--reference", &old_text],
        &envs,
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(
            "Reference /references/old: 2 files. Left out: .env (can contain secrets)"
        ),
        "{out}"
    );
    let said = &server.prompts()[0];
    assert!(said.contains("/references/old/add.py"), "{said}");
    assert!(said.contains("It adds numbers."), "{said}");
    assert!(!said.contains("PASSWORD"), "{said}");
    let jobs = TaskStore::new(Rc::clone(&db)).jobs().expect("jobs");
    assert_eq!(jobs.len(), 1);
    let copies = place(&root.path().join(".worktrees"), &jobs[0].id);
    assert_eq!(
        files_under(&copies),
        vec!["old/README.md".to_string(), "old/add.py".to_string()]
    );
}

#[test]
fn test_a_folder_with_logins_is_refused_before_the_talk() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    let home = tempfile::tempdir().expect("home folder");
    fs::create_dir_all(root.path().join("state/logins")).expect("create logins folder");
    let logins = root.path().join("state/logins");
    let logins_text = logins.to_string_lossy().into_owned();
    let envs = [("HOME", home.path().to_string_lossy().into_owned())];
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1"],
        &["--submit-only", "--reference", &logins_text, "x"],
        &envs,
    );
    assert_eq!(code, 1, "{out}");
    let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("holds the logins of the office"),
        "{normalized}"
    );
    assert!(server.prompts().is_empty());
    assert!(TaskStore::new(Rc::clone(&db)).jobs().expect("jobs").is_empty());
}

#[test]
fn test_who_may_see_a_project_is_asked_only_once() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["2", "2", "a cache", "", ""],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["", ""],
        &["--submit-only", "a", "cache"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let store = TaskStore::new(Rc::clone(&db));
    let jobs = store.jobs().expect("jobs");
    assert!(
        jobs.iter()
            .all(|job| job.data_policy == DataPolicy::LocalOnly),
        "{jobs:?}"
    );
    let prompts = server.prompts();
    assert!(
        prompts
            .last()
            .expect("a prompt")
            .contains("The person wants:\na cache"),
        "{:?}",
        prompts.last()
    );
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "2", "", ""],
        &["--submit-only", "--ask-again", "x"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let jobs = store.jobs().expect("jobs");
    assert_eq!(jobs.last().expect("a job").data_policy, DataPolicy::ExternalAllowed);
}

#[test]
fn test_nothing_happens_if_the_person_stops() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1", "a cache", "", "stop"],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Nothing was started."), "{out}");
    assert!(TaskStore::new(Rc::clone(&db)).jobs().expect("jobs").is_empty());
    let worktrees = root.path().join(".worktrees");
    let left = fs::read_dir(&worktrees).map(|entries| entries.count()).unwrap_or(0);
    assert_eq!(left, 0);
    let nowhere = tmp.path().to_string_lossy().into_owned();
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &[],
        &["--repo", &nowhere, "x"],
        &[],
    );
    assert_eq!(code, 1, "{out}");
    let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("is not a git repository"), "{normalized}");
}

#[test]
fn test_the_result_becomes_a_branch_if_the_person_agreed() {
    for (way, delivered) in [("1", true), ("2", false)] {
        let server = MockServer::new();
        let root = TestRoot::new(&server);
        let tmp = tempfile::tempdir().expect("temporary folder");
        let source = make_source(tmp.path());
        let db = init_db(&root);
        let watcher = watch_and_finish(&root.path().join("state/council.db"));
        let (code, out) = begin(
            &server,
            &root,
            &source,
            &["1", way, "a cache", "", ""],
            &[],
            &[],
        );
        drop(watcher);
        assert_eq!(code, 0, "way {way}: {out}");
        assert_eq!(
            out.contains("The result is the branch feat/cache"),
            delivered,
            "way {way}: {out}"
        );
        assert_eq!(
            out.contains("Take the result with"),
            !delivered,
            "way {way}: {out}"
        );
        drop(db);
    }
}

#[test]
fn test_a_virtual_environment_is_found_if_the_sandboxes_may_see_it() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    let program = source.join(".venv/bin/pytest");
    fs::create_dir_all(program.parent().expect("parent")).expect("create venv");
    fs::write(&program, "#!/bin/sh\n").expect("write pytest");
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(&program).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&program, permissions).expect("make executable");

    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let outside = tempfile::Builder::new()
        .prefix("aictest-home-")
        .tempdir_in(&target)
        .expect("home outside /tmp");
    let envs = [("HOME", outside.path().to_string_lossy().into_owned())];
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1", "x", "", ""],
        &["--submit-only"],
        &envs,
    );
    assert_eq!(code, 0, "{out}");
    let prompts = server.prompts();
    let first = &prompts[0];
    let programs = first
        .split("Programs that checks can use")
        .nth(1)
        .expect("programs line")
        .split('\n')
        .next()
        .expect("line");
    assert!(!programs.contains("pytest"), "{programs}");

    let inside = tempfile::tempdir().expect("home under /tmp");
    let envs = [("HOME", inside.path().to_string_lossy().into_owned())];
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["x", "", ""],
        &["--submit-only"],
        &envs,
    );
    assert_eq!(code, 0, "{out}");
    let prompts = server.prompts();
    let last = prompts.last().expect("a prompt");
    let programs = last
        .split("Programs that checks can use")
        .nth(1)
        .expect("programs line")
        .split('\n')
        .next()
        .expect("line");
    assert!(programs.contains("pytest"), "{programs}");
    let jobs = TaskStore::new(Rc::clone(&db)).jobs().expect("jobs");
    let tools: Vec<Vec<String>> = jobs.iter().map(|job| job.tools.clone()).collect();
    assert_eq!(
        tools,
        vec![
            Vec::new(),
            vec![source.join(".venv").to_string_lossy().into_owned()]
        ]
    );
}

#[test]
fn test_mistakes_show_up_before_the_talk() {
    for (args, says) in [
        (vec!["--deadline", "soon"], "not a time span"),
        (vec!["--mode", "cheap"], "there are only"),
        (vec!["--document", "nothing"], "no such document"),
        (vec!["--tools", "/etc"], "may hold credentials"),
    ] {
        let server = MockServer::new();
        let root = TestRoot::new(&server);
        let tmp = tempfile::tempdir().expect("temporary folder");
        let source = fs::canonicalize(make_source(tmp.path())).expect("canonical source");
        let db = init_db(&root);
        let choices = Choices {
            data: DataPolicy::LocalOnly,
            result: ChoiceResult::Later,
            copilot: false,
        };
        db.set_flag(
            &format!("project:{}", source.display()),
            Some(&serde_json::to_string(&choices).expect("serialize choices")),
        )
        .expect("remember choices");
        let (code, out) = begin(&server, &root, &source, &[], &args, &[]);
        assert_eq!(code, 1, "{args:?}: {out}");
        let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(normalized.contains(says), "{args:?}: {normalized}");
        assert!(server.prompts().is_empty(), "{args:?}");
    }
}

#[test]
fn test_answers_survive_a_model_that_is_away() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let db = init_db(&root);
    server.set_script(&[false, true, true, false, false, false]);
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1", "x", "", "", "", ""],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.matches("HTTP 503").count(), 2, "{out}");
    let prompts = server.prompts();
    assert!(
        prompts
            .get(prompts.len() - 2)
            .expect("a prompt")
            .contains("- How big?\n  ten"),
        "{prompts:?}"
    );
    server.fail_always();
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["x", "stop"],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 1, "{out}");
    let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("ai-council run"), "{normalized}");
    assert_eq!(TaskStore::new(Rc::clone(&db)).jobs().expect("jobs").len(), 1);
}

#[test]
fn test_without_fhnw_there_is_no_talk() {
    let server = MockServer::new();
    let root = TestRoot::new(&server);
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = make_source(tmp.path());
    let _db = init_db(&root);
    let local = root.local();
    let text = fs::read_to_string(&local).expect("read local config");
    fs::write(&local, format!("fhnw_allowed = false\n{text}")).expect("write local config");
    let (code, out) = begin(
        &server,
        &root,
        &source,
        &["1", "1", "x"],
        &["--submit-only"],
        &[],
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("nobody can ask the questions"), "{out}");
    let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("ai-council run"), "{normalized}");
}
