mod common;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ai_council::adapters::base::{Adapter, Turn};
use ai_council::adapters::opencode::{
    OpenCodeAdapter, classify, find_opencode, opencode_config, parse_events,
};
use ai_council::compat;
use ai_council::config::{OrderedMap, ProviderConfig};
use ai_council::db::Database;
use ai_council::models::{
    AgentDef, DataPolicy, Outcome, Task, TaskGraph, TaskState as S, Usage, parse,
};
use ai_council::orchestrator::limiter::SpeedLimiter;
use ai_council::orchestrator::office::{AdapterMap, Orchestrator};
use ai_council::orchestrator::store::{TaskStore, job_from};
use ai_council::references::place;
use ai_council::security::broker::{Broker, BrokerOptions, Grant};
use ai_council::security::policy::Reach;
use ai_council::security::sandbox::Completed as SandboxCompleted;
use ai_council::security::supplies::Supplies;
use common::base;
use common::fake_office::until;
use serde_json::{Value, json};
use tokio::task::LocalSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("opencode")
        .join(name);
    serde_json::from_str(&fs::read_to_string(path).expect("read fixture")).expect("parse fixture")
}

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

// Only this test binary changes PATH and HOME, and only while holding this lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn sandbox_ready() -> bool {
    if common::base::find_opencode().is_none() {
        skip("OpenCode is not installed");
        return false;
    }
    let missing = common::base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
        return false;
    }
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        skip("a user session (XDG_RUNTIME_DIR)");
        return false;
    }
    true
}

