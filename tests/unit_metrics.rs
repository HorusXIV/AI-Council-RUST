mod common;

use std::cell::Cell;
use std::os::raw::{c_int, c_uint, c_void};
use std::rc::Rc;

use ai_council::config::{OrderedMap, Settings};
use ai_council::db::{Database, EventAt};
use ai_council::metrics::{JobMetrics, MetricsError, Use, job_metrics, total};
use ai_council::models::{DataPolicy, Job, JobState, ValidationReport, parse};
use common::base;
use serde_json::json;
use tempfile::TempDir;

const T: f64 = 1_798_540_000.0;

struct World {
    _db_dir: TempDir,
    db: Rc<Database>,
    _config_dir: TempDir,
    settings: Settings,
    job: Job,
    ids: OrderedMap<String>,
}

fn world() -> World {
    let (db_dir, db) = base::db();
    let (config_dir, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    db.execute(
        "UPDATE jobs SET created_at = ? WHERE id = ?",
        &[&T, &job.id],
    )
    .unwrap();
    let ids = base::add(
        &store,
        &job,
        &[],
        &[
            ("a", json!({})),
            ("b", json!({"kind": "test"})),
            ("r", json!({"kind": "review", "role": "junior_reviewer"})),
        ],
    )
    .unwrap();
    World {
        _db_dir: db_dir,
        db,
        _config_dir: config_dir,
        settings,
        job,
        ids,
    }
}

fn measure(world: &World, job_id: &str, at: f64) -> JobMetrics {
    job_metrics(&world.db, &world.settings, job_id, at).expect("job metrics")
}

fn attempt(
    db: &Database,
    task: &str,
    number: i64,
    provider: &str,
    requests: i64,
    tokens: i64,
    outcome: Option<&str>,
) {
    let id = format!("{task}-{number}");
    let outcome: Option<&str> = outcome;
    db.insert(
        "attempts",
        &[
            ("id", &id),
            ("task_id", &task),
            ("number", &number),
            ("agent_id", &"ada"),
            ("provider", &provider),
            ("started_at", &T),
            ("outcome", &outcome),
            ("requests", &requests),
            ("input_tokens", &tokens),
            ("output_tokens", &10i64),
        ],
    )
    .unwrap();
}

fn check(db: &Database, task: &str, number: i64, passed: bool) {
    let report = parse::<ValidationReport>(json!({"passed": passed})).expect("validation report");
    let report = serde_json::to_string(&report).expect("serialize report");
    let id = format!("v-{task}-{number}");
    let attempt_id = format!("{task}-{number}");
    let passed = i64::from(passed);
    let created_at = T + number as f64;
    db.insert(
        "validations",
        &[
            ("id", &id),
            ("task_id", &task),
            ("attempt_id", &attempt_id),
            ("passed", &passed),
            ("fingerprint", &"f"),
            ("report", &report),
            ("created_at", &created_at),
        ],
    )
    .unwrap();
}

fn finish(db: &Database, task: &str, state: &str, reason: &str) {
    db.execute(
        "UPDATE tasks SET state = ?, reason = ? WHERE id = ?",
        &[&state, &reason, &task],
    )
    .unwrap();
}

fn moved(db: &Database, job: &Job, task: &str, new: &str) {
    db.event(
        "task.state",
        EventAt {
            job: Some(job.id.clone()),
            task: Some(task.to_string()),
            agent: None,
        },
        json!({"old": "RUNNING", "new": new, "reason": ""}),
    )
    .unwrap();
}

#[test]
fn test_a_job_that_has_just_begun() {
    let world = world();
    let m = measure(&world, &world.job.id, T + 5.0);
    assert_eq!(
        (m.objective.as_str(), m.state, m.seconds),
        ("o", JobState::Active, 5.0)
    );
    assert_eq!(
        (m.changes, m.completed, m.checked, m.passed_first, m.repairs),
        (2, 0, 0, 0, 0)
    );
    assert_eq!(
        (
            m.advice,
            m.asked_person,
            m.messages,
            m.reviews,
            m.changes_asked,
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(m.used.is_empty());
    assert_eq!(m.premium_turns, 0);
    assert_eq!(m.first_pass(), None);
}

#[test]
fn test_changes_and_their_checks() {
    let world = world();
    check(&world.db, &world.ids["a"], 2, true); // stored in another order than made
    check(&world.db, &world.ids["a"], 1, false);
    check(&world.db, &world.ids["b"], 1, true);
    check(&world.db, &world.ids["b"], 2, false);
    check(&world.db, &world.ids["b"], 3, true);
    check(&world.db, &world.ids["r"], 1, true); // not a change
    finish(&world.db, &world.ids["a"], "COMPLETED", "");
    let m = measure(&world, &world.job.id, T + 1000.0);
    assert_eq!(
        (m.changes, m.completed, m.checked, m.passed_first, m.repairs),
        (2, 1, 2, 1, 3)
    );
    assert_eq!(m.first_pass(), Some(0.5));
}

#[test]
fn test_reviews() {
    let world = world();
    let store = base::store(&world.db);
    let more = base::add(
        &store,
        &world.job,
        &[],
        &[
            ("x", json!({"kind": "review", "role": "junior_reviewer"})),
            ("y", json!({"kind": "review", "role": "junior_reviewer"})),
        ],
    )
    .unwrap();
    finish(
        &world.db,
        &world.ids["r"],
        "COMPLETED",
        r#"{"verdict": "approve", "findings": []}"#,
    );
    finish(
        &world.db,
        &more["x"],
        "COMPLETED",
        r#"{"verdict": "changes", "findings": []}"#,
    );
    finish(&world.db, &more["y"], "COMPLETED", "unreadable");
    let m = measure(&world, &world.job.id, T + 1000.0);
    assert_eq!((m.reviews, m.changes_asked), (3, 1));
    finish(
        &world.db,
        &more["x"],
        "FAILED",
        r#"{"verdict": "changes", "findings": []}"#,
    );
    let m = measure(&world, &world.job.id, T + 1000.0);
    assert_eq!((m.reviews, m.changes_asked), (2, 0));
}

#[test]
fn test_use_by_provider() {
    let world = world();
    attempt(&world.db, &world.ids["a"], 1, "fhnw", 2, 100, Some("ok"));
    attempt(&world.db, &world.ids["a"], 2, "fhnw", 2, 100, None); // still running
    attempt(&world.db, &world.ids["r"], 1, "codex", 1, 5000, Some("ok"));
    attempt(&world.db, &world.ids["b"], 1, "gone", 0, 0, Some("error"));
    let m = measure(&world, &world.job.id, T + 1000.0);
    let expected: OrderedMap<Use> = [
        (
            "fhnw".to_string(),
            Use {
                turns: 2,
                requests: 4,
                input_tokens: 200,
                output_tokens: 20,
            },
        ),
        (
            "codex".to_string(),
            Use {
                turns: 1,
                requests: 1,
                input_tokens: 5000,
                output_tokens: 10,
            },
        ),
        (
            "gone".to_string(),
            Use {
                turns: 1,
                requests: 0,
                input_tokens: 0,
                output_tokens: 10,
            },
        ),
    ]
    .into_iter()
    .collect();
    assert_eq!(m.used, expected);
    assert_eq!(m.premium_turns, 1);
    assert_eq!(
        total(&[m.clone(), m]),
        Use {
            turns: 8,
            requests: 10,
            input_tokens: 10400,
            output_tokens: 80,
        }
    );
    assert_eq!(total(&[]), Use::default());
}

#[test]
fn test_help_from_seniors_persons_and_colleagues() {
    let world = world();
    world
        .db
        .event(
            "task.advice",
            EventAt {
                job: Some(world.job.id.clone()),
                task: Some(world.ids["a"].clone()),
                agent: Some("claude".to_string()),
            },
            json!({}),
        )
        .unwrap();
    for new in [
        "NEEDS_HELP",
        "READY",
        "NEEDS_APPROVAL",
        "NEEDS_HELP",
        "COMPLETED",
    ] {
        moved(&world.db, &world.job, &world.ids["a"], new);
    }
    for (n, (sender, recipient)) in [
        ("ada", "ben"),
        ("ben", "ada"),
        ("ada", "human"),
        ("human", "ada"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("m{n}");
        let created_at = T;
        let urgent = 0i64;
        world
            .db
            .insert(
                "messages",
                &[
                    ("id", &id),
                    ("job_id", &world.job.id),
                    ("task_id", &world.ids["a"]),
                    ("thread_id", &"m0"),
                    ("sender", &sender),
                    ("recipient", &recipient),
                    ("type", &"QUESTION"),
                    ("body", &"?"),
                    ("evidence", &"assumed"),
                    ("refs", &"[]"),
                    ("urgent", &urgent),
                    ("data_policy", &"unset"),
                    ("created_at", &created_at),
                ],
            )
            .unwrap();
    }
    let m = measure(&world, &world.job.id, T + 1000.0);
    assert_eq!((m.advice, m.asked_person, m.messages), (1, 3, 2));
}

#[test]
fn test_a_job_that_has_ended_takes_no_longer() {
    for state in ["FINISHED", "CANCELLED"] {
        let world = world();
        for (new, at) in [(state, 100.0), ("ACTIVE", 200.0), (state, 300.0)] {
            world
                .db
                .event(
                    "job.state",
                    EventAt {
                        job: Some(world.job.id.clone()),
                        task: None,
                        agent: None,
                    },
                    json!({"state": new}),
                )
                .unwrap();
            world
                .db
                .execute(
                    "UPDATE events SET at = ? WHERE seq = (SELECT max(seq) FROM events)",
                    &[&(T + at)],
                )
                .unwrap();
            world
                .db
                .execute(
                    "UPDATE jobs SET state = ? WHERE id = ?",
                    &[&new, &world.job.id],
                )
                .unwrap();
            let expected = if new == "ACTIVE" { 1000.0 } else { at };
            assert_eq!(measure(&world, &world.job.id, T + 1000.0).seconds, expected);
        }
    }
}

#[test]
fn test_other_jobs_do_not_count() {
    let world = world();
    let before = measure(&world, &world.job.id, T + 1000.0);
    let store = base::store(&world.db);
    let other = base::make_job(&store, DataPolicy::ExternalAllowed, true, "/src/repo");
    let tasks = base::add(&store, &other, &["z"], &[]).unwrap();
    let task = &tasks["z"];
    attempt(&world.db, task, 1, "fhnw", 2, 100, Some("ok"));
    check(&world.db, task, 1, true);
    moved(&world.db, &other, task, "NEEDS_HELP");
    world
        .db
        .event(
            "task.advice",
            EventAt {
                job: Some(other.id.clone()),
                task: Some(task.clone()),
                agent: Some("claude".to_string()),
            },
            json!({}),
        )
        .unwrap();
    assert_eq!(measure(&world, &world.job.id, T + 1000.0), before);
    let mut missing = other.clone();
    missing.id = "j-none".to_string();
    match job_metrics(&world.db, &world.settings, &missing.id, T + 1000.0) {
        Err(MetricsError::NotFound(message)) => assert_eq!(message, "no such job: j-none"),
        other => panic!("expected a missing job, got {other:?}"),
    }
}

thread_local! {
    static TRACED: Cell<i64> = const { Cell::new(0) };
}

unsafe extern "C" fn count_statement(
    _mask: c_uint,
    _context: *mut c_void,
    _statement: *mut c_void,
    _sql: *mut c_void,
) -> c_int {
    TRACED.with(|count| count.set(count.get() + 1));
    0
}

#[test]
fn test_a_large_job_needs_only_a_few_queries() {
    let world = world();
    let store = base::store(&world.db);
    let names: Vec<String> = (0..40).map(|n| format!("t{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let tasks = base::add(&store, &world.job, &names, &[]).unwrap();
    for task in tasks.values() {
        attempt(&world.db, task, 1, "fhnw", 2, 100, Some("ok"));
        check(&world.db, task, 1, true);
    }
    TRACED.with(|count| count.set(0));
    unsafe {
        let handle = world.db.conn().handle();
        rusqlite::ffi::sqlite3_trace_v2(
            handle,
            rusqlite::ffi::SQLITE_TRACE_STMT as c_uint,
            Some(count_statement),
            std::ptr::null_mut(),
        );
    }
    let m = measure(&world, &world.job.id, T + 1000.0);
    unsafe {
        let handle = world.db.conn().handle();
        rusqlite::ffi::sqlite3_trace_v2(handle, 0, None, std::ptr::null_mut());
    }
    let asked = TRACED.with(|count| count.get());
    assert_eq!(m.checked, 40);
    assert!(asked <= 15, "a job asked {asked} queries");
}
