mod common;

use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::rc::Rc;

use ai_council::db::Database;
use ai_council::mailbox::agent_socket::{AgentOffice, Identity, MAX_CALLS, MAX_REQUEST};
use ai_council::mailbox::mailbox::{Decisions, Mailbox, SendOptions};
use ai_council::models::{Job, Message, MessageType, Role, TaskKind};
use ai_council::orchestrator::store::TaskStore;
use common::base;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command;

struct OfficeFixture {
    _database_folder: TempDir,
    _socket_folder: TempDir,
    socket: PathBuf,
    db: Rc<Database>,
    store: TaskStore,
    job: Job,
    task: String,
    wakes: Rc<Cell<usize>>,
    office: AgentOffice,
}

fn providers() -> HashMap<String, String> {
    base::agents()
        .values()
        .map(|agent| (agent.id.clone(), agent.provider.clone()))
        .collect()
}

fn mailbox_for(db: &Rc<Database>) -> Mailbox {
    let agents = base::agents();
    let providers = providers();
    Mailbox::new(
        Rc::clone(db),
        TaskStore::new(Rc::clone(db)),
        agents,
        move |agent_id| {
            let provider = providers
                .get(agent_id)
                .unwrap_or_else(|| panic!("unknown agent {agent_id}"));
            base::reach(provider)
        },
    )
}

async fn open_fixture(kind: TaskKind) -> OfficeFixture {
    let (database_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let task = ids["a"].clone();
    let providers = providers();
    let mailbox = {
        let providers = providers.clone();
        Mailbox::new(
            Rc::clone(&db),
            TaskStore::new(Rc::clone(&db)),
            base::agents(),
            move |agent_id| {
                let provider = providers
                    .get(agent_id)
                    .unwrap_or_else(|| panic!("unknown agent {agent_id}"));
                base::reach(provider)
            },
        )
    };
    let decisions = Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db)));
    let wakes = Rc::new(Cell::new(0));
    let wake_counter = Rc::clone(&wakes);
    let office = AgentOffice::new(
        TaskStore::new(Rc::clone(&db)),
        mailbox,
        decisions,
        move |agent_id| {
            let provider = providers
                .get(agent_id)
                .unwrap_or_else(|| panic!("unknown agent {agent_id}"));
            base::reach(provider)
        },
        60.0,
    )
    .with_wake(move || wake_counter.set(wake_counter.get() + 1));
    let socket_folder = tempfile::tempdir().expect("create socket folder");
    let socket = socket_folder.path().join("office.sock");
    let mut office = office;
    office
        .open(
            Identity::new("ada", &task, &job.id, "attempt-1", kind),
            &socket,
        )
        .await
        .expect("open office socket");
    OfficeFixture {
        _database_folder: database_folder,
        _socket_folder: socket_folder,
        socket,
        db,
        store,
        job,
        task,
        wakes,
        office,
    }
}

async fn request(path: &Path, request: Value) -> Value {
    let mut stream = UnixStream::connect(path).await.expect("connect to office");
    let mut line = serde_json::to_vec(&request).expect("encode request");
    line.push(b'\n');
    stream.write_all(&line).await.expect("write request");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("read answer");
    serde_json::from_slice(&answer).expect("decode answer")
}

async fn raw_request(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let mut stream = UnixStream::connect(path).await.expect("connect to office");
    let _ = stream.write_all(bytes).await;
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    answer
}

fn python3() -> Option<PathBuf> {
    let found = base::which("python3");
    if found.is_none() {
        println!("skipped: python3");
    }
    found
}

async fn run_script(
    python: &Path,
    script: &Path,
    site_folder: &Path,
    socket: &Path,
    args: &[&str],
) -> Output {
    let mut command = Command::new(python);
    command
        .arg(script)
        .args(args)
        .env("PYTHONPATH", site_folder)
        .env("AI_COUNCIL_TEST_SOCKET", socket)
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run the ai-council helper script")
}

fn seed_message(
    db: &Rc<Database>,
    task: &str,
    sender: &str,
    recipient: &str,
    body: &str,
) -> Message {
    mailbox_for(db)
        .send(SendOptions {
            task_id: task.to_string(),
            sender: sender.to_string(),
            recipient: recipient.to_string(),
            r#type: MessageType::Question,
            body: body.to_string(),
            ..SendOptions::default()
        })
        .expect("seed a message")
}