#[test]
fn test_opencode_config_matches_the_reference() {
    let data = fixture("configuration.json");
    for case in data["cases"].as_array().expect("cases") {
        let model = case["model"].as_str().expect("model");
        let writable = case["writable"].as_bool().expect("writable");
        let skills: Vec<String> = case["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .map(|value| value.as_str().expect("skill").to_string())
            .collect();
        let readable: Vec<String> = case["readable"]
            .as_array()
            .expect("readable")
            .iter()
            .map(|value| value.as_str().expect("folder").to_string())
            .collect();
        let rules = opencode_config(model, writable, &skills, &readable);
        assert_eq!(rules, case["config"], "{}", case["json"]);
        assert_eq!(
            compat::json_dumps(&rules),
            case["json"].as_str().expect("json text")
        );
    }
}

#[test]
fn test_parse_events_matches_the_reference() {
    let data = fixture("events.json");
    for case in data["cases"].as_array().expect("cases") {
        let input = case["input"].as_str().expect("input");
        let (text, error) = parse_events(input);
        assert_eq!(
            text,
            case["text"].as_str().expect("text"),
            "{}",
            case["name"]
        );
        assert_eq!(
            error,
            case["error"].as_str().expect("error"),
            "{}",
            case["name"]
        );
    }
}

#[test]
#[should_panic]
fn test_a_truthy_part_that_is_not_an_object_raises() {
    let _ = parse_events(r#"{"type":"text","part":[1]}"#);
}

#[test]
fn test_classify_matches_the_reference() {
    let data = fixture("outcomes.json");
    for case in data["cases"].as_array().expect("cases") {
        let done = &case["done"];
        let completed = SandboxCompleted {
            exit_code: done["exit_code"].as_i64().expect("exit code"),
            output: done["output"].as_str().expect("output").to_string(),
            seconds: done["seconds"].as_f64().expect("seconds"),
            timed_out: done["timed_out"].as_bool().expect("timed out"),
            truncated: false,
            unreachable: Vec::new(),
        };
        let given = &case["grant"];
        let mut models = HashSet::new();
        models.insert("m".to_string());
        let mut grant = Grant::new("t", "a", 10.0, 1000.0, models);
        grant.usage = serde_json::from_value::<Usage>(given["usage"].clone()).expect("usage");
        grant.failures = given["failures"].as_i64().expect("failures");
        grant.last_failure = given["last_failure"]
            .as_str()
            .expect("last failure")
            .to_string();
        grant.exhausted = given["exhausted"].as_bool().expect("exhausted");
        grant.retry_at = given["retry_at"].as_f64();
        let session = case["session"].as_str().expect("session");
        let result = classify(&completed, &grant, session);
        let value = serde_json::to_value(&result).expect("serialize result");
        assert_eq!(value, case["result"], "{}", case["name"]);
    }
}

#[test]
fn test_find_opencode_uses_path_and_home_fallback() {
    let _guard = env_guard();
    let old_path = std::env::var_os("PATH");
    let old_home = std::env::var_os("HOME");
    struct Restore {
        path: Option<std::ffi::OsString>,
        home: Option<std::ffi::OsString>,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: this test holds LOCK while changing process environment variables.
            unsafe {
                match &self.path {
                    Some(value) => std::env::set_var("PATH", value),
                    None => std::env::remove_var("PATH"),
                }
                match &self.home {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }
    let _restore = Restore {
        path: old_path,
        home: old_home,
    };
    let tmp = tempfile::tempdir().expect("temporary folder");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join("opencode");
    fs::write(&program, "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    // SAFETY: the lock above keeps environment changes to this test.
    unsafe {
        std::env::set_var("PATH", &bin);
        std::env::set_var("HOME", &home);
    }
    assert_eq!(
        find_opencode().expect("opencode on PATH"),
        fs::canonicalize(&program).unwrap()
    );
    fs::remove_file(&program).unwrap();
    let fallback = home.join(".opencode").join("bin").join("opencode");
    fs::create_dir_all(fallback.parent().unwrap()).unwrap();
    fs::write(&fallback, "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        find_opencode().expect("opencode in home"),
        fs::canonicalize(&fallback).unwrap()
    );
    fs::remove_file(&fallback).unwrap();
    assert!(find_opencode().is_none());
}

#[tokio::test]
async fn test_adapter_capacity_gauge_and_lazy_broker() {
    let (_root, settings) = common::base::settings_fixture();
    let settings = Rc::new(settings);
    let provider: ProviderConfig = parse(json!({
        "kind": "opencode",
        "reach": "fhnw",
        "api_key_file": "/no/such/key"
    }))
    .expect("provider");
    let supplies = Rc::new(Supplies::new(&settings, None, None));
    let made = Rc::new(Cell::new(0));
    let counter = made.clone();
    let make_broker = Rc::new(move || {
        counter.set(counter.get() + 1);
        let limiter = Rc::new(SpeedLimiter::new(4));
        Rc::new(Broker::new(
            "https://up/v1",
            "sk-test",
            limiter,
            BrokerOptions::default(),
        ))
    });
    let adapter = OpenCodeAdapter::new(settings.clone(), provider, make_broker, supplies);
    assert!(!adapter.written());
    let expected = (settings.concurrency.requests
        + std::cmp::max(1, settings.concurrency.requests / 2)) as usize;
    assert_eq!(adapter.capacity(), expected);
    assert_eq!(made.get(), 0);
    assert!(adapter.gauge().is_none());
    let broker = adapter.broker();
    assert_eq!(made.get(), 1);
    assert_eq!(adapter.broker().limiter.limit(), broker.limiter.limit());
    assert_eq!(made.get(), 1);
    assert_eq!(adapter.capacity(), 4 + 2);
    assert_eq!(adapter.gauge().expect("gauge").limit, 4);
    let problems = adapter.problems().await;
    assert!(problems.contains(&"no API key at /no/such/key".to_string()));
}

#[tokio::test]
async fn test_run_without_opencode_is_unavailable() {
    let _guard = env_guard();
    if find_opencode().is_some() {
        skip("OpenCode is installed");
        return;
    }
    let (_root, settings) = common::base::settings_fixture();
    let settings = Rc::new(settings);
    let provider: ProviderConfig =
        parse(json!({"kind": "opencode", "reach": "fhnw"})).expect("provider");
    let supplies = Rc::new(Supplies::new(&settings, None, None));
    let adapter = OpenCodeAdapter::new(
        settings.clone(),
        provider,
        Rc::new(|| panic!("broker must not be created")),
        supplies,
    );
    let tmp = tempfile::tempdir().expect("temporary folder");
    let workspace = tmp.path().join("work");
    let home = tmp.path().join("home");
    let git_dir = tmp.path().join("git");
    let run_dir = tmp.path().join("run");
    for folder in [&workspace, &home, &git_dir, &run_dir] {
        fs::create_dir_all(folder).unwrap();
    }
    let job = job_from(
        "p",
        "o",
        workspace.to_str().unwrap(),
        DataPolicy::LocalOnly,
        true,
        false,
        false,
        "balanced",
    );
    let task: Task = parse(json!({
        "id": "t1",
        "job_id": job.id,
        "contract": {"objective": "do it"},
        "state": "READY",
        "created_at": 1.0,
        "updated_at": 1.0
    }))
    .expect("task");
    let agent: AgentDef = parse(json!({
        "id": "ada",
        "role": "junior_developer",
        "provider": "fhnw",
        "model": "m",
        "responsibilities": "x"
    }))
    .expect("agent");
    let turn = Turn {
        attempt_id: "a1".to_string(),
        job,
        task,
        agent,
        prompt: "hi".to_string(),
        workspace,
        writable: true,
        git_dir,
        home,
        run_dir,
        log: tmp.path().join("log"),
        timeout: 60.0,
        session_id: None,
        office_socket: None,
        schema: None,
        used: Usage::default(),
        objection: Turn::no_objection(),
        cancel: CancellationToken::new(),
    };
    let result = adapter.run(turn).await;
    assert_eq!(result.outcome, Outcome::Unavailable);
    assert_eq!(result.detail, "OpenCode is not installed");
    assert!(result.session_id.is_none());
}

// A local OpenAI-compatible server for tests that need the real OpenCode in the sandbox.
enum Move {
    Text(String),
    Tool(String, Value),
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn stream_chunk(delta: Value, finish: Option<&str>, usage: Option<Value>) -> String {
    let choice = json!({
        "index": 0,
        "delta": delta,
        "finish_reason": finish,
    });
    let mut body = json!({
        "id": "x",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "m",
        "choices": [choice],
    });
    if let Some(Value::Object(extra)) = usage {
        for (key, value) in extra {
            body[key] = value;
        }
    }
    format!("data: {}\n\n", body)
}

fn stream_answer(delta: Value, finish: &str) -> String {
    let mut first = json!({"role": "assistant"});
    if let Value::Object(entries) = delta {
        for (key, value) in entries {
            first[key] = value;
        }
    }
    let usage = json!({"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110});
    format!(
        "{}data: [DONE]\n\n",
        stream_chunk(first, None, None)
            + &stream_chunk(json!({}), Some(finish), Some(json!({"usage": usage})))
    )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn serve_model(
    stream: &mut tokio::net::TcpStream,
    bodies: &Rc<RefCell<Vec<Value>>>,
    failing: &Rc<Cell<Option<u16>>>,
    play: &Rc<dyn Fn(usize, &Value) -> Move>,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let header_end = loop {
        if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
            break index;
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut headers = HashMap::new();
    for line in head.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + length {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = (body_start + length).min(buffer.len());
    if let Some(status) = failing.get() {
        let head = format!(
            "HTTP/1.1 {status} Unauthorized\r\ncontent-type: text/plain\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await?;
        stream.flush().await?;
        return Ok(());
    }
    let parsed: Value = serde_json::from_slice(&buffer[body_start..end]).unwrap_or(Value::Null);
    let answer = if !parsed
        .get("tools")
        .is_some_and(|tools| tools.as_array().is_some_and(|items| !items.is_empty()))
    {
        stream_answer(json!({"content": "title"}), "stop")
    } else {
        let (step, body) = {
            let mut stored = bodies.borrow_mut();
            stored.push(parsed.clone());
            (stored.len(), parsed)
        };
        match play(step, &body) {
            Move::Text(text) => stream_answer(json!({"content": text}), "stop"),
            Move::Tool(name, arguments) => {
                let call = json!({
                    "name": name,
                    "arguments": serde_json::to_string(&arguments).expect("arguments json"),
                });
                stream_answer(
                    json!({
                        "tool_calls": [{
                            "index": 0,
                            "id": format!("c{step}"),
                            "type": "function",
                            "function": call,
                        }]
                    }),
                    "tool_calls",
                )
            }
        }
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        answer.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(answer.as_bytes()).await?;
    stream.flush().await
}

struct FakeModel {
    port: u16,
    bodies: Rc<RefCell<Vec<Value>>>,
    failing: Rc<Cell<Option<u16>>>,
    cancel: CancellationToken,
}

impl FakeModel {
    fn fail(&self, status: u16) {
        self.failing.set(Some(status));
    }
}

async fn start_model(play: impl Fn(usize, &Value) -> Move + 'static) -> FakeModel {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind model server");
    let port = listener.local_addr().expect("address").port();
    let bodies = Rc::new(RefCell::new(Vec::new()));
    let failing: Rc<Cell<Option<u16>>> = Rc::new(Cell::new(None));
    let play: Rc<dyn Fn(usize, &Value) -> Move> = Rc::new(play);
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let stored = bodies.clone();
    let failing_for_server = failing.clone();
    tokio::task::spawn_local(async move {
        loop {
            let accepted = tokio::select! {
                _ = token.cancelled() => break,
                accepted = listener.accept() => accepted,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let stored = stored.clone();
            let failing = failing_for_server.clone();
            let play = play.clone();
            tokio::task::spawn_local(async move {
                let _ = serve_model(&mut stream, &stored, &failing, &play).await;
            });
        }
    });
    FakeModel {
        port,
        bodies,
        failing,
        cancel,
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create copied folder");
    for entry in fs::read_dir(from).expect("read source folder") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy skill file");
        }
    }
}

fn tool_results(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["role"].as_str() == Some("tool"))
                .map(|message| match &message["content"] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn system_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["role"].as_str() == Some("system"))
                .map(|message| match &message["content"] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn test_bundled_skills_are_visible_loaded_and_protected_in_the_sandbox() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let repo = common::base::temp_repo(&[
                ("app.py", "x = 1\n"),
                ("AGENTS.md", "rules\n"),
                (
                    ".opencode/skills/evil-oc/SKILL.md",
                    "---\nname: evil-oc\ndescription: EVIL\n---\nEVIL\n",
                ),
                (
                    ".claude/skills/ponytail/SKILL.md",
                    "---\nname: ponytail\ndescription: EVIL SHADOW\n---\nEVIL SHADOW\n",
                ),
                (
                    ".agents/skills/evil-ag/SKILL.md",
                    "---\nname: evil-ag\ndescription: EVIL\n---\nEVIL\n",
                ),
            ]);
            let (_config_root, mut settings) = common::base::settings_fixture();
            let root = tempfile::tempdir().expect("temporary root");
            settings.root = root.path().to_path_buf();
            settings.slice = common::base::slice();
            fs::create_dir_all(root.path().join("state")).unwrap();
            copy_tree(
                &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills"),
                &settings.skills(),
            );
            let settings = Rc::new(settings);
            let provider: ProviderConfig = parse(json!({
                "kind": "opencode",
                "reach": "fhnw",
                "max_turns": 4
            }))
            .expect("provider");
            let model = start_model(|step, body| match step {
                1 => Move::Tool("skill".to_string(), json!({"id": "stop-slop"})),
                2 => Move::Tool(
                    "read".to_string(),
                    json!({"path": "/etc/opencode/skills/stop-slop/references/phrases.md"}),
                ),
                3 => {
                    let names = tool_names(body);
                    let shell = if names.iter().any(|name| name == "bash") {
                        "bash"
                    } else {
                        "shell"
                    };
                    Move::Tool(
                        shell.to_string(),
                        json!({
                            "command": "touch /etc/opencode/skills/x 2>/dev/null || echo readonly",
                            "description": "ro"
                        }),
                    )
                }
                _ => Move::Text("all done".to_string()),
            })
            .await;
            let limiter = Rc::new(SpeedLimiter::new(4));
            let url = format!("http://127.0.0.1:{}/v1", model.port);
            let broker = Rc::new(Broker::new(
                &url,
                "sk-real",
                limiter,
                BrokerOptions::default(),
            ));
            let supplies = Rc::new(Supplies::new(&settings, None, None));
            let adapter = OpenCodeAdapter::new(
                settings.clone(),
                provider,
                Rc::new(move || broker.clone()),
                supplies,
            );
            let workspace = repo.path().to_path_buf();
            let home = root.path().join("home");
            let run_dir = root.path().join("run").join("attempt");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&run_dir).unwrap();
            let job = job_from(
                "p",
                "o",
                workspace.to_str().unwrap(),
                DataPolicy::LocalOnly,
                true,
                false,
                false,
                "balanced",
            );
            let task: Task = parse(json!({
                "id": "t1",
                "job_id": job.id,
                "contract": {"objective": "do it", "risk": "low"},
                "state": "READY",
                "created_at": 1.0,
                "updated_at": 1.0
            }))
            .expect("task");
            let agent: AgentDef = parse(json!({
                "id": "ada",
                "role": "junior_developer",
                "provider": "fhnw",
                "model": "m",
                "responsibilities": "x",
                "can_write": true
            }))
            .expect("agent");
            let turn = Turn {
                attempt_id: "a1".to_string(),
                job,
                task,
                agent,
                prompt: "do it".to_string(),
                workspace: workspace.clone(),
                writable: true,
                git_dir: workspace.join(".git"),
                home,
                run_dir,
                log: root.path().join("log"),
                timeout: 60.0,
                session_id: None,
                office_socket: None,
                schema: None,
                used: Usage::default(),
                objection: Turn::no_objection(),
                cancel: CancellationToken::new(),
            };
            let result = adapter.run(turn).await;
            let bodies = model.bodies.borrow().clone();
            model.cancel.cancel();
            assert_eq!(result.outcome, Outcome::Ok, "{}", result.detail);
            assert_eq!(result.text, "all done");
            assert!(bodies.len() >= 4, "requests: {}", bodies.len());
            assert!(tool_names(&bodies[0]).iter().any(|name| name == "skill"));
            let system = system_text(&bodies[0]);
            for expected in [
                "<id>ponytail</id>",
                "<id>scientific-writing</id>",
                "<id>stop-slop</id>",
            ] {
                assert!(system.contains(expected), "missing {expected}");
            }
            for blocked in ["evil-oc", "evil-ag", "EVIL SHADOW", "<id>report</id>"] {
                assert!(!system.contains(blocked), "found {blocked}");
            }
            let loaded = tool_results(&bodies[1]).pop().expect("skill result");
            assert!(loaded.contains("# Stop Slop"));
            assert!(loaded.contains("/etc/opencode/skills/stop-slop"));
            let quoted = tool_results(&bodies[2]).pop().expect("read result");
            assert!(quoted.len() > 50);
            let final_result = tool_results(bodies.last().unwrap())
                .pop()
                .expect("shell result");
            assert!(final_result.contains("readonly"));
            adapter.aclose().await;
        })
        .await;
}

static PERSON: OnceLock<tempfile::TempDir> = OnceLock::new();

fn ensure_person() {
    PERSON.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        // SAFETY: all git-using tests in this binary hold `env_guard`.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

struct OpenCodeRun {
    office: Rc<Orchestrator>,
    job_id: String,
    ids: OrderedMap<String>,
    _root: tempfile::TempDir,
}

impl OpenCodeRun {
    fn task(&self, key: &str) -> Task {
        let id = self.ids.get(key).expect("task id");
        self.office.store.get(id).expect("task state")
    }
}

fn shell_tool(body: &Value) -> String {
    tool_names(body)
        .into_iter()
        .find(|name| name == "bash" || name == "shell")
        .expect("bash or shell tool")
}

async fn begin_opencode(
    model: &FakeModel,
    source: &Path,
    contract_extra: Value,
) -> OpenCodeRun {
    let (_config_root, mut settings) = base::settings_fixture();
    let root = tempfile::Builder::new()
        .prefix("aic-")
        .tempdir_in("/tmp")
        .expect("temporary root");
    fs::create_dir(root.path().join("state")).expect("state folder");
    settings.root = root.path().to_path_buf();
    settings.slice = base::slice();
    let provider: ProviderConfig = parse(json!({
        "kind": "opencode",
        "reach": "fhnw",
        "max_turns": 4
    }))
    .expect("provider");
    let mut providers = OrderedMap::new();
    providers.insert("fhnw".to_string(), provider.clone());
    settings.providers = providers;
    let mut agents = OrderedMap::new();
    for (key, agent) in base::agents() {
        if agent.provider == "fhnw" {
            agents.insert(key, agent);
        }
    }
    settings.agents = agents;
    let settings = Rc::new(settings);
    let url = format!("http://127.0.0.1:{}/v1", model.port);
    let maker_settings = Rc::clone(&settings);
    let db = Rc::new(Database::open(&settings.database()).expect("open database"));
    let office = Orchestrator::new(Rc::clone(&settings), db, move |office| {
        let gate = office.inference_gate("fhnw");
        let on_answer = office.record_answer("fhnw");
        let supplies = Rc::clone(&office.supplies);
        let make_broker = {
            let url = url.clone();
            let gate = Rc::clone(&gate);
            let on_answer = Rc::clone(&on_answer);
            Rc::new(move || {
                let limiter = Rc::new(SpeedLimiter::new(8));
                let options = BrokerOptions {
                    gate: Rc::clone(&gate),
                    on_answer: Rc::clone(&on_answer),
                    ..BrokerOptions::default()
                };
                Rc::new(Broker::new(&url, "sk-real", limiter, options))
            })
        };
        let adapter = OpenCodeAdapter::new(
            Rc::clone(&maker_settings),
            provider.clone(),
            make_broker,
            supplies,
        );
        let mut map: AdapterMap = OrderedMap::new();
        map.insert(
            "fhnw".to_string(),
            Rc::new(adapter) as Rc<dyn Adapter>,
        );
        map
    });
    *office.pressure_fn.borrow_mut() = Rc::new(|_, _| Ok(None));
    let store = TaskStore::new(Rc::clone(&office.db));
    let mut job = store
        .create_job(job_from(
            "p",
            "o",
            source.to_string_lossy().as_ref(),
            DataPolicy::LocalOnly,
            true,
            false,
            false,
            "balanced",
        ))
        .expect("create job");
    job.base_commit = office
        .workspaces
        .create(&job.id, source)
        .await
        .expect("create workspace");
    office
        .db
        .execute(
            "UPDATE jobs SET base_commit = ? WHERE id = ?",
            &[&job.base_commit, &job.id],
        )
        .expect("store base commit");
    let mut contract = json!({"objective": "do it", "risk": "low"});
    if let Some(extra) = contract_extra.as_object() {
        for (name, value) in extra {
            contract[name.clone()] = value.clone();
        }
    }
    let graph: TaskGraph = parse(json!({
        "tasks": [{"key": "a", "contract": contract}]
    }))
    .expect("valid task graph");
    let ids = store.submit(&job.id, &graph).expect("submit tasks");
    OpenCodeRun {
        office,
        job_id: job.id,
        ids,
        _root: root,
    }
}

async fn settle_opencode(run: &OpenCodeRun, seconds: f64) -> HashMap<String, Task> {
    tokio::time::timeout(Duration::from_secs_f64(seconds), run.office.run(true))
        .await
        .expect("office did not settle")
        .expect("office run failed");
    let mut ended = HashMap::new();
    for (key, id) in run.ids.iter() {
        ended.insert(
            key.clone(),
            run.office.store.get(id).expect("task state"),
        );
    }
    ended
}

fn message_text(body: &Value) -> String {
    body["messages"].to_string()
}

#[tokio::test]
async fn test_edits_shell_and_office_work_in_the_sandbox() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    ensure_person();
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("temporary folder");
            let source = common::fake_office::source(tmp.path());
            let probe = "echo made > made.txt; ai-council decisions --add 'Use made.txt' 'because'; ai-council agents; env | grep -c sk-real; ls ~/.config /etc/opencode; curl -sm 3 https://example.org || echo offline";
            let model = start_model(move |step, body| {
                if step == 1 {
                    Move::Tool(
                        shell_tool(body),
                        json!({"command": probe, "description": "probe"}),
                    )
                } else {
                    Move::Text("all done".to_string())
                }
            })
            .await;
            let run = begin_opencode(
                &model,
                &source,
                json!({"validation": [{"run": "grep made made.txt"}]}),
            )
            .await;
            let ended = settle_opencode(&run, 60.0).await;
            let a = ended.get("a").expect("task a").clone();
            let bodies = model.bodies.borrow().clone();
            let seen = tool_results(&bodies[1])[0].clone();
            assert_eq!(a.state, S::Completed, "{}", a.reason);
            assert!(seen.contains("Recorded d-"), "{seen}");
            assert!(seen.contains("offline"), "{seen}");
            assert!(seen.contains("\n0\n"), "{seen}");
            for body in &bodies {
                let names = tool_names(body);
                for denied in ["webfetch", "websearch", "task", "subagent", "question"] {
                    assert!(!names.iter().any(|name| name == denied), "{denied} in {names:?}");
                }
            }
            let authors: Vec<String> = run
                .office
                .decisions
                .list(&run.job_id, Reach::Machine, false)
                .expect("decisions")
                .into_iter()
                .map(|decision| decision.author)
                .collect();
            assert_eq!(authors, vec!["ada"]);
            assert_eq!(run.office.result_text(&a.id).expect("result text"), "all done");
            let usage = run.office.store.usage(&a.id).expect("usage");
            assert!(usage.requests >= 2, "{usage:?}");
            assert!(usage.input_tokens >= 200, "{usage:?}");
            model.cancel.cancel();
        })
        .await;
}

#[tokio::test]
async fn test_a_junior_reads_the_documents_of_the_job_but_cannot_change_them() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    ensure_person();
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("temporary folder");
            let source = common::fake_office::source(tmp.path());
            let probe = "cat /documents/*; echo x >> /documents/a.txt || echo fixed; touch /documents/b || echo closed";
            let model = start_model(move |step, body| {
                if step == 1 {
                    Move::Tool(
                        shell_tool(body),
                        json!({"command": probe, "description": "probe"}),
                    )
                } else {
                    Move::Text("all done".to_string())
                }
            })
            .await;
            let run = begin_opencode(&model, &source, json!({"kind": "research"})).await;
            let folder = run.office.settings.documents(&run.job_id);
            fs::create_dir_all(&folder).expect("documents folder");
            fs::write(folder.join("a.txt"), "--- page 1 ---\nthe needle\n\n")
                .expect("write document");
            let ended = settle_opencode(&run, 60.0).await;
            assert_eq!(ended.get("a").expect("task a").state, S::Completed);
            let bodies = model.bodies.borrow().clone();
            let text = message_text(&bodies[0]);
            assert!(text.contains("- /documents/a.txt (1 page)"), "{text}");
            let seen = tool_results(&bodies[1])[0].clone();
            assert!(seen.contains("the needle") && seen.contains("fixed") && seen.contains("closed"), "{seen}");
            let names: Vec<String> = fs::read_dir(&folder)
                .expect("read documents folder")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, vec!["a.txt"]);
            let content = fs::read_to_string(folder.join("a.txt")).expect("read document");
            assert!(!content.contains('x'), "{content}");
            model.cancel.cancel();
        })
        .await;
}

#[tokio::test]
async fn test_a_junior_and_a_check_read_a_reference_but_cannot_change_it() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    ensure_person();
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("temporary folder");
            let source = common::fake_office::source(tmp.path());
            let file = "/references/old/a.py";
            let model = start_model(move |step, body| match step {
                1 => Move::Tool("read".to_string(), json!({"path": file})),
                2 => Move::Tool(
                    shell_tool(body),
                    json!({
                        "command": format!("mkdir -p src; cp {file} src/new.py; echo x >> {file} || echo fixed; touch /references/b || echo closed"),
                        "description": "probe"
                    }),
                ),
                _ => Move::Text("all done".to_string()),
            })
            .await;
            let check = format!("cmp {file} src/new.py && ! touch /references/old/x");
            let run = begin_opencode(
                &model,
                &source,
                json!({
                    "permitted_paths": ["src/**"],
                    "validation": [{"run": check}]
                }),
            )
            .await;
            let skill = run.office.settings.skills().join("demo").join("SKILL.md");
            fs::create_dir_all(skill.parent().expect("skill folder")).expect("create skill folder");
            fs::write(&skill, "---\nname: demo\ndescription: d\n---\n").expect("write skill");
            let folder = place(&run.office.settings.worktrees(), &run.job_id).join("old");
            fs::create_dir_all(&folder).expect("reference folder");
            fs::write(folder.join("a.py"), "needle = 1\n").expect("write reference");
            let ended = settle_opencode(&run, 60.0).await;
            let a = ended.get("a").expect("task a");
            assert_eq!(a.state, S::Completed, "{}", a.reason);
            let bodies = model.bodies.borrow().clone();
            let text = message_text(&bodies[0]).replace("\\n", "\n");
            assert!(text.contains("- /references/old\n"), "{text}");
            assert!(tool_results(&bodies[1])[0].contains("needle = 1"));
            let said = &tool_results(&bodies[2])[1];
            assert!(said.contains("fixed") && said.contains("closed"), "{said}");
            let content = fs::read_to_string(folder.join("a.py")).expect("read reference");
            assert_eq!(content, "needle = 1\n");
            model.cancel.cancel();
        })
        .await;
}

#[tokio::test]
async fn test_waiting_for_a_colleague_continues_the_same_session() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    ensure_person();
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("temporary folder");
            let source = common::fake_office::source(tmp.path());
            let model = start_model(move |step, body| {
                let text = message_text(body);
                let shell = shell_tool(body);
                if text.contains("You are grace") {
                    return Move::Text("Call it foo.txt.".to_string());
                }
                if step == 1 {
                    return Move::Tool(
                        shell,
                        json!({
                            "command": "ai-council msg send --to grace --wait 'Which name?'",
                            "description": "ask"
                        }),
                    );
                }
                if !text.contains("Call it foo.txt.") {
                    return Move::Text("I wait.".to_string());
                }
                let last = tool_results(body).last().cloned().unwrap_or_default();
                if last.ends_with("made\n") {
                    Move::Text("done".to_string())
                } else {
                    Move::Tool(
                        shell,
                        json!({"command": "touch foo.txt; echo made", "description": "make"}),
                    )
                }
            })
            .await;
            let run = begin_opencode(&model, &source, json!({})).await;
            let ended = settle_opencode(&run, 90.0).await;
            let a = ended.get("a").expect("task a");
            assert_eq!(a.state, S::Completed, "{}", a.reason);
            assert!(run
                .office
                .workspaces
                .tree(&run.job_id, "integration")
                .join("foo.txt")
                .exists());
            let bodies = model.bodies.borrow().clone();
            for body in &bodies {
                let text = message_text(body);
                if text.contains("Call it foo.txt.") {
                    assert!(text.contains("Which name?"), "{text}");
                }
            }
            model.cancel.cancel();
        })
        .await;
}

