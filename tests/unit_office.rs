mod common;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::rc::Rc;

use ai_council::adapters::allowances::Allowances;
use ai_council::adapters::base::{Adapter, Turn};
use ai_council::adapters::formats::Allowance;
use ai_council::config::{BALANCED, OrderedMap, Settings};
use ai_council::db::Database;
use ai_council::mailbox::mailbox::{HUMAN, SendOptions};
use ai_council::models::{
    now, Author, DataPolicy, Gauge, Level, MessageType, Mode, Outcome, ReviewNeed, Role,
    TaskKind, TaskState as S, TurnResult, Usage,
};
use ai_council::orchestrator::office::{
    AdapterMap, KILL, Orchestrator, is_open, wake, wake_socket,
};
use ai_council::orchestrator::store::{TaskFields, TaskStore, job_from};
use ai_council::security::broker::{Answer, Grant};
use common::base;
use serde_json::json;
use tempfile::TempDir;

struct TestAdapter {
    capacity: usize,
}

#[async_trait::async_trait(?Send)]
impl Adapter for TestAdapter {
    fn written(&self) -> bool {
        false
    }

    async fn run(&self, _turn: Turn) -> TurnResult {
        unreachable!("the decision tests do not run turns")
    }

    async fn problems(&self) -> Vec<String> {
        Vec::new()
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn gauge(&self) -> Option<Gauge> {
        None
    }

    async fn aclose(&self) {}
}

fn adapters() -> AdapterMap {
    let mut map: AdapterMap = OrderedMap::new();
    for name in ["fhnw", "claude", "codex"] {
        map.insert(
            name.to_string(),
            Rc::new(TestAdapter { capacity: 4 }) as Rc<dyn Adapter>,
        );
    }
    map
}

struct Fixture {
    _root: TempDir,
    _database_folder: TempDir,
    settings: Rc<Settings>,
    db: Rc<Database>,
    store: TaskStore,
    office: Rc<Orchestrator>,
}

fn fixture() -> Fixture {
    fixture_with(|_| {})
}

fn fixture_with(change: impl FnOnce(&mut Settings)) -> Fixture {
    let (root, mut settings) = base::settings_fixture();
    fs::create_dir_all(root.path().join("state")).expect("create state folder");
    change(&mut settings);
    let (database_folder, db) = base::db();
    let store = base::store(&db);
    let settings = Rc::new(settings);
    let office = Orchestrator::new(Rc::clone(&settings), Rc::clone(&db), |_| adapters());
    Fixture {
        _root: root,
        _database_folder: database_folder,
        settings,
        db,
        store,
        office,
    }
}

#[test]
fn test_wake_socket_wake_and_is_open() {
    let (root, settings) = base::settings_fixture();
    let path = wake_socket(&settings);
    assert_eq!(path, root.path().join("state").join("wake.sock"));
    fs::create_dir_all(root.path().join("state")).expect("create state folder");

    assert!(!is_open(&settings));
    assert!(!wake(&settings));

    let listener = UnixDatagram::bind(&path).expect("bind wake socket");
    assert!(is_open(&settings));
    assert!(wake(&settings));
    let mut buffer = [0u8; 8];
    let count = listener.recv(&mut buffer).expect("receive wake");
    assert_eq!(&buffer[..count], b"1");
}

#[test]
fn test_a_stricter_task_blocks_external_agents_for_the_whole_job() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[
            ("strict", json!({"data_policy": "local_only"})),
            ("b", json!({"agent": "claude", "kind": "research"})),
        ],
    )
    .expect("add tasks");
    let task = f.store.get(&ids["b"]).expect("task");

    let staff = f.settings.staff();
    let claude = staff.get("claude").expect("claude");
    let ada = staff.get("ada").expect("ada");
    let verdict = f.office.may_see(&claude, &task).expect("verdict");
    assert!(!verdict.allowed);
    assert!(verdict.reason.contains("data policy"));
    assert!(f.office.may_see(&ada, &task).expect("verdict").allowed);

    let chosen = f
        .office
        .choose(&task, &HashSet::new(), &HashMap::new())
        .expect("choose");
    assert!(chosen.is_none());
    let parked = f.store.get(&task.id).expect("parked task");
    assert_eq!(parked.state, S::NeedsHelp);
    assert!(parked.reason.starts_with("data policy"));
}

