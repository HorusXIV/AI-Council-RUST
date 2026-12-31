mod common;

use std::rc::Rc;

use ai_council::compat;
use ai_council::config::{OrderedMap, Settings};
use ai_council::db::Database;
use ai_council::metrics::Use;
use ai_council::models::{Job, JobState, TaskContract};
use ai_council::report::{Line, Need, Report, collect, markdown};
use chrono::{Local, TimeZone};
use common::base::{self, KEY};
use serde_json::{Value, json};
use tempfile::TempDir;

fn at() -> f64 {
    Local
        .with_ymd_and_hms(2026, 12, 29, 8, 0, 0)
        .single()
        .expect("local test time")
        .timestamp() as f64
}

fn since() -> f64 {
    at() - 12.0 * 3600.0
}

fn local_time(when: f64, fmt: &str) -> String {
    Local
        .timestamp_opt(when as i64, 0)
        .single()
        .expect("local time")
        .format(fmt)
        .to_string()
}

struct World {
    _db_folder: TempDir,
    db: Rc<Database>,
    _settings_folder: TempDir,
    settings: Settings,
    store: ai_council::orchestrator::store::TaskStore,
}

impl World {
    fn new() -> Self {
        let (db_folder, db) = base::db();
        let (settings_folder, settings) = base::settings_fixture();
        let store = base::store(&db);
        Self {
            _db_folder: db_folder,
            db,
            _settings_folder: settings_folder,
            settings,
            store,
        }
    }

    fn see(&self) -> Report {
        collect(&self.db, &self.settings, since(), at()).expect("report")
    }

    /// A job whose events so far are old.
    fn new_job(&self, objective: &str, state: &str, age: f64) -> Job {
        let mut job = base::job(&self.store);
        let created = at() - age * 3600.0;
        self.db
            .execute(
                "UPDATE jobs SET created_at = ?, objective = ?, state = ? WHERE id = ?",
                &[&created, &objective, &state, &job.id],
            )
            .unwrap();
        self.db
            .execute(
                "UPDATE events SET at = ? WHERE job_id = ?",
                &[&created, &job.id],
            )
            .unwrap();
        job.objective = objective.to_string();
        job.state = state.parse().expect("job state");
        job.created_at = created;
        job
    }
}

fn put_as(
    db: &Rc<Database>,
    task: &str,
    state: &str,
    reason: &str,
    hours: f64,
    agent: &str,
    not_before: f64,
) {
    let updated_at = at() - hours * 3600.0;
    db.execute(
        "UPDATE tasks SET state = ?, reason = ?, updated_at = ?, agent_id = ?, not_before = ? WHERE id = ?",
        &[
            &state,
            &reason,
            &updated_at,
            &agent,
            &not_before,
            &task,
        ],
    )
    .unwrap();
}

fn put(db: &Rc<Database>, task: &str, state: &str, reason: &str, hours: f64) {
    put_as(db, task, state, reason, hours, "ada", 0.0);
}

fn event(db: &Rc<Database>, kind: &str, job: &Job, hours: f64, data: Value) {
    let at = at() - hours * 3600.0;
    let data = compat::json_dumps(&data);
    db.insert(
        "events",
        &[
            ("at", &at),
            ("kind", &kind),
            ("job_id", &job.id),
            ("data", &data),
        ],
    )
    .unwrap();
}

fn pull(db: &Rc<Database>, job: &Job, state: &str, number: Option<i64>, note: &str) {
    let since = at();
    let repository = "lea/shop";
    let base_branch = "main";
    let branch = "b";
    let head = "h";
    let url = match number {
        Some(number) if number != 0 => format!("https://github.com/lea/shop/pull/{number}"),
        _ => String::new(),
    };
    let title = "t";
    let next_look = 0.0;
    let failures = 0i64;
    let task_id: Option<String> = None;
    let asked = 0.0;
    let review = "";
    let judged = "";
    let rounds = 0i64;
    let again = 0i64;
    db.insert(
        "pull_requests",
        &[
            ("job_id", &job.id),
            ("repository", &repository),
            ("base", &base_branch),
            ("branch", &branch),
            ("head", &head),
            ("number", &number),
            ("url", &url),
            ("title", &title),
            ("state", &state),
            ("note", &note),
            ("since", &since),
            ("next_look", &next_look),
            ("failures", &failures),
            ("task_id", &task_id),
            ("asked", &asked),
            ("review", &review),
            ("judged", &judged),
            ("rounds", &rounds),
            ("again", &again),
        ],
    )
    .unwrap();
}

