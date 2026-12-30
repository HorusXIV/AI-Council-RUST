mod common;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::rc::Rc;

use ai_council::adapters::allowances::Allowances;
use ai_council::adapters::formats::Allowance;
use ai_council::config::Settings;
use ai_council::db::Database;
use ai_council::mailbox::mailbox::{Mailbox, SendOptions};
use ai_council::models::{
    parse, Message, MessageType, Outcome, PullState, TaskContract, TaskState as S, Usage,
    ValidationReport,
};
use ai_council::orchestrator::providers::Providers;
use ai_council::orchestrator::pull_requests::Pulls;
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use ai_council::remote::Origin;
use ai_council::security::policy::Reach;
use ai_council::web::{data, model};
use common::base;
use rusqlite::ToSql;
use serde_json::{json, Value};
use tempfile::TempDir;

const NOW: f64 = 1_798_540_050.0; // half a minute after the start of an interval

fn settings() -> (TempDir, Settings) {
    let (root, mut settings) = base::settings_fixture();
    settings.providers.get_mut("fhnw").unwrap().max_turns = None;
    settings.providers.get_mut("claude").unwrap().max_turns = Some(1);
    settings.providers.get_mut("codex").unwrap().max_turns = Some(1);
    (root, settings)
}

fn answer(
    db: &Rc<Database>,
    attempt: &str,
    at: f64,
    speed: Option<f64>,
    in_flight: i64,
    tokens: i64,
) {
    let provider = "fhnw";
    let attempt_id = attempt;
    let seconds = 2.0;
    let first_token = 1.0;
    let output_tokens = 10;
    let values: [(&str, &dyn ToSql); 9] = [
        ("at", &at),
        ("provider", &provider),
        ("attempt_id", &attempt_id),
        ("seconds", &seconds),
        ("first_token", &first_token),
        ("speed", &speed),
        ("in_flight", &in_flight),
        ("input_tokens", &tokens),
        ("output_tokens", &output_tokens),
    ];
    db.insert("answers", &values).unwrap();
}

fn answer_plain(db: &Rc<Database>, attempt: &str) {
    answer(db, attempt, NOW, Some(50.0), 1, 100);
}

fn gauge(db: &Rc<Database>, provider: &str) {
    let limit = 12;
    let in_flight = 3;
    let waiting = 1;
    let speed = Some(50.0);
    let normal_speed = Some(60.0);
    let updated_at = NOW;
    let values: [(&str, &dyn ToSql); 7] = [
        ("provider", &provider),
        ("updated_at", &updated_at),
        ("limit", &limit),
        ("in_flight", &in_flight),
        ("waiting", &waiting),
        ("speed", &speed),
        ("normal_speed", &normal_speed),
    ];
    db.insert("gauges", &values).unwrap();
}

fn see(db: &Rc<Database>, settings: &Settings, open: bool, at: f64) -> model::State {
    data::state(db, settings, open, at).unwrap()
}

fn claim(store: &TaskStore, task: &str, agent: &str) -> String {
    store
        .claim(task, agent, "fhnw", "me", 60.0)
        .unwrap()
        .expect("task can be claimed")
}

fn mailbox(db: &Rc<Database>, settings: &Settings) -> Mailbox {
    let providers: HashMap<String, String> = settings
        .agents
        .values()
        .map(|agent| (agent.id.clone(), agent.provider.clone()))
        .collect();
    Mailbox::new(
        Rc::clone(db),
        TaskStore::new(Rc::clone(db)),
        settings.staff(),
        move |agent_id| base::reach(&providers[agent_id]),
    )
}

fn send(
    boxed: &Mailbox,
    task: &str,
    sender: &str,
    recipient: &str,
    kind: MessageType,
    body: &str,
) -> Message {
    boxed
        .send(SendOptions {
            task_id: task.to_string(),
            sender: sender.to_string(),
            recipient: recipient.to_string(),
            r#type: kind,
            body: body.to_string(),
            ..SendOptions::default()
        })
        .unwrap()
}