#[tokio::test(flavor = "current_thread")]
async fn test_socket_is_private_and_protocol_uses_identity_and_limits() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut fixture = open_fixture(TaskKind::Implement).await;
            let mode = fs::metadata(&fixture.socket)
                .expect("socket exists")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);

            let reply = request(
                &fixture.socket,
                json!({
                    "command": "msg",
                    "action": "send",
                    "to": "ben",
                    "type": "question",
                    "body": "hello from rust",
                    "reply_to": null,
                    "ref": ["src/x.py:10"],
                    "observed": true,
                    "urgent": true,
                    "wait": false
                }),
            )
            .await;
            assert_eq!(reply["ok"], true, "{reply}");
            let text = reply["text"].as_str().unwrap();
            assert!(text.starts_with("Sent m-"), "{text}");
            assert!(text.contains("to ben."), "{text}");
            assert!(fixture.wakes.get() >= 1);

            let row = fixture
                .db
                .one("SELECT * FROM messages", &[])
                .unwrap()
                .unwrap();
            assert_eq!(row.get::<String>("sender"), "ada");
            assert_eq!(row.get::<String>("recipient"), "ben");
            assert_eq!(row.get::<String>("evidence"), "observed");
            assert_eq!(row.get::<i64>("urgent"), 1);
            let refs: Value =
                serde_json::from_str(&row.get::<String>("refs")).unwrap();
            assert_eq!(refs, json!(["src/x.py:10"]));

            let wakes_before = fixture.wakes.get();
            let forged = request(
                &fixture.socket,
                json!({
                    "command": "msg",
                    "action": "send",
                    "to": "grace",
                    "type": "question",
                    "body": "try to be claude",
                    "reply_to": null,
                    "ref": [],
                    "observed": false,
                    "urgent": false,
                    "wait": false,
                    "sender": "claude"
                }),
            )
            .await;
            assert_eq!(forged["ok"], false, "{forged}");
            assert!(
                forged["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Invalid request:"),
                "{forged}"
            );
            assert_eq!(fixture.wakes.get(), wakes_before);
            assert_eq!(
                fixture
                    .db
                    .value::<i64>("SELECT count(*) FROM messages", &[])
                    .unwrap(),
                Some(1)
            );

            let malformed = raw_request(&fixture.socket, b"not json\n").await;
            let malformed: Value = serde_json::from_slice(&malformed).unwrap();
            assert_eq!(malformed["ok"], false);
            assert!(
                malformed["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Invalid request:"),
                "{malformed}"
            );

            let unknown = request(
                &fixture.socket,
                json!({"command": "msg", "action": "dance"}),
            )
            .await;
            assert_eq!(unknown["ok"], false);
            assert_eq!(unknown["text"], "unknown command msg_dance");

            let too_long = vec![b'x'; MAX_REQUEST + 1];
            let mut oversized = too_long.clone();
            oversized.push(b'\n');
            assert!(raw_request(&fixture.socket, &oversized).await.is_empty());

            let after = request(
                &fixture.socket,
                json!({
                    "command": "msg",
                    "action": "send",
                    "to": "grace",
                    "type": "question",
                    "body": "still alive",
                    "reply_to": null,
                    "ref": [],
                    "observed": false,
                    "urgent": false,
                    "wait": false
                }),
            )
            .await;
            assert_eq!(after["ok"], true, "{after}");

            let mut who = Identity::new(
                "ada",
                &fixture.task,
                &fixture.job.id,
                "calls",
                TaskKind::Implement,
            );
            for _ in 0..MAX_CALLS {
                let answer = fixture.office.answer(&mut who, b"{\"command\":\"nope\"}");
                assert_eq!(answer["ok"], false);
                assert_eq!(answer["text"], "unknown command nope");
            }
            let answer = fixture.office.answer(&mut who, b"{\"command\":\"nope\"}");
            assert_eq!(answer["ok"], false);
            assert_eq!(
                answer["text"],
                "Too many office requests in this turn. Finish your work."
            );
            assert_eq!(who.calls, MAX_CALLS + 1);

            fixture.office.close("attempt-1").await;
            assert!(!fixture.socket.exists());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_direct_office_commands_and_turn_restrictions() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut fixture = open_fixture(TaskKind::Implement).await;
            let incoming = seed_message(
                &fixture.db,
                &fixture.task,
                "ben",
                "ada",
                "Please check this",
            );

            let read = request(
                &fixture.socket,
                json!({"command": "msg", "action": "read", "all": false}),
            )
            .await;
            assert_eq!(read["ok"], true, "{read}");
            let text = read["text"].as_str().unwrap();
            assert!(text.contains(&format!("[{}]", incoming.id)), "{text}");
            assert!(text.contains("from ben to ada (inferred)"), "{text}");
            assert!(text.contains("Please check this"), "{text}");

            let read_again = request(
                &fixture.socket,
                json!({"command": "msg", "action": "read", "all": false}),
            )
            .await;
            assert_eq!(read_again["ok"], true);
            assert_eq!(read_again["text"], "No messages.");

            let ack = request(
                &fixture.socket,
                json!({"command": "msg", "action": "ack", "id": incoming.id}),
            )
            .await;
            assert_eq!(ack["ok"], true, "{ack}");
            assert_eq!(ack["text"], "Confirmed.");
            let wrong_ack = request(
                &fixture.socket,
                json!({"command": "msg", "action": "ack", "id": "m-missing"}),
            )
            .await;
            assert_eq!(wrong_ack["ok"], false);
            assert!(
                wrong_ack["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Refused: message 'm-missing' was not sent to ada"),
                "{wrong_ack}"
            );

            let thread = request(
                &fixture.socket,
                json!({"command": "msg", "action": "thread"}),
            )
            .await;
            assert_eq!(thread["ok"], true, "{thread}");
            assert!(
                thread["text"]
                    .as_str()
                    .unwrap()
                    .contains("Please check this")
            );

            let review = request(
                &fixture.socket,
                json!({"command": "ask-review", "body": "look at my work"}),
            )
            .await;
            assert_eq!(review["ok"], true, "{review}");
            let text = review["text"].as_str().unwrap();
            assert!(text.starts_with("Asked iris ("), "{text}");
            assert_eq!(
                fixture
                    .db
                    .one(
                        "SELECT * FROM messages WHERE type = 'review_request'",
                        &[]
                    )
                    .unwrap()
                    .unwrap()
                    .get::<String>("data_policy"),
                "external_allowed"
            );

            let recorded = request(
                &fixture.socket,
                json!({
                    "command": "decisions",
                    "add": "Use SQLite",
                    "body": "simple and local"
                }),
            )
            .await;
            assert_eq!(recorded["ok"], true, "{recorded}");
            let decision_text = recorded["text"].as_str().unwrap();
            assert!(decision_text.starts_with("Recorded d-"), "{decision_text}");
            let decision_id = decision_text
                .trim_start_matches("Recorded ")
                .trim_end_matches('.')
                .to_string();
            let listed = request(
                &fixture.socket,
                json!({"command": "decisions", "add": null, "body": ""}),
            )
            .await;
            assert_eq!(listed["ok"], true, "{listed}");
            assert_eq!(
                listed["text"],
                format!("[{decision_id}] Use SQLite (ada): simple and local")
            );
            let invalid_decision = request(
                &fixture.socket,
                json!({"command": "decisions", "add": "x", "body": "   "}),
            )
            .await;
            assert_eq!(invalid_decision["ok"], false);
            assert!(
                invalid_decision["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Invalid request: a decision needs")
            );

            let submit = json!({
                "command": "task",
                "action": "submit",
                "role": "junior_explorer",
                "path": [],
                "check": ["true"],
                "spec": "look around",
                "wait": false,
                "objective": "explore the repository"
            });
            let submitted = request(&fixture.socket, submit.clone()).await;
            assert_eq!(submitted["ok"], true, "{submitted}");
            let text = submitted["text"].as_str().unwrap();
            assert!(text.starts_with("Submitted t-"), "{text}");
            assert!(text.ends_with(" Do not change those files yourself."), "{text}");
            let child_id = text
                .trim_start_matches("Submitted ")
                .split('.')
                .next()
                .unwrap()
                .to_string();
            let child = fixture.store.get(&child_id).unwrap();
            assert_eq!(child.parent_id.as_deref(), Some(fixture.task.as_str()));
            assert_eq!(child.contract.kind, TaskKind::Research);
            assert_eq!(child.contract.role, Role::JuniorExplorer);
            assert_eq!(child.contract.objective, "explore the repository");
            assert_eq!(child.contract.permitted_paths, vec!["**".to_string()]);
            assert_eq!(child.contract.validation.len(), 1);
            assert_eq!(child.contract.validation[0].run, "true");
            assert_eq!(child.contract.validation[0].timeout, 600);
            let again = request(&fixture.socket, submit).await;
            assert_eq!(again["ok"], true, "{again}");
            assert!(
                again["text"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("Submitted {child_id}.")),
                "{again}"
            );
            assert_eq!(
                fixture
                    .db
                    .value::<i64>(
                        "SELECT count(*) FROM tasks WHERE parent_id = ?",
                        &[&fixture.task]
                    )
                    .unwrap(),
                Some(1)
            );
            let refused_role = request(
                &fixture.socket,
                json!({
                    "command": "task",
                    "action": "submit",
                    "role": "chief_architect",
                    "path": [],
                    "check": [],
                    "spec": "",
                    "wait": false,
                    "objective": "no"
                }),
            )
            .await;
            assert_eq!(refused_role["ok"], false);
            assert_eq!(
                refused_role["text"],
                "Refused: possible roles: documentation_specialist, junior_debugger, junior_developer, junior_explorer, junior_tester. Ask others with `msg send`"
            );

            let reply_socket = fixture
                ._socket_folder
                .path()
                .join("reply.sock");
            fixture
                .office
                .open(
                    Identity::new(
                        "ada",
                        &fixture.task,
                        &fixture.job.id,
                        "reply-attempt",
                        TaskKind::Reply,
                    ),
                    &reply_socket,
                )
                .await
                .unwrap();
            let blocked = request(
                &reply_socket,
                json!({
                    "command": "msg",
                    "action": "send",
                    "to": "ben",
                    "type": "question",
                    "body": "new thread",
                    "reply_to": null,
                    "ref": [],
                    "observed": false,
                    "urgent": false,
                    "wait": false
                }),
            )
            .await;
            assert_eq!(blocked["ok"], false);
            assert_eq!(
                blocked["text"],
                "Refused: in a reply turn you cannot start a new conversation or wait; give your answer now"
            );
            let review_blocked = request(
                &reply_socket,
                json!({"command": "ask-review", "body": "no"}),
            )
            .await;
            assert_eq!(review_blocked["ok"], false);
            assert_eq!(
                review_blocked["text"],
                "Refused: in a reply turn you cannot ask for a review; give your answer now"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_unchanged_python_helper_script_uses_the_socket() {
    let Some(python) = python3() else {
        return;
    };
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let fixture = open_fixture(TaskKind::Implement).await;
            let script = ai_council::package_dir()
                .join("sandbox_files")
                .join("ai-council");
            assert!(script.is_file(), "the helper script exists");
            let site_folder = tempfile::tempdir().expect("create site folder");
            fs::write(
                site_folder.path().join("sitecustomize.py"),
                concat!(
                    "import os, socket\n",
                    "_target = os.environ.get('AI_COUNCIL_TEST_SOCKET')\n",
                    "if _target:\n",
                    "    _real = socket.socket.connect\n",
                    "    def _connect(self, address):\n",
                    "        if address == '/run/council/office.sock':\n",
                    "            address = _target\n",
                    "        return _real(self, address)\n",
                    "    socket.socket.connect = _connect\n",
                ),
            )
            .unwrap();

            let send = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &[
                    "msg",
                    "send",
                    "--to",
                    "ben",
                    "--type",
                    "question",
                    "--ref",
                    "app.py:1",
                    "--observed",
                    "--urgent",
                    "hello from the helper",
                ],
            )
            .await;
            assert!(send.status.success(), "{send:?}");
            let stdout = String::from_utf8_lossy(&send.stdout);
            assert!(stdout.contains("Sent m-") && stdout.contains("to ben."), "{stdout}");
            let row = fixture
                .db
                .one("SELECT * FROM messages", &[])
                .unwrap()
                .unwrap();
            assert_eq!(row.get::<String>("sender"), "ada");
            assert_eq!(row.get::<String>("body"), "hello from the helper");
            assert_eq!(row.get::<String>("evidence"), "observed");
            assert_eq!(row.get::<i64>("urgent"), 1);

            let refused = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["msg", "send", "--to", "nobody", "hello"],
            )
            .await;
            assert_eq!(refused.status.code(), Some(1));
            let refused_out = String::from_utf8_lossy(&refused.stdout);
            assert_eq!(refused_out.trim_end(), "Refused: unknown recipient 'nobody'");

            let incoming = seed_message(
                &fixture.db,
                &fixture.task,
                "ben",
                "ada",
                "A message for the script",
            );
            let read = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["msg", "read"],
            )
            .await;
            assert!(read.status.success(), "{read:?}");
            let read_out = String::from_utf8_lossy(&read.stdout);
            assert_eq!(
                read_out.trim_end(),
                format!(
                    "[{}] question from ben to ada (inferred)\nA message for the script",
                    incoming.id
                )
            );
            let ack = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["msg", "ack", &incoming.id],
            )
            .await;
            assert!(ack.status.success(), "{ack:?}");
            assert_eq!(String::from_utf8_lossy(&ack.stdout).trim_end(), "Confirmed.");

            let thread = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["msg", "thread"],
            )
            .await;
            assert!(thread.status.success(), "{thread:?}");
            let thread_out = String::from_utf8_lossy(&thread.stdout);
            assert!(thread_out.contains("hello from the helper"), "{thread_out}");
            assert!(thread_out.contains("A message for the script"), "{thread_out}");

            let review = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["ask-review", "please look at this"],
            )
            .await;
            assert!(review.status.success(), "{review:?}");
            let review_out = String::from_utf8_lossy(&review.stdout);
            assert!(review_out.starts_with("Asked iris ("), "{review_out}");

            let decision = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["decisions", "--add", "Use SQLite", "simple and local"],
            )
            .await;
            assert!(decision.status.success(), "{decision:?}");
            let decision_out = String::from_utf8_lossy(&decision.stdout);
            assert!(decision_out.starts_with("Recorded d-"), "{decision_out}");
            let decision_id = decision_out
                .trim()
                .trim_start_matches("Recorded ")
                .trim_end_matches('.')
                .to_string();
            let listed = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["decisions"],
            )
            .await;
            assert!(listed.status.success(), "{listed:?}");
            let listed_out = String::from_utf8_lossy(&listed.stdout);
            assert!(listed_out.contains(&decision_id), "{listed_out}");
            assert!(listed_out.contains("Use SQLite (ada): simple and local"), "{listed_out}");

            let submit = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &[
                    "task",
                    "submit",
                    "--role",
                    "junior_developer",
                    "--check",
                    "true",
                    "--spec",
                    "small part",
                    "do a small part",
                ],
            )
            .await;
            assert!(submit.status.success(), "{submit:?}");
            let submit_out = String::from_utf8_lossy(&submit.stdout);
            assert!(submit_out.contains("Submitted t-"), "{submit_out}");
            assert!(
                submit_out.contains("Do not change those files yourself."),
                "{submit_out}"
            );
            assert_eq!(
                fixture
                    .db
                    .value::<i64>(
                        "SELECT count(*) FROM tasks WHERE parent_id = ?",
                        &[&fixture.task]
                    )
                    .unwrap(),
                Some(1)
            );

            let waiting = run_script(
                &python,
                &script,
                site_folder.path(),
                &fixture.socket,
                &["msg", "send", "--to", "ben", "--wait", "Which name?"],
            )
            .await;
            assert!(waiting.status.success(), "{waiting:?}");
            let waiting_out = String::from_utf8_lossy(&waiting.stdout);
            assert!(
                waiting_out.contains("End your turn now; you continue when the answer is here."),
                "{waiting_out}"
            );
            let wait_row = fixture
                .db
                .one(
                    "SELECT * FROM waits WHERE task_id = ?",
                    &[&fixture.task],
                )
                .unwrap()
                .unwrap();
            assert_eq!(wait_row.get::<String>("on_agent"), "ben");
            assert_eq!(wait_row.get::<String>("agent_id"), "ada");
        })
        .await;
}