#[test]
fn test_choose_copies_elastic_agents_but_not_fixed_agents() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &[], &[("a", json!({}))]).expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    let busy: HashSet<String> = ["ada", "ben"].into_iter().map(str::to_string).collect();

    let chosen = f
        .office
        .choose(&task, &busy, &HashMap::new())
        .expect("choose")
        .expect("a copy");
    assert_eq!(chosen.id, "ada-2");
    assert!(chosen.elastic);
    assert_eq!(chosen.provider, "fhnw");

    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("b", json!({"agent": "ada", "kind": "research"}))],
    )
    .expect("add task with fixed agent");
    let fixed = f.store.get(&ids["b"]).expect("task");
    let busy: HashSet<String> = ["ada"].into_iter().map(str::to_string).collect();
    assert!(f
        .office
        .choose(&fixed, &busy, &HashMap::new())
        .expect("choose")
        .is_none());
    let unchanged = f.store.get(&fixed.id).expect("task");
    assert_eq!(unchanged.state, S::Ready);
}

#[test]
fn test_choose_parks_a_task_while_its_provider_waits_and_skips_paused_ones() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("a", json!({"agent": "claude", "kind": "research"}))],
    )
    .expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    let until = now() + 120.0;
    f.office
        .providers
        .failed("claude", Outcome::Unavailable, "HTTP 503", Some(until))
        .expect("mark provider failed");

    assert!(f
        .office
        .choose(&task, &HashSet::new(), &HashMap::new())
        .expect("choose")
        .is_none());
    let parked = f.store.get(&task.id).expect("parked task");
    assert_eq!(parked.state, S::WaitingQuota);
    assert_eq!(parked.reason, "claude: HTTP 503 (resets)");
    assert!((parked.not_before - until).abs() < 1e-9);

    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("b", json!({"agent": "codex", "kind": "research"}))],
    )
    .expect("add task");
    let task = f.store.get(&ids["b"]).expect("task");
    f.office
        .providers
        .pause("codex", true, Some("maintenance"))
        .expect("pause provider");
    assert!(f
        .office
        .choose(&task, &HashSet::new(), &HashMap::new())
        .expect("choose")
        .is_none());
    let untouched = f.store.get(&task.id).expect("task");
    assert_eq!(untouched.state, S::Ready);
}

#[test]
fn test_candidates_follow_tried_turns_and_planners() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("a", json!({})), ("plan", json!({"kind": "plan"}))],
    )
    .expect("add tasks");
    let task = f.store.get(&ids["a"]).expect("task");
    let before: Vec<String> = f
        .office
        .candidates(&task)
        .expect("candidates")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(before, vec!["ada", "ben"]);

    f.db.insert(
        "attempts",
        &[
            ("id", &"a-before"),
            ("task_id", &task.id),
            ("number", &1i64),
            ("agent_id", &"ada"),
            ("provider", &"fhnw"),
            ("started_at", &now()),
        ],
    )
    .expect("insert attempt");
    let after: Vec<String> = f
        .office
        .candidates(&task)
        .expect("candidates")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(after, vec!["ben", "ada"]);
    assert_eq!(
        f.office
            .tried(std::slice::from_ref(&task))
            .expect("tried")
            .get("ada"),
        Some(&1usize)
    );

    let plan = f.store.get(&ids["plan"]).expect("plan");
    let planners: Vec<String> = f
        .office
        .candidates(&plan)
        .expect("candidates")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(planners, vec!["claude"]);
}