#[test]
fn test_an_empty_office() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let s = see(&db, &settings, true, NOW);
    assert_eq!(s.now, NOW);
    assert_eq!(s.office.state, "open");
    assert!(s.jobs.is_empty());
    assert!(s.tasks.is_empty());
    assert!(s.messages.is_empty());
    assert!(s.events.is_empty());
    assert!(s.speed.is_empty());
    let workers: Vec<&str> = s.workers.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(
        workers,
        ["ada", "ben", "grace", "linus", "iris", "claude", "codex"]
    );
    let providers: Vec<(&str, &str, Option<i64>)> = s
        .providers
        .iter()
        .map(|p| (p.name.as_str(), p.state.as_str(), p.limit))
        .collect();
    assert_eq!(
        providers,
        [
            ("fhnw", "available", None),
            ("claude", "available", None),
            ("codex", "available", None),
        ]
    );
}

#[test]
fn test_office_states() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    assert_eq!(see(&db, &settings, false, NOW).office.state, "closed");
    db.set_flag("pressure", Some("CPU load is 9")).unwrap();
    assert_eq!(
        see(&db, &settings, true, NOW).office.pressure.as_deref(),
        Some("CPU load is 9")
    );
    assert_eq!(see(&db, &settings, false, NOW).office.pressure, None);
    db.set_flag("paused", Some("1")).unwrap();
    assert_eq!(
        (
            see(&db, &settings, true, NOW).office.state,
            see(&db, &settings, false, NOW).office.state,
        ),
        ("paused".to_string(), "closed".to_string())
    );
    db.set_flag("kill", Some("1")).unwrap();
    assert_eq!(
        (
            see(&db, &settings, true, NOW).office.state,
            see(&db, &settings, false, NOW).office.state,
        ),
        ("stopped".to_string(), "stopped".to_string())
    );
}

#[test]
fn test_jobs_and_the_tree_of_their_tasks() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let old = base::job(&store);
    let new = base::job(&store);
    let first = base::add(
        &store,
        &old,
        &[],
        &[("a", json!({"title": "old\nsecond line"}))],
    )
    .unwrap()["a"]
        .clone();
    let ids = base::add(
        &store,
        &new,
        &[],
        &[("a", json!([])), ("b", json!(["a"])), ("c", json!([]))],
    )
    .unwrap();
    claim(&store, &ids["a"], "ada");
    let child_contract: TaskContract = parse(json!({"objective": "child"})).unwrap();
    let child = store
        .delegate(&ids["a"], &child_contract, "c", "ada", None)
        .unwrap();
    let review_contract: TaskContract = parse(json!({
        "objective": "Review: a",
        "kind": "review",
        "role": "junior_reviewer",
    }))
    .unwrap();
    let review = store
        .internal(&ids["a"], &review_contract, "r", None)
        .unwrap();
    store
        .transition(
            &ids["c"],
            S::Cancelled,
            "",
            TaskFields::default(),
        )
        .unwrap();
    let s = see(&db, &settings, true, NOW);
    let jobs: Vec<(&str, i64, i64)> = s
        .jobs
        .iter()
        .map(|j| (j.id.as_str(), j.done, j.total))
        .collect();
    assert_eq!(
        jobs,
        [
            (new.id.as_str(), 0, 3),
            (old.id.as_str(), 0, 1)
        ]
    );
    assert_eq!(s.jobs[0].branch, format!("council/{}/integration", new.id));
    let order: Vec<&str> = s.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(order[0], ids["a"]);
    let middle: HashSet<&str> = order[1..3].iter().copied().collect();
    assert_eq!(
        middle,
        HashSet::from([child.id.as_str(), review.id.as_str()])
    );
    assert_eq!(order[3..], [ids["b"].as_str(), ids["c"].as_str(), first.as_str()]);
    let by_id: HashMap<&str, &model::TaskView> =
        s.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    assert_eq!(by_id[first.as_str()].title, "old");
    assert_eq!(
        (
            by_id[child.id.as_str()].parent_id.as_deref(),
            by_id[child.id.as_str()].depth,
            by_id[ids["b"].as_str()].depends_on.clone(),
        ),
        (Some(ids["a"].as_str()), 1, vec![ids["a"].clone()])
    );
    assert_eq!(
        (
            by_id[ids["a"].as_str()].agent_id.as_deref(),
            by_id[ids["a"].as_str()].max_attempts,
            by_id[review.id.as_str()].kind.as_str(),
        ),
        (Some("ada"), 3, "review")
    );
}