#[test]
fn test_nothing_at_all() {
    let world = World::new();
    let report = world.see();
    assert_eq!(
        report,
        Report {
            since: since(),
            at: at(),
            needs: vec![],
            jobs: vec![],
            providers: vec![],
            used: OrderedMap::new(),
        }
    );
}

#[test]
fn test_which_jobs() {
    let world = World::new();
    world.new_job("Open", "ACTIVE", 40.0);
    let done = world.new_job("Done", "FINISHED", 30.0);
    let quiet = world.new_job("Quiet", "FINISHED", 50.0);
    event(&world.db, "job.state", &done, 2.0, json!({"state": "FINISHED"}));
    event(&world.db, "job.state", &quiet, 13.0, json!({"state": "FINISHED"}));
    let report = world.see();
    let found: Vec<(String, String)> = report
        .jobs
        .iter()
        .map(|part| (part.metrics.objective.clone(), part.result.clone()))
        .collect();
    assert_eq!(
        found,
        vec![
            ("Open".to_string(), "in progress".to_string()),
            ("Done".to_string(), "nothing was changed".to_string()),
        ]
    );
}

#[test]
fn test_tasks_of_a_job() {
    let world = World::new();
    let job = world.new_job("Codes", "ACTIVE", 20.0);
    let ids = base::add(
        &world.store,
        &job,
        &[],
        &[
            ("a", json!({})),
            ("b", json!({"kind": "research", "role": "junior_explorer"})),
            ("c", json!({})),
            ("d", json!({})),
            ("e", json!({})),
            ("f", json!({})),
            ("g", json!({})),
            ("r", json!({"kind": "review"})),
        ],
    )
    .unwrap();
    put(&world.db, &ids["a"], "COMPLETED", "", 1.0);
    put_as(&world.db, &ids["b"], "COMPLETED", "", 2.0, "iris", 0.0);
    put(&world.db, &ids["c"], "COMPLETED", "", 13.0); // before the report
    put(
        &world.db,
        &ids["d"],
        "FAILED",
        &format!("no way with {KEY}\nsecond line"),
        1.0,
    );
    put(&world.db, &ids["e"], "CANCELLED", "", 1.0);
    put_as(
        &world.db,
        &ids["f"],
        "WAITING_QUOTA",
        "codex: usage limit reached",
        1.0,
        "ada",
        at() + 5400.0,
    );
    put_as(
        &world.db,
        &ids["g"],
        "WAITING_QUOTA",
        "claude: no answer",
        1.0,
        "ada",
        at() - 60.0,
    );
    put(&world.db, &ids["r"], "COMPLETED", "", 1.0); // reviews are not listed
    let report = world.see();
    let part = &report.jobs[0];
    assert_eq!(
        part.completed,
        vec![
            Line {
                title: "b".to_string(),
                note: "iris".to_string(),
            },
            Line {
                title: "a".to_string(),
                note: "ada".to_string(),
            },
        ]
    );
    assert_eq!(
        part.failed,
        vec![Line {
            title: "d".to_string(),
            note: "no way with [key removed]".to_string(),
        }]
    );
    assert_eq!(
        part.parked,
        vec![
            Line {
                title: "f".to_string(),
                note: "codex: usage limit reached, goes on at 09:30".to_string(),
            },
            Line {
                title: "g".to_string(),
                note: "claude: no answer".to_string(),
            },
        ]
    );
}

#[test]
fn test_decisions() {
    let world = World::new();
    let job = world.new_job("Codes", "ACTIVE", 20.0);
    for (id, hours, supersedes) in [
        ("old", 13.0, None),
        ("wrong", 3.0, None),
        ("right", 2.0, Some("wrong")),
    ] {
        let created_at = at() - hours * 3600.0;
        let title = format!("{id} way");
        let body = "Because.\nMore.";
        let data_policy = "unset";
        let author = "claude";
        let supersedes: Option<&str> = supersedes;
        let no_task: Option<String> = None;
        world
            .db
            .insert(
                "decisions",
                &[
                    ("id", &id),
                    ("job_id", &job.id),
                    ("task_id", &no_task),
                    ("author", &author),
                    ("title", &title),
                    ("body", &body),
                    ("data_policy", &data_policy),
                    ("supersedes", &supersedes),
                    ("created_at", &created_at),
                ],
            )
            .unwrap();
    }
    let report = world.see();
    assert_eq!(
        report.jobs[0].decisions,
        vec![Line {
            title: "right way".to_string(),
            note: "Because.".to_string(),
        }]
    );
}