#[test]
fn test_plan_falls_back_to_an_explorer_when_no_senior_may_see_it() {
    let f = fixture_with(|settings| {
        settings.agents.insert(
            "explorer".to_string(),
            base::agent_for("explorer", Role::JuniorExplorer, "fhnw"),
        );
    });
    let job = base::make_job(&f.store, DataPolicy::LocalOnly, true, "/src/repo");
    let ids = base::add(&f.store, &job, &[], &[("plan", json!({"kind": "plan"}))])
        .expect("add plan");
    let plan = f.store.get(&ids["plan"]).expect("plan");
    let found: Vec<String> = f
        .office
        .candidates(&plan)
        .expect("candidates")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(found, vec!["explorer"]);
}

#[test]
fn test_reviewers_and_judges_respect_models_and_policy() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &[], &[("a", json!({"risk": "medium"}))])
        .expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    f.store
        .transition(
            &task.id,
            S::Running,
            "",
            TaskFields {
                agent_id: Some(Some("ada".to_string())),
                ..Default::default()
            },
        )
        .expect("start task");
    let task = f.store.get(&task.id).expect("task");

    let peer: Vec<String> = f
        .office
        .reviewers(&task, ReviewNeed::Peer)
        .expect("peer reviewers")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(peer, vec!["iris"]);

    let premium: Vec<String> = f
        .office
        .reviewers(&task, ReviewNeed::Premium)
        .expect("premium reviewers")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(premium, vec!["codex", "claude"]);

    let judges: Vec<String> = f
        .office
        .judges(&job)
        .expect("judges")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(judges, vec!["codex", "claude"]);

    let mut rescue_contract = task.contract.clone();
    rescue_contract.objective = "take over".to_string();
    rescue_contract.kind = TaskKind::Rescue;
    rescue_contract.agent = Some("codex".to_string());
    let rescue = f
        .store
        .internal(&task.id, &rescue_contract, "rescue:test", None)
        .expect("rescue task");
    f.store
        .claim(&rescue.id, "codex", "codex", "owner", 60.0)
        .expect("claim rescue")
        .expect("claimed");
    f.office.complete(&rescue.id, "done", None).expect("complete rescue");

    let after_rescue: Vec<String> = f
        .office
        .reviewers(&task, ReviewNeed::Premium)
        .expect("premium reviewers")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(after_rescue, vec!["claude"]);

    base::add(
        &f.store,
        &job,
        &[],
        &[("strict", json!({"data_policy": "local_only"}))],
    )
    .expect("add stricter task");
    assert!(f.office.judges(&job).expect("judges").is_empty());
}