#[test]
fn test_a_task_that_a_senior_helps_needs_nobody_else() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    for id in ids.values() {
        store
            .transition(
                id,
                S::NeedsHelp,
                "after 3 attempts",
                TaskFields::default(),
            )
            .unwrap();
    }
    let contract: TaskContract = parse(json!({
        "objective": "Take over: a",
        "kind": "rescue",
        "role": "senior_engineer",
    }))
    .unwrap();
    let rescue = store
        .internal(&ids["a"], &contract, "r", None)
        .unwrap();
    let helped: HashMap<String, bool> = see(&db, &settings, true, NOW)
        .tasks
        .into_iter()
        .map(|t| (t.id, t.helped))
        .collect();
    assert_eq!(
        helped,
        HashMap::from([
            (ids["a"].clone(), true),
            (ids["b"].clone(), false),
            (rescue.id.clone(), false),
        ])
    );
    store
        .transition(&rescue.id, S::Cancelled, "", TaskFields::default())
        .unwrap();
    assert!(!see(&db, &settings, true, NOW).tasks.iter().any(|t| t.helped));
}

#[test]
fn test_only_the_newest_jobs() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let jobs: Vec<_> = (0..data::MAX_JOBS + 2)
        .map(|_| base::job(&store))
        .collect();
    for job in &jobs {
        base::add(&store, job, &["x"], &[]).unwrap();
    }
    let s = see(&db, &settings, true, NOW);
    let expected: Vec<&str> = jobs
        .iter()
        .rev()
        .take(data::MAX_JOBS as usize)
        .map(|j| j.id.as_str())
        .collect();
    let found: Vec<&str> = s.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(found, expected);
    let shown: HashSet<&str> = s.jobs.iter().map(|j| j.id.as_str()).collect();
    let task_jobs: HashSet<&str> = s.tasks.iter().map(|t| t.job_id.as_str()).collect();
    assert_eq!(task_jobs, shown);
}

#[test]
fn test_workers_and_what_they_do() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &[],
        &[("a", json!([])), ("b", json!([])), ("c", json!([]))],
    )
    .unwrap();
    let earlier = claim(&store, &ids["a"], "ada");
    answer_plain(&db, &earlier);
    store
        .end_attempt(
            &earlier,
            Outcome::Error,
            Some(Usage {
                requests: 1,
                input_tokens: 5,
                output_tokens: 0,
            }),
            "",
        )
        .unwrap();
    store
        .transition(&ids["a"], S::Ready, "", TaskFields::default())
        .unwrap();
    let attempt = claim(&store, &ids["a"], "ada");
    answer_plain(&db, &attempt);
    answer(&db, &attempt, NOW, Some(50.0), 1, 200);
    claim(&store, &ids["b"], "ben-3");
    claim(&store, &ids["c"], "gone");
    let boxed = mailbox(&db, &settings);
    send(
        &boxed,
        &ids["a"],
        "ada",
        "grace",
        MessageType::Question,
        "?",
    );
    let since = db
        .value::<f64>("SELECT started_at FROM attempts WHERE id = ?", &[&attempt])
        .unwrap()
        .unwrap();
    let workers: HashMap<String, model::WorkerView> =
        see(&db, &settings, true, since + 5.0)
            .workers
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();
    let ada = &workers["ada"];
    let extra = &workers["ben-3"];
    assert_eq!(
        (
            ada.task_id.as_deref(),
            ada.since,
            ada.requests,
            ada.tokens,
            ada.turns,
        ),
        (Some(ids["a"].as_str()), Some(since), 2, 320, 1)
    );
    assert_eq!(
        (
            extra.extra,
            extra.role.as_str(),
            extra.task_id.as_deref(),
            extra.requests,
        ),
        (true, "junior_developer", Some(ids["b"].as_str()), 0)
    );
    assert_eq!(
        (
            workers["grace"].unread,
            workers["grace"].task_id.as_deref(),
            ada.extra,
        ),
        (1, None, false)
    );
    assert!(!workers.contains_key("gone"));
    let later = see(&db, &settings, true, since + 5.0);
    let order: Vec<&str> = later.workers.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(order.last().copied(), Some("ben-3"));
}

