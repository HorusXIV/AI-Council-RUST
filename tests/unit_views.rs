mod common;

use std::rc::Rc;

use ai_council::cli::views::{self, RenderOptions, ViewError};
use ai_council::config::{OrderedMap, Settings};
use ai_council::db::Database;
use ai_council::models::{
    parse, CommandResult, DataPolicy, Job, Outcome, TaskContract, TaskState as S, Usage,
    ValidationReport,
};
use ai_council::orchestrator::providers::Providers;
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use common::base;
use rusqlite::ToSql;
use serde_json::{json, Value};

fn add(
    store: &TaskStore,
    job: &Job,
    names: &[&str],
    specs: &[(&str, Value)],
) -> OrderedMap<String> {
    base::add(store, job, names, specs).expect("add tasks")
}

fn contract(value: Value) -> TaskContract {
    parse(value).expect("valid contract")
}

fn normalize(text: String) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shown_status(db: &Rc<Database>, settings: &Settings, job_id: Option<&str>) -> String {
    normalize(
        views::status_with(
            db,
            settings,
            job_id,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_tasks(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    everything: Option<bool>,
) -> String {
    normalize(
        views::tasks_with(
            db,
            settings,
            job_id,
            everything,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_task(db: &Rc<Database>, settings: &Settings, task_id: &str) -> String {
    normalize(
        views::task_with(
            db,
            settings,
            task_id,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_agents(db: &Rc<Database>, settings: &Settings) -> String {
    normalize(
        views::agents_with(
            db,
            settings,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_messages(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    limit: Option<i64>,
) -> String {
    normalize(
        views::messages_with(
            db,
            settings,
            job_id,
            limit,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_decisions(db: &Rc<Database>, settings: &Settings, job_id: Option<&str>) -> String {
    normalize(
        views::decisions_with(
            db,
            settings,
            job_id,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn shown_quota(db: &Rc<Database>, settings: &Settings) -> String {
    normalize(
        views::quota_with(
            db,
            settings,
            &RenderOptions {
                width: 400,
                colors: false,
            },
        )
        .unwrap(),
    )
}

fn put(
    db: &Rc<Database>,
    job: &Job,
    task: &str,
    id: &str,
    body: &str,
    at: f64,
    read_at: Option<f64>,
) {
    let job_id = job.id.as_str();
    let thread_id = "x";
    let sender = "ada";
    let recipient = "ben";
    let kind = "question";
    let evidence = "inferred";
    let refs = "[]";
    let urgent = 0i64;
    let policy = "local_only";
    let values: Vec<(&str, &dyn ToSql)> = vec![
        ("id", &id),
        ("job_id", &job_id),
        ("task_id", &task),
        ("thread_id", &thread_id),
        ("sender", &sender),
        ("recipient", &recipient),
        ("type", &kind),
        ("body", &body),
        ("evidence", &evidence),
        ("refs", &refs),
        ("urgent", &urgent),
        ("data_policy", &policy),
        ("created_at", &at),
        ("read_at", &read_at),
    ];
    db.insert("messages", &values).unwrap();
}

#[test]
fn test_ago() {
    for (seconds, text) in [
        (5, "just now"),
        (59, "just now"),
        (60, "1 min ago"),
        (3599, "59 min ago"),
        (3600, "1 h ago"),
        (47 * 3600, "47 h ago"),
        (48 * 3600, "2 d ago"),
        (-300, "in 5 min"),
        (-7200, "in 2 h"),
        (-30, "in 0 min"),
    ] {
        assert_eq!(
            views::ago(1_000_000.0 - seconds as f64, 1_000_000.0),
            text
        );
    }
}

#[test]
fn test_everything_works_on_an_empty_database() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    assert!(shown_status(&db, &settings, None)
        .to_lowercase()
        .contains("no jobs"));
    assert!(!shown_tasks(&db, &settings, None, None).is_empty());
    assert!(!shown_messages(&db, &settings, None, None).is_empty());
    assert!(!shown_decisions(&db, &settings, None).is_empty());
    assert!(!shown_agents(&db, &settings).is_empty());
    assert!(!shown_quota(&db, &settings).is_empty());
}

#[test]
fn test_status_counts_and_shows_what_needs_a_person() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a", "b", "c"], &[]);
    let reason = format!("because [red]this[/red] and {}end", "more ".repeat(50));
    store
        .transition(&ids["a"], S::NeedsHelp, &reason, TaskFields::default())
        .unwrap();
    let other = base::make_job(&store, DataPolicy::ExternalAllowed, true, "/src/repo");
    add(&store, &other, &["z"], &[]);
    let text = shown_status(&db, &settings, None);
    assert!(text.contains(&job.id));
    assert!(text.contains(&other.id));
    assert!(text.contains("2 READY"));
    assert!(text.contains("1 NEEDS_HELP"));
    assert!(text.contains(&ids["a"]));
    assert!(text.contains("because [red]this[/red] and more"));
    assert!(text.contains("more end"));
    assert!(!shown_status(&db, &settings, Some(&job.id)).contains(&other.id));
    db.set_flag("kill", Some("1")).unwrap();
    assert!(shown_status(&db, &settings, None)
        .to_lowercase()
        .contains("stopped"));
    db.set_flag("kill", None).unwrap();
    db.set_flag("paused", Some("1")).unwrap();
    assert!(shown_status(&db, &settings, None)
        .to_lowercase()
        .contains("paused"));
}

#[test]
fn test_a_task_that_a_senior_helps_does_not_need_the_person() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a", "b"], &[]);
    for id in ids.values() {
        store
            .transition(id, S::NeedsHelp, &format!("stuck with {id}"), TaskFields::default())
            .unwrap();
    }
    let contract = contract(json!({
        "objective": "Take over: a",
        "kind": "rescue",
        "role": "senior_engineer"
    }));
    store.internal(&ids["a"], &contract, "r", None).unwrap();
    let text = shown_status(&db, &settings, None);
    assert!(text.contains(&format!("stuck with {}", ids["b"])));
    assert!(!text.contains(&format!("stuck with {}", ids["a"])));
}

#[test]
fn test_tasks_are_a_tree() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["first", "second"], &[]);
    let child = store
        .delegate(
            &ids["first"],
            &contract(json!({"objective": "part of first"})),
            "k",
            "ada",
            None,
        )
        .unwrap();
    let review = store
        .internal(
            &ids["first"],
            &contract(json!({"objective": "look", "kind": "review"})),
            "r",
            None,
        )
        .unwrap();
    store
        .transition(&ids["second"], S::Cancelled, "", TaskFields::default())
        .unwrap();
    let text = shown_tasks(&db, &settings, Some(&job.id), None);
    assert!(text.find(&ids["first"]).unwrap() < text.find(&child.id).unwrap());
    assert!(!text.contains(&review.id));
    assert!(!text.contains(&ids["second"]));
    assert!(text.contains("0/3"));
    let full = shown_tasks(&db, &settings, Some(&job.id), Some(true));
    assert!(
        full.find(&ids["first"]).unwrap()
            < full.find(&child.id).unwrap()
            && full.find(&child.id).unwrap() < full.find(&ids["second"]).unwrap()
    );
    assert!(full.contains(&review.id));
}

#[test]
fn test_one_task_in_detail() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(
        &store,
        &job,
        &["a"],
        &[(
            "b",
            json!({
                "deps": ["a"],
                "permitted_paths": ["src/**"],
                "acceptance_criteria": ["is fast"]
            }),
        )],
    );
    let attempt = store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .expect("attempt");
    store
        .end_attempt(
            &attempt,
            Outcome::Timeout,
            Some(Usage {
                requests: 2,
                input_tokens: 1200,
                output_tokens: 34,
            }),
            "too slow",
        )
        .unwrap();
    let failed = CommandResult {
        run: "pytest".to_string(),
        exit_code: 1,
        passed: false,
        seconds: 1.0,
        output_tail: "1 failed".to_string(),
    };
    let report = ValidationReport {
        passed: false,
        commit: None,
        violations: Vec::new(),
        commands: vec![failed],
        changed_paths: Vec::new(),
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    store
        .record_validation(&ids["a"], &attempt, &report)
        .unwrap();
    let text = shown_task(&db, &settings, &ids["a"]);
    let artifact = format!("{}/{}", job.id, ids["a"]);
    for part in [
        "ada",
        "timeout",
        "too slow",
        "`pytest` failed",
        "1 failed",
        artifact.as_str(),
    ] {
        assert!(text.contains(part), "missing {part:?} in {text}");
    }
    let digits: String = text
        .chars()
        .filter(|ch| *ch != '\'' && *ch != ',' && *ch != '’')
        .collect();
    assert!(digits.contains("1234"));
    let text = shown_task(&db, &settings, &ids["b"]);
    for part in [
        ids["a"].as_str(),
        "RUNNING",
        "src/**",
        "is fast",
        "WAITING_DEPENDENCY",
    ] {
        assert!(text.contains(part), "missing {part:?} in {text}");
    }
    let missing = views::task_with(
        &db,
        &settings,
        "t-none",
        &RenderOptions::default(),
    );
    assert!(matches!(missing, Err(ViewError::NotFound(_))));
}

#[test]
fn test_agents() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a"], &[]);
    store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap();
    let t = ids["a"].as_str();
    put(&db, &job, t, "m-1", "hello", ai_council::models::now(), None);
    put(
        &db,
        &job,
        t,
        "m-2",
        "hello",
        ai_council::models::now(),
        Some(1.0),
    );
    let rows = shown_agents(&db, &settings);
    assert!(rows.contains(t));
    assert!(rows.contains("junior_developer") || rows.contains("junior developer"));
    assert!(rows.contains("core"));
    assert_eq!(rows.matches("free").count(), 6);
}

#[test]
fn test_messages_are_shown_literally_and_in_order() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let other_job = base::make_job(&store, DataPolicy::ExternalAllowed, true, "/src/repo");
    let ids = add(&store, &job, &["a"], &[]);
    let z = add(&store, &other_job, &["z"], &[]);
    let t = ids["a"].as_str();
    let now = ai_council::models::now();
    for i in 0..5 {
        put(
            &db,
            &job,
            t,
            &format!("m-{i}"),
            &format!("body{i} [bold]x[/bold] [/]"),
            now - 100.0 + i as f64,
            None,
        );
    }
    put(
        &db,
        &other_job,
        &z["z"],
        "m-z",
        "other job",
        now,
        None,
    );
    let text = shown_messages(&db, &settings, Some(&job.id), Some(2));
    assert!(!text.contains("body2"));
    assert!(text.find("body3 [bold]x[/bold] [/]").unwrap() < text.find("body4").unwrap());
    assert!(text.contains("ada"));
    assert!(text.contains("ben"));
    assert!(!text.contains("other job"));
}

#[test]
fn test_decisions_mark_what_is_superseded() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let now = ai_council::models::now();
    for (id, supersedes) in [("d-1", None), ("d-2", Some("d-1"))] {
        let job_id = job.id.as_str();
        let author = "ada";
        let title = format!("title [{id}]");
        let body = "why";
        let policy = "local_only";
        let values: Vec<(&str, &dyn ToSql)> = vec![
            ("id", &id),
            ("job_id", &job_id),
            ("author", &author),
            ("title", &title),
            ("body", &body),
            ("supersedes", &supersedes),
            ("data_policy", &policy),
            ("created_at", &now),
        ];
        db.insert("decisions", &values).unwrap();
    }
    let text = shown_decisions(&db, &settings, Some(&job.id));
    assert!(text.find("title [d-1]").unwrap() < text.find("title [d-2]").unwrap());
    assert_eq!(text.matches("superseded").count(), 1);
}

#[test]
fn test_quota_never_guesses() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a", "b"], &[]);
    let old = store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .unwrap();
    store
        .end_attempt(
            &old,
            Outcome::Ok,
            Some(Usage {
                requests: 1,
                input_tokens: 70000,
                output_tokens: 7,
            }),
            "",
        )
        .unwrap();
    db.conn()
        .execute("UPDATE attempts SET started_at = 5, ended_at = 6", [])
        .unwrap();
    let new = store
        .claim(&ids["b"], "ben", "fhnw", "me", 60.0)
        .unwrap()
        .unwrap();
    store
        .end_attempt(
            &new,
            Outcome::Ok,
            Some(Usage {
                requests: 2,
                input_tokens: 500,
                output_tokens: 50,
            }),
            "",
        )
        .unwrap();
    let p = Providers::new(db.clone());
    p.failed(
        "claude",
        Outcome::Quota,
        "weekly limit",
        Some(ai_council::models::now() + 7300.0),
    )
    .unwrap();
    p.failed("codex", Outcome::Quota, "some limit", None).unwrap();
    let raw = shown_quota(&db, &settings);
    let text: String = raw
        .chars()
        .filter(|ch| *ch != '\'' && *ch != ',' && *ch != '’')
        .collect();
    assert!(text.contains("70557"));
    let without_total = text.replace("70557", "");
    assert!(without_total.contains("550"));
    assert!(text.contains("weekly limit"));
    assert!(text.contains("in 2 h"));
    assert!(text.contains("known"));
    assert!(text.contains("guess"));
    assert!(text.matches("unknown").count() >= 3);
    assert!(!text.contains('%'));
    p.pause("fhnw", true, None).unwrap();
    assert!(shown_quota(&db, &settings).contains("paused"));
}

#[test]
fn test_nothing_is_cut_off_on_a_normal_terminal() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a"], &[("b", json!(["a"]))]);
    store
        .delegate(
            &ids["a"],
            &contract(json!({"objective": "A longer objective ".repeat(5)})),
            "k",
            "ada",
            None,
        )
        .unwrap();
    store
        .transition(
            &ids["a"],
            S::NeedsHelp,
            &"a-very-long-word-in-the-reason-".repeat(6),
            TaskFields::default(),
        )
        .unwrap();
    let long_body = format!("{}end", "long-body-without-any-blank-".repeat(9));
    put(
        &db,
        &job,
        &ids["a"],
        "m-long",
        &long_body,
        ai_council::models::now(),
        None,
    );
    Providers::new(db.clone())
        .failed(
            "fhnw",
            Outcome::Unavailable,
            &"HTTP 503 from the model service ".repeat(3),
            None,
        )
        .unwrap();
    let options = RenderOptions {
        width: 100,
        colors: false,
    };
    let outputs = vec![
        ("status", views::status_with(&db, &settings, None, &options).unwrap()),
        ("tasks", views::tasks_with(&db, &settings, None, None, &options).unwrap()),
        ("task", views::task_with(&db, &settings, &ids["a"], &options).unwrap()),
        ("agents", views::agents_with(&db, &settings, &options).unwrap()),
        ("messages", views::messages_with(&db, &settings, None, None, &options).unwrap()),
        ("quota", views::quota_with(&db, &settings, &options).unwrap()),
    ];
    for (name, out) in outputs {
        assert!(!out.contains('…'), "{name}");
        assert!(
            out.split('\n').all(|line| line.chars().count() <= 100),
            "{name}: {:?}",
            out.split('\n').find(|line| line.chars().count() > 100)
        );
    }
}

#[test]
fn test_quota_sanitizes_allowance_names() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let provider = "fhnw";
    let name = "weekly\u{1b}[2J";
    let used = 0.25f64;
    let resets_at: Option<f64> = None;
    let updated_at = ai_council::models::now();
    db.insert(
        "allowances",
        &[
            ("provider", &provider),
            ("name", &name),
            ("used", &used),
            ("resets_at", &resets_at),
            ("updated_at", &updated_at),
        ],
    )
    .unwrap();
    let out = views::quota_with(
        &db,
        &settings,
        &RenderOptions {
            width: 400,
            colors: false,
        },
    )
    .unwrap();
    assert!(!out.contains('\x1b'), "{out:?}");
    assert!(out.contains("weekly [2J: 75% left"), "{out:?}");
}

#[test]
fn test_validation_summary_keeps_lines_and_indentation() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = add(&store, &job, &["a"], &[]);
    let attempt = store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .expect("attempt");
    let failed = CommandResult {
        run: "pytest".to_string(),
        exit_code: 1,
        passed: false,
        seconds: 1.0,
        output_tail: "FAILED x\n  File \"a.py\", line 3\n    boom".to_string(),
    };
    let report = ValidationReport {
        passed: false,
        commit: None,
        violations: Vec::new(),
        commands: vec![failed],
        changed_paths: Vec::new(),
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    store
        .record_validation(&ids["a"], &attempt, &report)
        .unwrap();
    let out = views::task_with(
        &db,
        &settings,
        &ids["a"],
        &RenderOptions {
            width: 400,
            colors: false,
        },
    )
    .unwrap();
    let lines: Vec<&str> = out.split('\n').collect();
    assert!(lines.contains(&"FAILED x"), "{out:?}");
    assert!(lines.contains(&"  File \"a.py\", line 3"), "{out:?}");
    assert!(lines.contains(&"    boom"), "{out:?}");
}