#[test]
fn test_complete_retry_give_up_drop_note_and_restarts() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[
            ("a", json!({})),
            ("b", json!({})),
            ("review", json!({"kind": "review"})),
            ("d", json!({})),
            ("e", json!({})),
            ("g", json!({})),
        ],
    )
    .expect("add tasks");
    let task_a = f.store.get(&ids["a"]).expect("task");

    f.office
        .note("task.restarted", &task_a, "first try failed", Some("ada"))
        .expect("note");
    let text: String = f
        .db
        .value(
            "SELECT json_extract(data, '$.text') FROM events WHERE kind = 'task.restarted' AND task_id = ?",
            &[&task_a.id],
        )
        .expect("event text")
        .expect("event");
    assert_eq!(text, "first try failed");
    assert_eq!(f.office.restarts(&task_a).expect("restarts"), 1);
    f.office
        .note("task.other", &task_a, "not a restart", None)
        .expect("note");
    assert_eq!(f.office.restarts(&task_a).expect("restarts"), 1);

    f.store
        .transition(&ids["b"], S::NeedsHelp, "stuck", TaskFields::default())
        .expect("needs help");
    let task_b = f.store.get(&ids["b"]).expect("task");
    f.office
        .drop_tasks(std::slice::from_ref(&task_b))
        .expect("drop");
    let dropped = f.store.get(&task_b.id).expect("task");
    assert_eq!(dropped.state, S::Cancelled);
    assert_eq!(dropped.reason, "it goes on without this: stuck");
    assert_eq!(f.store.get(&task_a.id).expect("task").state, S::Ready);

    f.store
        .claim(&task_a.id, "ada", "fhnw", "owner", 60.0)
        .expect("claim")
        .expect("claimed");
    f.office.retry(&task_a.id, "oops", false).expect("retry");
    let retried = f.store.get(&task_a.id).expect("task");
    assert_eq!(retried.state, S::Ready);
    assert_eq!(retried.attempts, 1);
    assert_eq!(retried.reason, "oops");
    assert_eq!(retried.agent_id.as_deref(), Some("ada"));

    f.store
        .transition(
            &ids["review"],
            S::Running,
            "",
            TaskFields {
                agent_id: Some(Some("iris".to_string())),
                ..Default::default()
            },
        )
        .expect("start review");
    f.office
        .retry(&ids["review"], "again", true)
        .expect("retry review");
    let review = f.store.get(&ids["review"]).expect("review");
    assert_eq!(review.state, S::Ready);
    assert_eq!(review.agent_id, None);
    assert!(review.not_before > now() + 10.0);

    f.office
        .give_up(&ids["d"], "a person has to look")
        .expect("give up");
    let given_up = f.store.get(&ids["d"]).expect("task");
    assert_eq!(given_up.state, S::NeedsHelp);
    assert_eq!(given_up.reason, "a person has to look");

    let signed = Author {
        name: "Ada (m)".to_string(),
        email: "ada@ai-council.invalid".to_string(),
    };
    f.store
        .transition(
            &ids["e"],
            S::Running,
            "",
            TaskFields {
                agent_id: Some(Some("ada".to_string())),
                ..Default::default()
            },
        )
        .expect("start task");
    f.office
        .complete(&ids["e"], "done", Some(&signed))
        .expect("complete");
    let completed = f.store.get(&ids["e"]).expect("task");
    assert_eq!(completed.state, S::Completed);
    assert_eq!(completed.reason, "done");
    let event: String = f
        .db
        .value(
            "SELECT data FROM events WHERE kind = 'task.signed' AND task_id = ?",
            &[&ids["e"]],
        )
        .expect("event")
        .expect("signed event");
    let data: serde_json::Value = serde_json::from_str(&event).expect("event JSON");
    assert_eq!(data["name"], "Ada (m)");
    assert_eq!(data["email"], "ada@ai-council.invalid");

    f.store
        .transition(
            &ids["g"],
            S::Running,
            "",
            TaskFields {
                attempts: Some(2),
                ..Default::default()
            },
        )
        .expect("start task");
    f.office
        .retry(&ids["g"], "third failed", false)
        .expect("retry");
    let exhausted = f.store.get(&ids["g"]).expect("task");
    assert_eq!(exhausted.state, S::NeedsHelp);
    assert_eq!(exhausted.reason, "after 3 attempts: third failed");
    assert_eq!(exhausted.attempts, 3);
}

#[test]
fn test_fixed_mode_and_advisers() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[
            (
                "plan",
                json!({"kind": "plan", "validation": [{"run": "plan-test"}]}),
            ),
            (
                "a",
                json!({"validation": [{"run": "person-test"}, {"run": "plan-test"}]}),
            ),
        ],
    )
    .expect("add tasks");
    let task = f.store.get(&ids["a"]).expect("task");
    assert_eq!(f.office.fixed(&task).expect("fixed"), vec!["plan-test"]);

    let other = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &other,
        &[],
        &[("x", json!({"validation": [{"run": "one"}, {"run": "two"}]}))],
    )
    .expect("add task");
    let task_x = f.store.get(&ids["x"]).expect("task");
    assert_eq!(
        f.office.fixed(&task_x).expect("fixed"),
        vec!["one", "two"]
    );

    assert_eq!(f.office.mode(&job.id).expect("mode"), BALANCED);
    let unknown = f
        .store
        .create_job(job_from(
            "p",
            "o",
            "/src/repo",
            DataPolicy::ExternalAllowed,
            true,
            false,
            false,
            "gone",
        ))
        .expect("create job");
    assert_eq!(f.office.mode(&unknown.id).expect("mode"), Mode::default());

    let advisers: Vec<String> = f
        .office
        .advisers(&task)
        .expect("advisers")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(advisers, vec!["claude", "codex"]);
}