#[test]
fn test_providers() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    gauge(&db, "fhnw");
    let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    let attempt = claim(&store, &task, "ada");
    store
        .end_attempt(
            &attempt,
            Outcome::Ok,
            Some(Usage {
                requests: 7,
                input_tokens: 90,
                output_tokens: 10,
            }),
            "",
        )
        .unwrap();
    Providers::new(Rc::clone(&db))
        .pause("codex", true, None)
        .unwrap();
    let down = Providers::new(Rc::clone(&db))
        .failed("claude", Outcome::Quota, "limit reached", None)
        .unwrap();
    let p: HashMap<String, model::ProviderView> =
        see(&db, &settings, true, down.down_until - 100.0)
            .providers
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect();
    let fhnw = &p["fhnw"];
    let claude = &p["claude"];
    assert_eq!(
        (
            fhnw.limit,
            fhnw.in_flight,
            fhnw.waiting,
            fhnw.speed,
            fhnw.normal_speed,
        ),
        (Some(12), 3, 1, Some(50.0), Some(60.0))
    );
    assert_eq!(
        (
            fhnw.requests_24h,
            fhnw.tokens_24h,
            fhnw.reach,
            fhnw.next_try,
        ),
        (7, 100, Reach::Fhnw, None)
    );
    assert_eq!(
        (
            claude.state.as_str(),
            claude.next_try,
            claude.reset_known,
        ),
        ("waiting", Some(down.down_until), false)
    );
    assert_eq!(claude.detail, "limit reached");
    assert_eq!(p["codex"].state, "paused");
    let later: HashMap<String, String> = see(&db, &settings, true, down.down_until + 1.0)
        .providers
        .into_iter()
        .map(|p| (p.name, p.state))
        .collect();
    assert_eq!(later["claude"], "available");
}

#[test]
fn test_speed_has_one_point_per_minute() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    gauge(&db, "fhnw");
    let start = NOW - 30.0;
    for (at, speed, in_flight) in [
        (NOW, Some(40.0), 2),
        (start + 1.0, Some(90.0), 5),
        (start, Some(50.0), 1),
        (start - 1.0, None, 3),
        (start - 60.5, Some(10.0), 9),
        (NOW - 4000.0, Some(1.0), 1),
    ] {
        answer(&db, "a", at, speed, in_flight, 100);
    }
    let s = see(&db, &settings, true, NOW);
    let points = &s.speed["fhnw"];
    assert_eq!(
        s.speed.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from(["fhnw".to_string()])
    );
    let gaps: Vec<f64> = points.windows(2).map(|pair| pair[1].at - pair[0].at).collect();
    assert_eq!(gaps, vec![60.0; points.len() - 1]);
    assert!(points.len() == 60 || points.len() == 61);
    let last: Vec<(f64, Option<f64>, i64, i64)> = points[points.len() - 4..]
        .iter()
        .map(|p| (p.at, p.speed, p.in_flight, p.answers))
        .collect();
    assert_eq!(
        last,
        vec![
            (start - 180.0, None, 0, 0),
            (start - 120.0, Some(10.0), 9, 1),
            (start - 60.0, None, 3, 1),
            (start, Some(50.0), 5, 3),
        ]
    );
}