#[derive(Clone, Copy)]
enum Extra {
    Delivered,
    Pull(&'static str, Option<i64>),
}

#[test]
fn test_what_became_of_the_work() {
    let cases = [
        ("FINISHED", None, "ready to be delivered", true),
        ("FINISHED", Some(Extra::Delivered), "delivered as feat/codes", false),
        ("FINISHED", Some(Extra::Pull("merged", Some(7))), "pull request 7 is merged", false),
        ("ACTIVE", Some(Extra::Pull("reviewing", Some(7))), "pull request 7 waits for Copilot", false),
        ("ACTIVE", Some(Extra::Pull("working", None)), "the pull request is opened when the work is finished", false),
        ("CANCELLED", None, "cancelled", false),
        ("PAUSED", None, "paused", false),
    ];
    for (state, extra, result, need_ready) in cases {
        let world = World::new();
        let job = world.new_job("Codes", state, 20.0);
        let ids = base::add(&world.store, &job, &["a"], &[]).unwrap();
        put(&world.db, &ids["a"], "COMPLETED", "", 1.0);
        event(&world.db, "job.state", &job, 1.0, json!({"state": state}));
        match extra {
            Some(Extra::Delivered) => {
                event(
                    &world.db,
                    "job.delivered",
                    &job,
                    2.0,
                    json!({"branch": "feat/other"}),
                );
                event(
                    &world.db,
                    "job.delivered",
                    &job,
                    1.0,
                    json!({"branch": "feat/codes"}),
                );
            }
            Some(Extra::Pull(pull_state, number)) => {
                pull(&world.db, &job, pull_state, number, "");
            }
            None => {}
        }
        let report = world.see();
        let results: Vec<&str> = report.jobs.iter().map(|part| part.result.as_str()).collect();
        assert_eq!(results, vec![result], "{state} {result}");
        let expected_needs = if need_ready {
            vec![Need {
                what: "“Codes” is ready".to_string(),
                how: format!("ai-council deliver {}", job.id),
            }]
        } else {
            vec![]
        };
        assert_eq!(report.needs, expected_needs, "{state} {result}");
    }
}

#[test]
fn test_what_needs_the_person() {
    let world = World::new();
    let old = world.new_job("Old", "FINISHED", 90.0); // nothing happened since, but it still waits
    let ids = base::add(&world.store, &old, &["x", "y", "z"], &[]).unwrap();
    put(
        &world.db,
        &ids["x"],
        "NEEDS_HELP",
        "after 3 attempts: tests fail\nlong output",
        30.0,
    );
    put(
        &world.db,
        &ids["y"],
        "NEEDS_APPROVAL",
        "a high risk needs you",
        31.0,
    );
    put(&world.db, &ids["z"], "COMPLETED", "", 32.0);
    let old_events = at() - 80.0 * 3600.0;
    world
        .db
        .execute(
            "UPDATE events SET at = ? WHERE job_id = ?",
            &[&old_events, &old.id],
        )
        .unwrap();
    pull(&world.db, &old, "person", Some(7), "it conflicts with main");
    let early = world.new_job("Early", "ACTIVE", 10.0);
    pull(
        &world.db,
        &early,
        "person",
        None,
        "no senior agent may decide",
    );
    world.db.set_flag("paused", Some("1")).unwrap();
    let provider_name = "codex";
    let paused = 1i64;
    let down_until = 0.0f64;
    let detail = "used tools: shell";
    let updated_at = at();
    world
        .db
        .insert(
            "providers",
            &[
                ("name", &provider_name),
                ("paused", &paused),
                ("down_until", &down_until),
                ("detail", &detail),
                ("updated_at", &updated_at),
            ],
        )
        .unwrap();
    let report = world.see();
    assert_eq!(
        report.needs,
        vec![
            Need {
                what: "the office is paused".to_string(),
                how: "ai-council resume".to_string(),
            },
            Need {
                what: "“y”: a high risk needs you".to_string(),
                how: format!("ai-council approve {}", ids["y"]),
            },
            Need {
                what: "“x”: after 3 attempts: tests fail".to_string(),
                how: format!("ai-council retry {}", ids["x"]),
            },
            Need {
                what: "pull request 7: it conflicts with main".to_string(),
                how: "https://github.com/lea/shop/pull/7".to_string(),
            },
            Need {
                what: "the pull request of “Early”: no senior agent may decide".to_string(),
                how: format!("ai-council deliver {}", early.id),
            },
            Need {
                what: "codex is paused: used tools: shell".to_string(),
                how: "ai-council resume codex".to_string(),
            },
        ]
    );
    let objectives: Vec<&str> = report
        .jobs
        .iter()
        .map(|part| part.metrics.objective.as_str())
        .collect();
    assert_eq!(objectives, vec!["Early"]);
    world.db.set_flag("kill", Some("1")).unwrap();
    assert_eq!(
        world.see().needs[0],
        Need {
            what: "the office is stopped".to_string(),
            how: "ai-council resume".to_string(),
        }
    );
}

#[test]
fn test_providers_and_what_was_used() {
    let world = World::new();
    let rows = [
        ("codex", 0i64, at() + 3600.0, "usage limit reached"),
        ("claude", 0, at() + 30.0 * 3600.0, ""),
        ("fhnw", 0, at() - 1.0, "down"),
        ("gone", 1, 0.0, ""),
    ];
    for (name, paused, until, detail) in rows {
        let updated_at = at();
        world
            .db
            .insert(
                "providers",
                &[
                    ("name", &name),
                    ("paused", &paused),
                    ("down_until", &until),
                    ("detail", &detail),
                    ("updated_at", &updated_at),
                ],
            )
            .unwrap();
    }
    let later = local_time(at() + 30.0 * 3600.0, "%a %H:%M");
    let job = world.new_job("Codes", "ACTIVE", 20.0);
    let ids = base::add(&world.store, &job, &["a"], &[]).unwrap();
    let task = &ids["a"];
    for (number, hours) in [(1i64, 13.0f64), (2, 5.0), (3, 4.0)] {
        let id = format!("a{number}");
        let agent_id = "ada";
        let provider = "fhnw";
        let started_at = at() - hours * 3600.0;
        let requests = 2i64;
        let input_tokens = 100i64;
        let output_tokens = 10i64;
        world
            .db
            .insert(
                "attempts",
                &[
                    ("id", &id),
                    ("task_id", &task),
                    ("number", &number),
                    ("agent_id", &agent_id),
                    ("provider", &provider),
                    ("started_at", &started_at),
                    ("requests", &requests),
                    ("input_tokens", &input_tokens),
                    ("output_tokens", &output_tokens),
                ],
            )
            .unwrap();
    }
    let report = world.see();
    assert_eq!(
        report.providers,
        vec![
            Line {
                title: "claude".to_string(),
                note: format!("not available until {later}"),
            },
            Line {
                title: "codex".to_string(),
                note: "not available until 09:00: usage limit reached".to_string(),
            },
            Line {
                title: "gone".to_string(),
                note: "paused".to_string(),
            },
        ]
    );
    let expected: OrderedMap<Use> = [(
        "fhnw".to_string(),
        Use {
            turns: 2,
            requests: 4,
            input_tokens: 200,
            output_tokens: 20,
        },
    )]
    .into_iter()
    .collect();
    assert_eq!(report.used, expected);
}

#[test]
fn test_how_it_looks() {
    let world = World::new();
    let job = world.new_job("Add discount codes to the shop", "FINISHED", 9.5);
    let ids = base::add(
        &world.store,
        &job,
        &[],
        &[
            ("a", json!({"title": "Add the model"})),
            ("t", json!({"title": "Test the checkout"})),
            ("d", json!({"title": "Describe the codes"})),
        ],
    )
    .unwrap();
    put(&world.db, &ids["a"], "COMPLETED", "", 9.0);
    put_as(&world.db, &ids["t"], "COMPLETED", "", 8.0, "grace", 0.0);
    put(
        &world.db,
        &ids["d"],
        "FAILED",
        "after 3 attempts: no answer",
        7.0,
    );
    event(&world.db, "job.state", &job, 7.0, json!({"state": "FINISHED"}));
    let created_at = at() - 9.0 * 3600.0;
    let author = "claude";
    let title = "Codes are case-insensitive";
    let body = "People type them.";
    let data_policy = "unset";
    let no_task: Option<String> = None;
    let no_supersedes: Option<String> = None;
    world
        .db
        .insert(
            "decisions",
            &[
                ("id", &"d"),
                ("job_id", &job.id),
                ("task_id", &no_task),
                ("author", &author),
                ("title", &title),
                ("body", &body),
                ("data_policy", &data_policy),
                ("supersedes", &no_supersedes),
                ("created_at", &created_at),
            ],
        )
        .unwrap();
    let provider = "codex";
    let paused = 0i64;
    let down_until = at() + 3600.0;
    let detail = "usage limit reached";
    let updated_at = at();
    world
        .db
        .insert(
            "providers",
            &[
                ("name", &provider),
                ("paused", &paused),
                ("down_until", &down_until),
                ("detail", &detail),
                ("updated_at", &updated_at),
            ],
        )
        .unwrap();
    let attempt_id = "t";
    let number = 1i64;
    let agent_id = "ada";
    let attempt_provider = "fhnw";
    let started_at = at() - 9.0 * 3600.0;
    let requests = 48i64;
    let input_tokens = 1_234_567i64;
    let output_tokens = 45_600i64;
    world
        .db
        .insert(
            "attempts",
            &[
                ("id", &attempt_id),
                ("task_id", &ids["a"]),
                ("number", &number),
                ("agent_id", &agent_id),
                ("provider", &attempt_provider),
                ("started_at", &started_at),
                ("requests", &requests),
                ("input_tokens", &input_tokens),
                ("output_tokens", &output_tokens),
            ],
        )
        .unwrap();
    let job_id = &job.id;
    let expected = format!(
        r#"# AI-Council, Mon 20:00 to Tue 08:00

## Needs you

- “Add discount codes to the shop” is ready: `ai-council deliver {job_id}`

## Add discount codes to the shop

{job_id}, ready to be delivered, 2 of 3 changes completed in 2 h 30 min

Completed:
- Add the model (ada)
- Test the checkout (grace)

Failed:
- Describe the codes: after 3 attempts: no answer

Decisions:
- Codes are case-insensitive: People type them.

## Providers

- codex: not available until 09:00: usage limit reached

## Used

- fhnw: 1 turn, 48 requests, 1,234,567 tokens in, 45,600 out
"#
    );
    assert_eq!(markdown(&world.see()), expected);
}

#[test]
fn test_what_was_decided_without_the_person() {
    let world = World::new();
    let job = world.new_job("Codes", "ACTIVE", 2.0);
    let ids = base::add(
        &world.store,
        &job,
        &[],
        &[
            ("a", json!({"title": "Add the model"})),
            ("b", json!({"title": "Test it"})),
        ],
    )
    .unwrap();
    for (hours, kind, id_, text) in [
        (30.0, "task.rescued", "a", "old"),
        (1.0, "task.remarks", "b", "merged although x"),
        (0.5, "task.remarks", "b", "merged although x"),
        (2.0, "task.rescued", "a", "vera wrote it\nmore"),
    ] {
        event(&world.db, kind, &job, hours, json!({"text": text}));
        world
            .db
            .execute(
                "UPDATE events SET task_id = ? WHERE seq = (SELECT max(seq) FROM events)",
                &[&ids[id_]],
            )
            .unwrap();
    }
    put(
        &world.db,
        &ids["a"],
        "NEEDS_HELP",
        "after 3 attempts: no",
        1.0,
    );
    put(
        &world.db,
        &ids["b"],
        "NEEDS_HELP",
        "after 3 attempts: never",
        1.0,
    );
    let contract: TaskContract = ai_council::models::parse(json!({
        "objective": "Take over",
        "kind": "rescue",
        "role": "senior_engineer"
    }))
    .unwrap();
    world
        .store
        .internal(&ids["a"], &contract, "r", None)
        .unwrap();
    let report = world.see();
    assert_eq!(
        report.jobs[0].alone,
        vec![
            Line {
                title: "Add the model".to_string(),
                note: "vera wrote it".to_string(),
            },
            Line {
                title: "Test it".to_string(),
                note: "merged although x".to_string(),
            },
        ]
    );
    let whats: Vec<&str> = report
        .needs
        .iter()
        .map(|need| need.what.as_str())
        .collect();
    assert_eq!(whats, vec!["“Test it”: after 3 attempts: never"]);
    assert!(
        markdown(&report)
            .contains("\n\nWithout you:\n- Add the model: vera wrote it\n- Test it: merged although x\n")
    );
}

#[test]
fn test_a_quiet_night() {
    let world = World::new();
    assert_eq!(
        markdown(&world.see()),
        "# AI-Council, Mon 20:00 to Tue 08:00\n\n## Needs you\n\nNothing.\n"
    );
}

#[test]
fn test_parts_that_are_seldom_there() {
    let world = World::new();
    let job = world.new_job("Only look", "ACTIVE", 0.75);
    let ids = base::add(
        &world.store,
        &job,
        &[],
        &[("look", json!({"kind": "research", "role": "junior_explorer"}))],
    )
    .unwrap();
    put(&world.db, &ids["look"], "WAITING_QUOTA", "codex: limit", 1.0);
    pull(&world.db, &job, "person", Some(7), "somebody else pushed");
    assert_eq!(world.see().jobs[0].metrics.state, JobState::Active);
    let text = markdown(&world.see());
    assert!(text.contains(
        "- pull request 7: somebody else pushed: https://github.com/lea/shop/pull/7\n"
    ));
    assert!(text.contains(&format!(
        "\n{}, pull request 7 needs you, for 45 min so far\n\nParked:\n- look: codex: limit\n",
        job.id
    )));
}