#[test]
fn test_create_reply_turns_and_open_replies() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &[], &[("a", json!({}))]).expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    let message = f
        .office
        .mailbox
        .send(SendOptions {
            task_id: task.id.clone(),
            sender: HUMAN.to_string(),
            recipient: "ada".to_string(),
            r#type: MessageType::Question,
            body: "what now?".to_string(),
            ..Default::default()
        })
        .expect("send message");
    assert!(f.office.open_replies().expect("open replies").is_empty());

    f.office.create_reply_turns().expect("create reply turns");
    let replies = f.office.open_replies().expect("open replies");
    assert_eq!(replies.len(), 1);
    let reply = &replies[0];
    assert_eq!(reply.contract.kind, TaskKind::Reply);
    assert_eq!(reply.contract.agent.as_deref(), Some("ada"));
    assert_eq!(reply.parent_id.as_deref(), Some(task.id.as_str()));
    assert_eq!(reply.contract.data_policy, DataPolicy::ExternalAllowed);
    assert_eq!(reply.contract.risk, Level::Low);
    assert_eq!(reply.contract.budget.max_attempts, 2);
    assert_eq!(reply.contract.budget.turn_timeout, 600);
    assert_eq!(
        reply.contract.budget.max_requests,
        task.contract.budget.max_requests
    );
    let dedupe: String = f
        .db
        .value(
            "SELECT dedupe_key FROM tasks WHERE id = ?",
            &[&reply.id],
        )
        .expect("dedupe key")
        .expect("key");
    assert_eq!(dedupe, format!("reply:{}", message.id));

    f.office.create_reply_turns().expect("create reply turns again");
    assert_eq!(f.office.open_replies().expect("open replies").len(), 1);
    let count: i64 = f
        .db
        .value(
            "SELECT count(*) FROM tasks WHERE parent_id = ? AND json_extract(contract, '$.kind') = 'reply'",
            &[&task.id],
        )
        .expect("count")
        .expect("count");
    assert_eq!(count, 1);
}

#[test]
fn test_used_status_and_spread() {
    let f = fixture_with(|settings| {
        settings
            .providers
            .get_mut("fhnw")
            .expect("provider")
            .max_per_day = Some(2);
    });
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &[], &[("a", json!({}))]).expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    assert_eq!(f.office.used("fhnw").expect("used"), 0.0);

    let insert_attempt = |id: &str, task_id: &str, number: i64, provider: &str, started: f64| {
        f.db.insert(
            "attempts",
            &[
                ("id", &id),
                ("task_id", &task_id),
                ("number", &number),
                ("agent_id", &"ada"),
                ("provider", &provider),
                ("started_at", &started),
            ],
        )
        .expect("insert attempt");
    };
    insert_attempt("a1", &task.id, 1, "fhnw", now() - 10.0);
    insert_attempt("a2", &task.id, 2, "fhnw", now() - 20.0);

    assert_eq!(f.office.used("fhnw").expect("used"), 1.0);
    let status = f.office.status("fhnw").expect("status");
    assert!(!status.available());
    assert!(status.reset_known);
    assert!(status
        .detail
        .contains("our own limit of 2 turns in 24 hours is reached"));
    assert!(status.down_until > now());

    let allowances = Allowances::new(Rc::clone(&f.db));
    allowances
        .save(
            "fhnw",
            &[Allowance {
                name: "5 hours".to_string(),
                used: 1.25,
                resets_at: Some(now() + 1000.0),
            }],
            true,
        )
        .expect("save allowance");
    assert_eq!(f.office.used("fhnw").expect("used"), 1.25);

    allowances
        .save(
            "claude",
            &[Allowance {
                name: "week".to_string(),
                used: 0.5,
                resets_at: None,
            }],
            true,
        )
        .expect("save allowance");
    let staff = f.settings.staff();
    let ada = staff.get("ada").expect("ada");
    let claude = staff.get("claude").expect("claude");
    let spread: Vec<String> = f
        .office
        .spread(vec![ada, claude])
        .expect("spread")
        .into_iter()
        .map(|agent| agent.id)
        .collect();
    assert_eq!(spread, vec!["claude", "ada"]);
}