#[test]
fn test_events_in_words() {
    let long_text = format!("T: {}...", "x".repeat(197));
    let cases: Vec<(&str, Option<&str>, Value, Option<(&str, &str)>)> = vec![
        (
            "task.state",
            Some("ada"),
            json!({"old": "READY", "new": "RUNNING", "reason": ""}),
            Some(("ada started: T", "info")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "VALIDATING", "new": "COMPLETED", "reason": ""}),
            Some(("Done: T", "good")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "RUNNING", "new": "FAILED", "reason": "a\nb"}),
            Some(("Failed: T (a)", "bad")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "RUNNING", "new": "NEEDS_HELP", "reason": ""}),
            Some(("Needs help: T", "bad")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "VALIDATING", "new": "NEEDS_APPROVAL", "reason": "x"}),
            Some(("Needs your approval: T", "bad")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "VALIDATING", "new": "READY", "reason": "r"}),
            Some(("Once more: T (r)", "info")),
        ),
        (
            "task.state",
            Some("ada"),
            json!({"old": "WAITING_QUOTA", "new": "READY", "reason": "r"}),
            None,
        ),
        (
            "task.state",
            None,
            json!({"old": "PENDING", "new": "WAITING_DEPENDENCY", "reason": ""}),
            None,
        ),
        (
            "task.delegated",
            Some("ada"),
            json!({"parent": "t"}),
            Some(("ada handed on: T", "info")),
        ),
        (
            "pull.reviewing",
            None,
            json!({"number": 7, "url": "u", "note": ""}),
            Some(("Pull request 7 waits for Copilot", "info")),
        ),
        (
            "pull.person",
            None,
            json!({"number": 7, "url": "u", "note": "x"}),
            Some(("Pull request 7 needs you: x", "bad")),
        ),
        (
            "pull.closed",
            None,
            json!({"number": null, "url": "", "note": ""}),
            Some(("Pull request was not needed", "info")),
        ),
        (
            "task.delegated",
            Some("orchestrator"),
            json!({"parent": "t"}),
            None,
        ),
        (
            "message.sent",
            Some("ada"),
            json!({"id": "m", "recipient": "ben", "type": "question"}),
            Some(("ada wrote to ben", "info")),
        ),
        (
            "job.created",
            None,
            json!({"objective": "o", "data_policy": "unset"}),
            Some(("New job: o", "info")),
        ),
        (
            "job.state",
            None,
            json!({"state": "FINISHED"}),
            Some(("Job finished", "good")),
        ),
        ("job.state", None, json!({"state": "ACTIVE"}), None),
        (
            "job.merged",
            None,
            json!({"commit": "c", "head": "h"}),
            Some(("Merged: T", "good")),
        ),
        (
            "provider.status",
            None,
            json!({"name": "x", "paused": true, "failures": 1, "detail": "d"}),
            Some(("x is paused", "info")),
        ),
        (
            "provider.status",
            None,
            json!({"name": "x", "paused": false, "failures": 1, "detail": "d"}),
            Some(("x does not answer: d", "bad")),
        ),
        (
            "provider.status",
            None,
            json!({"name": "x", "paused": false, "failures": 0, "detail": ""}),
            Some(("x is available", "good")),
        ),
        (
            "task.rescued",
            Some("vera"),
            json!({"text": "vera wrote it\nmore"}),
            Some(("T: vera wrote it", "info")),
        ),
        (
            "task.restarted",
            None,
            json!({"text": "again"}),
            Some(("T: again", "info")),
        ),
        (
            "task.remarks",
            Some("iris"),
            json!({"text": "x".repeat(300)}),
            Some((long_text.as_str(), "bad")),
        ),
        (
            "task.unreviewed",
            None,
            json!({"text": "nobody could"}),
            Some(("T: nobody could", "bad")),
        ),
        (
            "task.created",
            None,
            json!({"objective": "o"}),
            None,
        ),
        ("something.new", None, json!({}), None),
    ];
    for (kind, agent, values, expected) in cases {
        let expected = expected.map(|(text, level)| (text.to_string(), level.to_string()));
        assert_eq!(
            data::describe(kind, agent, &values, "T").unwrap(),
            expected,
            "case {kind} {values}"
        );
    }
}

#[test]
fn test_long_reasons_are_shortened() {
    let (text, _) = data::describe(
        "task.state",
        Some("a"),
        &json!({"old": "RUNNING", "new": "FAILED", "reason": "x".repeat(999)}),
        "T",
    )
    .unwrap()
    .unwrap();
    assert_eq!(text, format!("Failed: T ({}...)", "x".repeat(197)));
}

#[test]
fn test_events_newest_first() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let task = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"title": "do it\nmore"}))],
    )
    .unwrap()["a"]
        .clone();
    claim(&store, &task, "ada");
    let found = data::events(&db, None).unwrap();
    let got: Vec<(&str, Option<&str>, Option<&str>)> = found
        .iter()
        .map(|e| (e.text.as_str(), e.job_id.as_deref(), e.task_id.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("ada started: do it", Some(job.id.as_str()), Some(task.as_str())),
            ("New job: o", Some(job.id.as_str()), None),
        ]
    );
    assert!(found[0].seq > found[1].seq);
    assert_eq!(data::events(&db, Some(1)).unwrap().len(), 1);
}