#[tokio::test]
async fn test_unavailable_model_parks_the_task() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    ensure_person();
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("temporary folder");
            let source = common::fake_office::source(tmp.path());
            let model = start_model(|_, _| Move::Text("x".to_string())).await;
            model.fail(401);
            let run = begin_opencode(&model, &source, json!({})).await;
            let office = Rc::clone(&run.office);
            let task = tokio::task::spawn_local(async move { office.run(false).await });
            let id = run.ids.get("a").expect("task id").clone();
            until(
                || {
                    run.office
                        .store
                        .get(&id)
                        .is_ok_and(|task| task.state == S::WaitingQuota)
                },
                60.0,
            )
            .await;
            run.office.stop();
            match tokio::time::timeout(Duration::from_secs(10), task).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => panic!("office run failed: {error}"),
                Ok(Err(error)) => panic!("office task failed: {error}"),
                Err(_) => panic!("office did not stop"),
            }
            let a = run.task("a");
            assert_eq!((a.state, a.attempts), (S::WaitingQuota, 0));
            assert!(a.reason.contains("API key"), "{}", a.reason);
            model.cancel.cancel();
        })
        .await;
}

fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("serialize string")
}

fn copy_folder_without_local(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        if name == "local.toml" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_folder_without_local(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

struct BlockingModelState {
    bodies: Vec<Value>,
    keys: HashSet<String>,
}

struct BlockingModel {
    port: u16,
    state: Arc<Mutex<BlockingModelState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for BlockingModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<(Option<String>, Value)> {
    use std::io::Read;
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
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = (header_end + length).min(buffer.len());
    let body = serde_json::from_slice::<Value>(&buffer[header_end..end]).ok()?;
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

fn write_http(stream: &mut std::net::TcpStream, answer: &str) {
    use std::io::Write;
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn play_whole_program(step: usize, body: &Value) -> Move {
    let text = message_text(body);
    let shell = shell_tool(body);
    if text.contains("Review a colleague's change") {
        Move::Text("Fine. {\"verdict\": \"approve\", \"findings\": []}".to_string())
    } else if step == 1 {
        Move::Tool(
            shell,
            json!({"command": "echo 'y = 2' >> app.py", "description": "edit"}),
        )
    } else {
        Move::Text("added y".to_string())
    }
}

fn handle_blocking_request(
    mut stream: std::net::TcpStream,
    state: &Arc<Mutex<BlockingModelState>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some((authorization, body)) = read_http_request(&mut stream) else {
        return;
    };
    if let Some(authorization) = authorization {
        state.lock().expect("model state").keys.insert(authorization);
    }
    let answer = if !body
        .get("tools")
        .is_some_and(|tools| tools.as_array().is_some_and(|items| !items.is_empty()))
    {
        stream_answer(json!({"content": "title"}), "stop")
    } else {
        let (step, body) = {
            let mut guard = state.lock().expect("model state");
            guard.bodies.push(body.clone());
            (guard.bodies.len(), body)
        };
        match play_whole_program(step, &body) {
            Move::Text(text) => stream_answer(json!({"content": text}), "stop"),
            Move::Tool(name, arguments) => {
                let call = json!({
                    "name": name,
                    "arguments": serde_json::to_string(&arguments).expect("arguments json"),
                });
                stream_answer(
                    json!({
                        "tool_calls": [{
                            "index": 0,
                            "id": format!("c{step}"),
                            "type": "function",
                            "function": call,
                        }]
                    }),
                    "tool_calls",
                )
            }
        }
    };
    write_http(&mut stream, &answer);
}

fn start_blocking_model() -> BlockingModel {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind model server");
    let address = listener.local_addr().expect("address");
    listener.set_nonblocking(true).expect("nonblocking listener");
    let state = Arc::new(Mutex::new(BlockingModelState {
        bodies: Vec::new(),
        keys: HashSet::new(),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_state = Arc::clone(&state);
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => handle_blocking_request(stream, &thread_state),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    BlockingModel {
        port: address.port(),
        state,
        stop,
        thread: Some(thread),
    }
}

fn leaked_key_files(folder: &Path, key: &Path, needle: &[u8], found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            leaked_key_files(&path, key, needle, found);
        } else if path != key {
            if let Ok(bytes) = fs::read(&path) {
                if find_bytes(&bytes, needle).is_some() {
                    found.push(path);
                }
            }
        }
    }
}

#[test]
fn test_the_whole_program_as_a_person_uses_it() {
    let _guard = env_guard();
    if !sandbox_ready() {
        return;
    }
    let model = start_blocking_model();
    let workspace = tempfile::tempdir().expect("workspace folder");
    let source = common::fake_office::source(workspace.path());
    let gitconfig = base::write_gitconfig(workspace.path());
    let root = tempfile::Builder::new()
        .prefix("aic-")
        .tempdir_in("/tmp")
        .expect("temporary root");
    let real = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for folder in ["config", "agents", "skills"] {
        copy_folder_without_local(&real.join(folder), &root.path().join(folder));
    }
    let key = root.path().join("key");
    fs::write(&key, "sk-file\n").expect("write key");
    fs::write(
        root.path().join("config/local.toml"),
        format!(
            "slice = {}\n[providers.planet-express]\nbase_url = \"http://127.0.0.1:{}/v1\"\napi_key_file = {}\n[concurrency]\nmin_free_memory_mb = 1\nmax_load_per_cpu = 99\n[web]\nport = 0\n",
            toml_string(&base::slice()),
            model.port,
            toml_string(key.to_str().expect("key path")),
        ),
    )
    .expect("write local config");
    let bin = env!("CARGO_BIN_EXE_ai-council");
    let done = std::process::Command::new(bin)
        .args([
            "run",
            "--repo",
            source.to_str().expect("source path"),
            "--data",
            "local_only",
            "--path",
            "app.py",
            "--no-plan",
            "--check",
            "python3 -c 'import app; print(app.y)'",
            "Add y = 2 to app.py",
        ])
        .env("AI_COUNCIL_ROOT", root.path())
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run ai-council");
    let stdout = String::from_utf8_lossy(&done.stdout);
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("Web page: http://127.0.0.1:"), "{stdout}");
    let job = stdout
        .split("ai-council deliver ")
        .nth(1)
        .expect("deliver command")
        .split('`')
        .next()
        .expect("job id")
        .to_string();
    let taken = std::process::Command::new(bin)
        .args(["deliver", &job])
        .env("AI_COUNCIL_ROOT", root.path())
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("deliver ai-council");
    let taken_out = String::from_utf8_lossy(&taken.stdout);
    let taken_err = String::from_utf8_lossy(&taken.stderr);
    assert!(taken.status.success(), "{taken_out}{taken_err}");
    assert!(
        taken_out.contains("feat/add-y-2-to-app-py"),
        "{taken_out}{taken_err}"
    );
    let shown = std::process::Command::new("git")
        .args(["show", "feat/add-y-2-to-app-py:app.py"])
        .current_dir(&source)
        .output()
        .expect("show branch");
    assert_eq!(String::from_utf8_lossy(&shown.stdout), "x = 1\ny = 2\n");
    assert_eq!(
        fs::read_to_string(source.join("app.py")).expect("read source app"),
        "x = 1\n"
    );
    let guard = model.state.lock().expect("model state");
    assert_eq!(
        guard.keys,
        HashSet::from(["Bearer sk-file".to_string()])
    );
    for body in &guard.bodies {
        let text = message_text(body);
        if text.contains("Review a colleague's change") {
            assert!(text.contains("+y = 2"), "{text}");
        }
    }
    drop(guard);
    let mut leaked = Vec::new();
    leaked_key_files(root.path(), &key, b"sk-file", &mut leaked);
    assert!(leaked.is_empty(), "the key leaked into {leaked:?}");
}