#[test]
fn test_save_gauge_and_record_answer() {
    let f = fixture();
    let gauge = Gauge {
        limit: 4,
        in_flight: 2,
        waiting: 1,
        speed: Some(11.5),
        normal_speed: Some(20.0),
    };
    f.office.save_gauge("fhnw", &gauge).expect("save gauge");
    let row = f
        .db
        .one(
            "SELECT \"limit\", in_flight, waiting, speed, normal_speed, updated_at FROM gauges WHERE provider = 'fhnw'",
            &[],
        )
        .expect("query gauge")
        .expect("gauge row");
    assert_eq!(row.get::<i64>("limit"), 4);
    assert_eq!(row.get::<i64>("in_flight"), 2);
    assert_eq!(row.get::<i64>("waiting"), 1);
    assert_eq!(row.get::<f64>("speed"), 11.5);
    assert_eq!(row.get::<f64>("normal_speed"), 20.0);
    assert!(row.get::<f64>("updated_at") > 0.0);

    let record = f.office.record_answer("fhnw");
    let grant = Grant::new("t1", "a1", 1.0, 1000.0, HashSet::new());
    let answer = Answer {
        seconds: 1.5,
        first_token: 0.2,
        speed: Some(12.5),
        in_flight: 2,
        usage: Usage {
            requests: 1,
            input_tokens: 10,
            output_tokens: 5,
        },
    };
    record(&grant, &answer);
    let row = f
        .db
        .one(
            "SELECT provider, attempt_id, seconds, first_token, speed, in_flight, input_tokens, output_tokens FROM answers WHERE attempt_id = 'a1'",
            &[],
        )
        .expect("query answer")
        .expect("answer row");
    assert_eq!(row.get::<String>("provider"), "fhnw");
    assert_eq!(row.get::<String>("attempt_id"), "a1");
    assert_eq!(row.get::<f64>("seconds"), 1.5);
    assert_eq!(row.get::<f64>("first_token"), 0.2);
    assert_eq!(row.get::<f64>("speed"), 12.5);
    assert_eq!(row.get::<i64>("in_flight"), 2);
    assert_eq!(row.get::<i64>("input_tokens"), 10);
    assert_eq!(row.get::<i64>("output_tokens"), 5);
}

#[test]
fn test_result_text_reads_the_latest_ok_attempt_with_replacement() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &[], &[("a", json!({}))]).expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    assert_eq!(f.office.result_text(&task.id).expect("result"), "");

    let insert_attempt = |id: &str, number: i64, outcome: &str| {
        f.db.insert(
            "attempts",
            &[
                ("id", &id),
                ("task_id", &task.id),
                ("number", &number),
                ("agent_id", &"ada"),
                ("provider", &"fhnw"),
                ("started_at", &now()),
                ("outcome", &outcome),
            ],
        )
        .expect("insert attempt");
    };
    insert_attempt("a-error", 1, "error");
    insert_attempt("a-ok-1", 2, "ok");
    insert_attempt("a-ok-2", 3, "ok");
    let old = f.office.gate.folder(&task, "a-ok-1");
    fs::create_dir_all(&old).expect("artifact folder");
    fs::write(old.join("result.md"), "old").expect("write result");
    let newest = f.office.gate.folder(&task, "a-ok-2");
    fs::create_dir_all(&newest).expect("artifact folder");
    fs::write(newest.join("result.md"), b"new\xff").expect("write result");
    assert_eq!(
        f.office.result_text(&task.id).expect("result"),
        "new\u{FFFD}"
    );
}