#[test]
fn test_messages_newest_first() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let boxed = mailbox(&db, &settings);
    let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    let question = send(
        &boxed,
        &task,
        "ada",
        "grace",
        MessageType::Question,
        "?",
    );
    boxed
        .mark_read("grace", [question.id.clone()])
        .unwrap();
    boxed
        .send(SendOptions {
            task_id: task.clone(),
            sender: "grace".to_string(),
            recipient: "ada".to_string(),
            r#type: MessageType::Answer,
            body: "!".to_string(),
            reply_to: Some(question.id.clone()),
            ..SendOptions::default()
        })
        .unwrap();
    let found = see(&db, &settings, true, NOW).messages;
    let got: Vec<(&str, &str, Option<&str>, bool)> = found
        .iter()
        .map(|m| {
            (
                m.sender.as_str(),
                m.body.as_str(),
                m.reply_to.as_deref(),
                m.read,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("grace", "!", Some(question.id.as_str()), false),
            ("ada", "?", None, true),
        ]
    );
}

#[test]
fn test_revision_changes_with_everything_that_is_shown() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let mut seen = vec![data::revision(&db).unwrap()];
    let changed = |db: &Rc<Database>, seen: &mut Vec<String>| {
        let next = data::revision(db).unwrap();
        let different = next != *seen.last().unwrap();
        seen.push(next);
        different
    };
    assert_eq!(data::revision(&db).unwrap(), seen[0]);
    let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    assert!(changed(&db, &mut seen));
    let attempt = claim(&store, &task, "ada");
    assert!(changed(&db, &mut seen));
    answer_plain(&db, &attempt);
    assert!(changed(&db, &mut seen));
    store
        .end_attempt(&attempt, Outcome::Ok, None, "")
        .unwrap();
    assert!(changed(&db, &mut seen));
    gauge(&db, "fhnw");
    assert!(changed(&db, &mut seen));
    db.set_flag("paused", Some("1")).unwrap();
    assert!(changed(&db, &mut seen));
    db.set_flag("paused", None).unwrap();
    assert!(changed(&db, &mut seen));
    let boxed = mailbox(&db, &settings);
    let message = send(
        &boxed,
        &task,
        "ada",
        "grace",
        MessageType::Question,
        "?",
    );
    assert!(changed(&db, &mut seen));
    mailbox(&db, &settings)
        .mark_read("grace", [message.id.clone()])
        .unwrap();
    assert!(changed(&db, &mut seen));
}

#[test]
fn test_one_task_in_detail() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let contract = json!({
        "specification": "spec",
        "validation": [{"run": "pytest -q"}],
        "permitted_paths": ["src/**"],
    });
    let task = base::add(&store, &job, &[], &[("a", contract)]).unwrap()["a"].clone();
    let first = claim(&store, &task, "ada");
    store
        .end_attempt(
            &first,
            Outcome::Ok,
            Some(Usage {
                requests: 3,
                input_tokens: 10,
                output_tokens: 5,
            }),
            "fine",
        )
        .unwrap();
    let folder = settings.artifacts().join(&job.id).join(&task).join(&first);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("result.md"), "done").unwrap();
    fs::write(folder.join("c.patch"), "+new").unwrap();
    let report: ValidationReport = parse(json!({
        "passed": true,
        "patch_path": folder.join("c.patch").to_string_lossy(),
    }))
    .unwrap();
    store.record_validation(&task, &first, &report).unwrap();
    store
        .transition(&task, S::Ready, "", TaskFields::default())
        .unwrap();
    let second = claim(&store, &task, "ada");
    answer_plain(&db, &second);
    let found = data::task_detail(&db, &settings, &task).unwrap();
    assert_eq!(
        (
            found.task.title.as_str(),
            found.specification.as_str(),
            found.checks.clone(),
        ),
        ("a", "spec", vec!["pytest -q".to_string()])
    );
    let attempts: Vec<(i64, Option<Outcome>, i64, i64, &str)> = found
        .attempts
        .iter()
        .map(|a| {
            (
                a.number,
                a.outcome,
                a.requests,
                a.tokens,
                a.detail.as_str(),
            )
        })
        .collect();
    assert_eq!(
        attempts,
        [
            (1, Some(Outcome::Ok), 3, 15, "fine"),
            (2, None, 1, 110, ""),
        ]
    );
    assert_eq!(
        (
            found.result.as_str(),
            found.patch.as_str(),
            found.validation.as_deref(),
            found.validation_passed,
        ),
        ("done", "+new", Some("passed"), Some(true))
    );
    let missing = data::task_detail(&db, &settings, "t-none").unwrap_err();
    match missing {
        data::DataError::NotFound(message) => assert_eq!(message, "no such task: t-none"),
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[test]
fn test_only_files_of_the_artifacts_folder_are_shown() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let secret = settings.root.join("secret");
    fs::write(&secret, "key").unwrap();
    fs::create_dir_all(settings.artifacts()).unwrap();
    std::os::unix::fs::symlink(&secret, settings.artifacts().join("link")).unwrap();
    let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    for path in [
        secret.clone(),
        settings.artifacts().join("..").join("secret"),
        settings.artifacts().join("link"),
        settings.root.join("none"),
    ] {
        let report: ValidationReport = parse(json!({
            "passed": true,
            "patch_path": path.to_string_lossy(),
        }))
        .unwrap();
        store.record_validation(&task, "x", &report).unwrap();
        assert_eq!(data::task_detail(&db, &settings, &task).unwrap().patch, "");
    }
}

#[test]
fn test_speed_points_lie_on_whole_minutes() {
    let start = 1_798_540_020.0; // a multiple of 60
    for second in [0.0, 1.0, 30.0, 59.9] {
        let at = start + second;
        let points = data::median_points(
            &[
                (at, Some(50.0), 2),
                (start - 0.1, Some(10.0), 1),
                (start - 3600.1, Some(1.0), 9),
                (at, None, 3),
            ],
            at,
        );
        let expected_ats: Vec<f64> = (0..=60)
            .rev()
            .map(|i| start - 60.0 * i as f64)
            .collect();
        let ats: Vec<f64> = points.iter().map(|p| p.at).collect();
        assert_eq!(ats, expected_ats);
        let found: Vec<(f64, Option<f64>, i64, i64)> = points
            .iter()
            .filter(|p| p.answers != 0)
            .map(|p| (p.at - start, p.speed, p.in_flight, p.answers))
            .collect();
        assert_eq!(
            found,
            [
                (-60.0, Some(10.0), 1, 1),
                (0.0, Some(50.0), 3, 2),
            ]
        );
    }
}

#[test]
fn test_what_is_left_of_a_subscription() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    Allowances::new(Rc::clone(&db))
        .save(
            "codex",
            &[Allowance {
                name: "5 hours".to_string(),
                used: 0.4,
                resets_at: None,
            }],
            false,
        )
        .unwrap();
    let left: Vec<Vec<String>> = see(&db, &settings, true, NOW)
        .providers
        .into_iter()
        .map(|p| p.left)
        .collect();
    assert_eq!(
        left,
        vec![
            Vec::<String>::new(),
            Vec::<String>::new(),
            vec!["5 hours: 60% left".to_string()],
        ]
    );
}