#[test]
fn test_broker_gate_and_objection() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("a", json!({"agent": "claude", "kind": "research"}))],
    )
    .expect("add task");
    let task = f.store.get(&ids["a"]).expect("task");
    f.store
        .claim(&task.id, "claude", "claude", "owner", 60.0)
        .expect("claim")
        .expect("claimed");
    assert_eq!(f.office.stopped("claude", &task.id).expect("stopped"), None);

    let grant = Grant::new(task.id.clone(), "a1", 1.0, 1000.0, HashSet::new());
    let gate = f.office.inference_gate("claude");
    assert_eq!(gate(&grant), None);

    let missing = Grant::new("missing-task", "a2", 1.0, 1000.0, HashSet::new());
    assert!(gate(&missing).is_some());

    f.db.set_flag(KILL, Some("1")).expect("set kill");
    assert_eq!(
        f.office.stopped("claude", &task.id).expect("stopped"),
        Some("the office was stopped".to_string())
    );
    assert_eq!(
        gate(&grant),
        Some("the office was stopped".to_string())
    );
    f.db.set_flag(KILL, None).expect("clear kill");

    f.office
        .providers
        .pause("claude", true, Some("maintenance"))
        .expect("pause");
    assert_eq!(
        f.office.stopped("claude", &task.id).expect("stopped"),
        Some("claude is paused".to_string())
    );
    f.office
        .providers
        .pause("claude", false, None)
        .expect("resume");

    f.office
        .complete(&task.id, "done", None)
        .expect("complete task");
    assert_eq!(
        f.office.stopped("claude", &task.id).expect("stopped"),
        Some("the task is not running any more".to_string())
    );

    let ids = base::add(
        &f.store,
        &job,
        &[],
        &[("b", json!({"agent": "claude", "kind": "research"}))],
    )
    .expect("add task");
    let task_b = f.store.get(&ids["b"]).expect("task");
    f.store
        .claim(&task_b.id, "claude", "claude", "owner", 60.0)
        .expect("claim")
        .expect("claimed");
    let claude = f.settings.staff().get("claude").expect("claude");
    let task_b = f.store.get(&task_b.id).expect("task");
    assert_eq!(
        f.office.objection(&claude, &task_b).expect("objection"),
        None
    );

    base::add(
        &f.store,
        &job,
        &[],
        &[("strict", json!({"data_policy": "local_only"}))],
    )
    .expect("add stricter task");
    let task_b = f.store.get(&task_b.id).expect("task");
    let objection = f
        .office
        .objection(&claude, &task_b)
        .expect("objection")
        .expect("blocked");
    assert!(objection.contains("data policy"));
}

#[test]
fn test_author_and_idle() {
    let f = fixture();
    let job = f
        .store
        .create_job(job_from(
            "p",
            "o",
            "/src/repo",
            DataPolicy::ExternalAllowed,
            true,
            true,
            false,
            "balanced",
        ))
        .expect("create job");
    let author = f.office.author(&job, Some("ada")).expect("author");
    assert_eq!(author.name, "Ada (m)");
    assert_eq!(author.email, "ada@ai-council.invalid");
    assert_eq!(f.office.author(&job, Some("ada-2")), Some(author));
    assert!(f.office.author(&job, None).is_none());
    let mut quiet = job.clone();
    quiet.github = false;
    assert!(f.office.author(&quiet, Some("ada")).is_none());

    assert!(f.office.idle().expect("idle"));
    let ids = base::add(&f.store, &job, &[], &[("a", json!({}))]).expect("add task");
    assert!(!f.office.idle().expect("idle"));
    f.store
        .transition(&ids["a"], S::Cancelled, "", TaskFields::default())
        .expect("cancel task");
    assert!(f.office.idle().expect("idle"));
}