#[test]
fn test_pull_requests() {
    let (_root, settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let other = base::job(&store);
    let pulls = Pulls::new(Rc::clone(&db));
    for j in [&job, &other] {
        pulls
            .add(
                &j.id,
                Origin {
                    repository: "lea/shop".to_string(),
                    base: "main".to_string(),
                },
            )
            .unwrap();
    }
    let initial: HashSet<(String, Option<i64>, bool, bool)> = see(&db, &settings, true, NOW)
        .pulls
        .into_iter()
        .map(|p| (p.job_id, p.number, p.over, p.needs_person))
        .collect();
    assert_eq!(
        initial,
        HashSet::from([
            (job.id.clone(), None, false, false),
            (other.id.clone(), None, false, false),
        ])
    );
    let mut found = pulls.get(&job.id).unwrap().unwrap();
    found.number = Some(12);
    found.url = "https://github.com/lea/shop/pull/12".to_string();
    found.title = "feat: add codes".to_string();
    pulls
        .save(&mut found, Some(PullState::Person), "max asked for changes")
        .unwrap();
    let mut other_found = pulls.get(&other.id).unwrap().unwrap();
    pulls
        .save(&mut other_found, Some(PullState::Closed), "")
        .unwrap();
    let seen: HashMap<String, model::PullView> = see(&db, &settings, true, NOW)
        .pulls
        .into_iter()
        .map(|p| (p.job_id.clone(), p))
        .collect();
    assert_eq!(
        serde_json::to_value(seen.get(&job.id).unwrap()).unwrap(),
        json!({
            "job_id": job.id.clone(),
            "number": 12,
            "url": "https://github.com/lea/shop/pull/12",
            "title": "feat: add codes",
            "needs_person": true,
            "over": false,
            "doing": "needs you",
            "note": "max asked for changes",
        })
    );
    assert_eq!(
        (seen[&other.id].over, seen[&other.id].doing.as_str()),
        (true, "was not needed")
    );
}

#[test]
fn test_what_is_switched_off_is_not_shown() {
    let (_root, mut settings) = settings();
    let (_folder, db) = base::db();
    settings.providers.get_mut("claude").unwrap().enabled = false;
    let seen = see(&db, &settings, true, NOW);
    assert!(!seen.workers.iter().any(|w| w.id == "claude"));
    assert!(!seen.providers.iter().any(|p| p.name == "claude"));
}

#[test]
fn test_recorded_reference_state_and_task_detail() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/web/reference.json")).unwrap();
    let fixture_root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/web");
    let (_base_root, mut settings) = base::settings_fixture();
    settings.root = fixture_root.clone();
    settings.providers.get_mut("fhnw").unwrap().max_turns = None;
    settings.providers.get_mut("claude").unwrap().max_turns = Some(1);
    settings.providers.get_mut("codex").unwrap().max_turns = Some(1);
    let folder = tempfile::tempdir().unwrap();
    let copy = folder.path().join("reference.db");
    fs::copy(fixture_root.join("reference.db"), &copy).unwrap();
    let db = Rc::new(Database::open(&copy).unwrap());
    let at = fixture["state"]["input"]["at"].as_f64().unwrap();
    let office_open = fixture["state"]["input"]["office_open"].as_bool().unwrap();
    let state = data::state(&db, &settings, office_open, at).unwrap();
    assert_eq!(serde_json::to_value(&state).unwrap(), fixture["state"]["result"]);
    assert_eq!(
        serde_json::to_string(&state).unwrap(),
        include_str!("fixtures/web/state.json").trim_end()
    );
    let task_id = fixture["task_detail"]["input"]["task_id"].as_str().unwrap();
    let detail = data::task_detail(&db, &settings, task_id).unwrap();
    assert_eq!(
        serde_json::to_value(&detail).unwrap(),
        fixture["task_detail"]["result"]
    );
    assert_eq!(
        serde_json::to_string(&detail).unwrap(),
        include_str!("fixtures/web/task_detail.json").trim_end()
    );
    for case in fixture["describe"].as_array().unwrap() {
        let input = &case["input"];
        let kind = input["kind"].as_str().unwrap();
        let agent = input["agent"].as_str();
        let title = input["title"].as_str().unwrap();
        let got = data::describe(kind, agent, &input["data"], title).unwrap();
        let expected = match &case["result"] {
            Value::Null => None,
            Value::Array(items) => Some((
                items[0].as_str().unwrap().to_string(),
                items[1].as_str().unwrap().to_string(),
            )),
            other => panic!("unexpected describe result {other}"),
        };
        assert_eq!(got, expected);
    }
}

#[test]
fn test_a_running_agent_of_a_provider_that_was_switched_off() {
    let (_root, mut settings) = settings();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let task = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    claim(&store, &task, "ada");
    let seen = see(&db, &settings, true, NOW);
    assert_eq!(
        seen.workers
            .iter()
            .find(|w| w.id == "ada")
            .unwrap()
            .task_id
            .as_deref(),
        Some(task.as_str())
    );
    settings.providers.get_mut("fhnw").unwrap().enabled = false;
    let seen = see(&db, &settings, true, NOW);
    assert!(!seen.workers.iter().any(|w| w.id == "ada"));
}
