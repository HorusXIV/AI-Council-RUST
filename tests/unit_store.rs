mod common;

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use ai_council::db::Database;
use ai_council::models::{
    DataPolicy, Outcome, TaskContract, TaskGraph, TaskSpec, TaskState as S, Usage, parse,
};
use ai_council::orchestrator::states;
use ai_council::orchestrator::store::{
    DelegationRefused, StoreError, TaskFields, TaskStore,
};
use common::base;
use serde_json::{Value, json};

fn child(extra: Value) -> TaskContract {
    let mut value = json!({"objective": "part"});
    if let (Some(base), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            base.insert(key.clone(), item.clone());
        }
    }
    parse(value).expect("valid test contract")
}

fn child_plain() -> TaskContract {
    child(json!({}))
}

fn refused(error: StoreError) -> String {
    match error {
        StoreError::DelegationRefused(DelegationRefused(message)) => message,
        other => panic!("expected a delegation refusal, got {other:?}"),
    }
}

fn finish(store: &TaskStore, task: &str, agent: &str) {
    assert!(store.claim(task, agent, "fhnw", "me", 60.0).unwrap().is_some());
    store
        .transition(
            task,
            S::Validating,
            "",
            TaskFields {
                lease_owner: Some(Some("me".to_string())),
                lease_expires: Some(Some(9e12)),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .transition(task, S::Completed, "", TaskFields::default())
        .unwrap();
}

// -- state machine --------------------------------------------------------------------------------------------

#[test]
fn test_every_state_is_covered_and_ended_states_stay_ended() {
    let covered: HashSet<S> = states::TRANSITIONS.keys().copied().collect();
    let all: HashSet<S> = S::ALL.iter().copied().collect();
    assert_eq!(covered, all);
    for state in states::TERMINAL {
        assert!(states::TRANSITIONS[state].is_empty());
    }
    for state in S::ALL {
        if !states::TERMINAL.contains(state) {
            let allowed = &states::TRANSITIONS[state];
            assert!(allowed.contains(&S::Cancelled));
            assert!(allowed.contains(&S::Failed));
        }
    }
}

#[test]
fn test_illegal_transition_changes_nothing() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    let before = db
        .value::<i64>("SELECT count(*) FROM events", &[])
        .unwrap()
        .unwrap();
    let error = store
        .transition(&t, S::Completed, "", TaskFields::default())
        .unwrap_err();
    match error {
        StoreError::IllegalTransition(error) => {
            assert_eq!(error.0, "READY -> COMPLETED");
        }
        other => panic!("expected an illegal transition, got {other:?}"),
    }
    assert_eq!(store.get(&t).unwrap().state, S::Ready);
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM events", &[])
            .unwrap(),
        Some(before)
    );
}

// -- graphs ---------------------------------------------------------------------------------------------------

#[test]
fn test_dependencies_are_released_in_order() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &["a"],
        &[("b", json!(["a"])), ("c", json!(["a", "b"]))],
    )
    .unwrap();
    assert_eq!(
        store
            .dispatchable()
            .unwrap()
            .iter()
            .map(|task| task.id.clone())
            .collect::<Vec<_>>(),
        vec![ids["a"].clone()]
    );
    finish(&store, &ids["a"], "ada");
    assert_eq!(store.advance().unwrap(), vec![ids["b"].clone()]);
    finish(&store, &ids["b"], "ada");
    assert_eq!(store.advance().unwrap(), vec![ids["c"].clone()]);
}

#[test]
fn test_failure_reaches_all_dependents_but_not_others() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &["a", "x"],
        &[("b", json!(["a"])), ("c", json!(["b"]))],
    )
    .unwrap();
    store
        .transition(&ids["a"], S::Failed, "broken", TaskFields::default())
        .unwrap();
    store.advance().unwrap();
    store.advance().unwrap();
    assert_eq!(store.get(&ids["c"]).unwrap().state, S::Failed);
    assert!(store.get(&ids["b"]).unwrap().reason.contains(&ids["a"]));
    assert_eq!(store.get(&ids["x"]).unwrap().state, S::Ready);
}

#[test]
fn test_circular_graph_is_refused_as_a_whole() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let error = base::add(
        &store,
        &job,
        &[],
        &[("a", json!(["b"])), ("b", json!(["a"]))],
    )
    .unwrap_err();
    assert!(error.to_string().contains("circular"));
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM tasks", &[])
            .unwrap(),
        Some(0)
    );
}

#[test]
fn test_priority_then_age() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &["a", "b"],
        &[("c", json!({"priority": 5}))],
    )
    .unwrap();
    assert_eq!(
        store
            .dispatchable()
            .unwrap()
            .iter()
            .map(|task| task.id.clone())
            .collect::<Vec<_>>(),
        vec![ids["c"].clone(), ids["a"].clone(), ids["b"].clone()]
    );
}

#[test]
fn test_tasks_inherit_the_policy_of_the_job() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let local = base::make_job(&store, DataPolicy::LocalOnly, true, "/src/repo");
    let local_ids = base::add(
        &store,
        &local,
        &[],
        &[("a", json!({"data_policy": "external_allowed"}))],
    )
    .unwrap();
    assert_eq!(
        store.get(&local_ids["a"]).unwrap().contract.data_policy,
        DataPolicy::LocalOnly
    );
    let unset = base::make_job(&store, DataPolicy::Unset, true, "/src/repo");
    let unset_ids = base::add(
        &store,
        &unset,
        &[],
        &[("a", json!({"data_policy": "external_allowed"}))],
    )
    .unwrap();
    assert_eq!(
        store.get(&unset_ids["a"]).unwrap().contract.data_policy,
        DataPolicy::Unset
    );
    let other = base::job(&store);
    let other_ids = base::add(&store, &other, &["a"], &[]).unwrap();
    assert_eq!(
        store.get(&other_ids["a"]).unwrap().contract.data_policy,
        DataPolicy::ExternalAllowed
    );
}

// -- claiming -------------------------------------------------------------------------------------------------

#[test]
fn test_only_one_of_many_claims_wins() {
    let (_folder, db) = base::db();
    let path = db.path.clone();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    let won = Arc::new(Mutex::new(Vec::new()));
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for n in 0..8 {
        let path = path.clone();
        let t = t.clone();
        let won = Arc::clone(&won);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mine = Rc::new(Database::open(Path::new(&path)).expect("open database"));
            let store = TaskStore::new(mine);
            barrier.wait();
            if store
                .claim(&t, &format!("agent-{n}"), "fhnw", "me", 60.0)
                .unwrap()
                .is_some()
            {
                won.lock().unwrap().push(n);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(won.lock().unwrap().len(), 1);
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM attempts", &[])
            .unwrap(),
        Some(1)
    );
}

#[test]
fn test_an_agent_has_one_turn_at_a_time() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    assert!(store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .is_some());
    assert!(store
        .claim(&ids["b"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .is_none());
    assert!(store
        .claim(&ids["b"], "ben", "fhnw", "me", 60.0)
        .unwrap()
        .is_some());
}

#[test]
fn test_late_result_of_an_attempt_is_ignored() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let attempt = store
        .claim(&ids["a"], "ada", "fhnw", "me", 60.0)
        .unwrap()
        .unwrap();
    assert!(store
        .end_attempt(
            &attempt,
            Outcome::Ok,
            Some(Usage {
                requests: 1,
                input_tokens: 5,
                output_tokens: 0,
            }),
            "",
        )
        .unwrap());
    assert!(!store
        .end_attempt(&attempt, Outcome::Error, None, "")
        .unwrap());
    assert_eq!(
        store.usage(&store.tasks(None, &[]).unwrap()[0].id).unwrap(),
        Usage {
            requests: 1,
            input_tokens: 5,
            output_tokens: 0,
        }
    );
}

#[test]
fn test_heartbeat_fails_after_cancellation() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    store.claim(&t, "ada", "fhnw", "me", 60.0).unwrap();
    assert!(store.heartbeat(&t, "me", 60.0).unwrap());
    assert!(!store.heartbeat(&t, "other", 60.0).unwrap());
    store.cancel_job(&job.id, "stop").unwrap();
    assert!(!store.heartbeat(&t, "me", 60.0).unwrap());
    assert_eq!(store.get(&t).unwrap().state, S::Cancelled);
}

// -- recovery -------------------------------------------------------------------------------------------------

#[test]
fn test_recovery_after_a_crash() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    store
        .claim(&ids["a"], "ada", "fhnw", "dead", 60.0)
        .unwrap();
    store
        .claim(&ids["b"], "ben", "fhnw", "alive", 60.0)
        .unwrap();
    assert_eq!(
        store.recover("alive", false).unwrap(),
        vec![ids["a"].clone()]
    );
    let task = store.get(&ids["a"]).unwrap();
    assert_eq!(
        (
            task.state,
            task.attempts,
            task.interruptions,
            task.lease_owner
        ),
        (S::Ready, 0, 1, None)
    );
    assert_eq!(
        db.value::<String>("SELECT outcome FROM attempts WHERE task_id = ?", &[&ids["a"]])
            .unwrap(),
        Some("interrupted".to_string())
    );
    assert!(store.recover("alive", false).unwrap().is_empty());
}

#[test]
fn test_expired_lease_is_recovered_even_from_the_same_owner() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    store.claim(&t, "ada", "fhnw", "me", -1.0).unwrap();
    assert_eq!(store.recover("me", false).unwrap(), vec![t]);
}

#[test]
fn test_endless_interruptions_end_with_a_person() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    for _ in 0..6 {
        assert!(store
            .claim(&t, "ada", "fhnw", "dead", 60.0)
            .unwrap()
            .is_some());
        store.recover("alive", false).unwrap();
    }
    assert_eq!(store.get(&t).unwrap().state, S::NeedsHelp);
}

#[test]
fn test_state_survives_reopening() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    let t = ids["a"].clone();
    store.claim(&t, "ada", "fhnw", "me", 60.0).unwrap();
    let again = Rc::new(Database::open(Path::new(&db.path)).unwrap());
    assert_eq!(
        TaskStore::new(Rc::clone(&again)).get(&t).unwrap(),
        store.get(&t).unwrap()
    );
    assert!(Rc::try_unwrap(again).is_ok());
}

// -- time -----------------------------------------------------------------------------------------------------

#[test]
fn test_quota_wait_and_deadline() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &["a", "b"],
        &[("c", json!({"deadline": 1.0}))],
    )
    .unwrap();
    store
        .transition(
            &ids["a"],
            S::WaitingQuota,
            "",
            TaskFields {
                not_before: Some(1.0),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .transition(
            &ids["b"],
            S::WaitingQuota,
            "",
            TaskFields {
                not_before: Some(9e12),
                ..Default::default()
            },
        )
        .unwrap();
    let changed: BTreeSet<String> = store.advance().unwrap().into_iter().collect();
    let expected: BTreeSet<String> = [ids["a"].clone(), ids["c"].clone()]
        .into_iter()
        .collect();
    assert_eq!(changed, expected);
    assert_eq!(
        [&ids["a"], &ids["b"], &ids["c"]]
            .into_iter()
            .map(|id| store.get(id).unwrap().state)
            .collect::<Vec<_>>(),
        vec![S::Ready, S::WaitingQuota, S::Failed]
    );
    assert_eq!(store.next_event_at().unwrap(), Some(9e12));
}

#[test]
fn test_jobs_end_only_when_all_tasks_ended() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    store
        .transition(&ids["a"], S::Cancelled, "", TaskFields::default())
        .unwrap();
    assert!(store.finish_jobs().unwrap().is_empty());
    store
        .transition(&ids["b"], S::NeedsHelp, "", TaskFields::default())
        .unwrap();
    assert!(store.finish_jobs().unwrap().is_empty());
    store
        .transition(&ids["b"], S::Failed, "", TaskFields::default())
        .unwrap();
    assert_eq!(store.finish_jobs().unwrap(), vec![job.id.clone()]);
}

// -- delegation -----------------------------------------------------------------------------------------------

#[test]
fn test_children_cannot_have_more_authority() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let local = base::make_job(&store, DataPolicy::LocalOnly, true, "/src/repo");
    let parent = base::add(
        &store,
        &local,
        &[],
        &[(
            "a",
            json!({
                "permitted_paths": ["src/**"],
                "acceptance_paths": ["tests/t.py"],
                "risk": "high",
                "budget": {"max_tokens": 5000},
            }),
        )],
    )
    .unwrap()["a"]
        .clone();
    for paths in [
        json!(["**"]),
        json!(["tests/x.py"]),
        json!(["src*/**"]),
        json!(["src/a.py", "setup.py"]),
    ] {
        let contract = child(json!({"permitted_paths": paths}));
        let key = paths.to_string();
        let message = refused(
            store
                .delegate(&parent, &contract, &key, "ada", None)
                .unwrap_err(),
        );
        assert!(message.contains("paths"), "{message}");
    }
    let contract = child(json!({
        "permitted_paths": ["src/a/*.py"],
        "data_policy": "external_allowed",
        "risk": "low",
    }));
    let got = store
        .delegate(&parent, &contract, "k", "ada", None)
        .unwrap()
        .contract;
    assert_eq!(got.data_policy, DataPolicy::LocalOnly);
    assert_eq!(got.risk.as_str(), "high");
    assert_eq!(got.acceptance_paths, vec!["tests/t.py".to_string()]);
    assert_eq!(got.budget.max_tokens, Some(5000));
}

#[test]
fn test_only_a_person_permits_test_configuration() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let parent = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"permitted_paths": ["**", "Makefile"]}))],
    )
    .unwrap()["a"]
        .clone();
    let contract = child(json!({"permitted_paths": ["pyproject.toml"]}));
    let message = refused(
        store
            .delegate(&parent, &contract, "1", "ada", None)
            .unwrap_err(),
    );
    assert!(message.contains("outside the parent's scope: pyproject"));
    let contract = child(json!({"permitted_paths": ["Makefile"]}));
    assert!(store
        .delegate(&parent, &contract, "2", "ada", None)
        .is_ok());
}

#[test]
fn test_reasons_hold_no_keys() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &[], &[("a", json!({}))]).unwrap();
    let a = ids["a"].clone();
    let reason = format!("{} {}", "x".repeat(5994), base::KEY);
    let shown = store
        .transition(&a, S::Cancelled, &reason, TaskFields::default())
        .unwrap()
        .reason;
    assert_eq!(shown, format!("{} [key ", "x".repeat(5994)));
}

#[test]
fn test_delegation_depth_count_and_duplicates() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let top = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"max_children": 2}}))],
    )
    .unwrap()["a"]
        .clone();
    let one = store
        .delegate(&top, &child_plain(), "1", "ada", None)
        .unwrap();
    assert_eq!(
        store
            .delegate(&top, &child_plain(), "1", "ada", None)
            .unwrap(),
        one
    );
    let two = store
        .delegate(&one.id, &child_plain(), "2", "ben", None)
        .unwrap();
    let message = refused(
        store
            .delegate(&two.id, &child_plain(), "3", "grace", None)
            .unwrap_err(),
    );
    assert!(message.contains("depth"), "{message}");
    store
        .delegate(&top, &child_plain(), "4", "ada", None)
        .unwrap();
    let message = refused(
        store
            .delegate(&top, &child_plain(), "5", "ada", None)
            .unwrap_err(),
    );
    assert!(message.contains("at most 2"), "{message}");
}

#[test]
fn test_delegation_paths_are_case_sensitive_and_trailing_slash_is_not_recursive() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let parent = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"permitted_paths": ["src/**"]}))],
    )
    .unwrap()["a"]
        .clone();
    let contract = child(json!({"permitted_paths": ["SRC/private.rs"]}));
    let message = refused(
        store
            .delegate(&parent, &contract, "upper", "ada", None)
            .unwrap_err(),
    );
    assert!(message.contains("paths"), "{message}");

    let slash_job = base::job(&store);
    let slash_parent = base::add(
        &store,
        &slash_job,
        &[],
        &[("a", json!({"permitted_paths": ["src/"]}))],
    )
    .unwrap()["a"]
        .clone();
    let contract = child(json!({"permitted_paths": ["src/a.py"]}));
    let message = refused(
        store
            .delegate(&slash_parent, &contract, "slash", "ada", None)
            .unwrap_err(),
    );
    assert!(message.contains("paths"), "{message}");
}

#[test]
fn test_delegation_escaped_bracket_glob_does_not_panic() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let parent = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"permitted_paths": ["src/pages/[[]id[]].tsx"]}))],
    )
    .unwrap()["a"]
        .clone();
    let contract = child(json!({"permitted_paths": ["src/pages/index.tsx"]}));
    let message = refused(
        store
            .delegate(&parent, &contract, "bracket", "ada", None)
            .unwrap_err(),
    );
    assert!(message.contains("paths"), "{message}");
}

#[test]
fn test_directly_submitted_cycle_is_refused_as_a_whole() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let graph = TaskGraph {
        tasks: vec![
            TaskSpec {
                key: "a".to_string(),
                depends_on: vec!["b".to_string()],
                priority: 0,
                contract: child_plain(),
            },
            TaskSpec {
                key: "b".to_string(),
                depends_on: vec!["a".to_string()],
                priority: 0,
                contract: child_plain(),
            },
        ],
    };
    let error = store.submit(&job.id, &graph).unwrap_err();
    assert!(error.to_string().contains("circular dependency among: ['a', 'b']"));
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM tasks", &[])
            .unwrap(),
        Some(0)
    );
}

#[test]
fn test_busy_agents_ignores_running_task_without_agent() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a"], &[]).unwrap();
    store
        .transition(&ids["a"], S::Running, "", TaskFields::default())
        .unwrap();
    assert!(store.busy_agents().unwrap().is_empty());
}

#[test]
fn test_only_consecutive_key_like_lines_are_redacted() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    let line = format!("testRejectsExpiredOAuth2AccessTokens{}", "1".repeat(40));
    let single = store
        .transition(&ids["a"], S::Cancelled, &line, TaskFields::default())
        .unwrap();
    assert_eq!(single.reason, line);
    let data: String = db
        .value(
            "SELECT data FROM events WHERE kind = 'task.state' AND task_id = ? ORDER BY seq DESC LIMIT 1",
            &[&ids["a"]],
        )
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["reason"], line);

    let pair = format!("{line}\n{line}");
    let redacted = store
        .transition(&ids["b"], S::Cancelled, &pair, TaskFields::default())
        .unwrap();
    assert_eq!(redacted.reason, "[key removed]");
    let data: String = db
        .value(
            "SELECT data FROM events WHERE kind = 'task.state' AND task_id = ? ORDER BY seq DESC LIMIT 1",
            &[&ids["b"]],
        )
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["reason"], "[key removed]");
}

#[test]
fn test_cancel_job_requires_an_existing_job() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let first = base::job(&store);
    let second = base::job(&store);
    let first_ids = base::add(&store, &first, &["a"], &[]).unwrap();
    let second_ids = base::add(&store, &second, &["b"], &[]).unwrap();
    assert!(store.tasks(Some(""), &[]).unwrap().is_empty());
    let error = store.cancel_job("", "stop").unwrap_err();
    assert!(matches!(error, StoreError::NotFound(_)));
    let events = db.value::<i64>("SELECT count(*) FROM events", &[]).unwrap();
    let error = store.cancel_job("j-unknown", "stop").unwrap_err();
    assert!(matches!(error, StoreError::NotFound(_)));
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM events", &[]).unwrap(),
        events
    );
    assert_eq!(store.get(&first_ids["a"]).unwrap().state, S::Ready);
    assert_eq!(store.get(&second_ids["b"]).unwrap().state, S::Ready);
    assert_eq!(store.job(&first.id).unwrap().state, ai_council::models::JobState::Active);
    assert_eq!(store.job(&second.id).unwrap().state, ai_council::models::JobState::Active);
}

#[test]
fn test_directly_submitted_graph_has_size_limits() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let empty = TaskGraph { tasks: Vec::new() };
    let error = store.submit(&job.id, &empty).unwrap_err();
    assert!(
        matches!(&error, StoreError::Invalid(message) if message.contains("at least 1 item")),
        "{error:?}"
    );
    let graph = TaskGraph {
        tasks: (0..201)
            .map(|index| TaskSpec {
                key: format!("t{index}"),
                depends_on: Vec::new(),
                priority: 0,
                contract: child_plain(),
            })
            .collect(),
    };
    let error = store.submit(&job.id, &graph).unwrap_err();
    assert!(
        matches!(&error, StoreError::Invalid(message) if message.contains("at most 200 items")),
        "{error:?}"
    );
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM tasks", &[])
            .unwrap(),
        Some(0)
    );
}

#[test]
fn test_directly_submitted_graph_validates_specs_and_contracts() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let before_tasks = db.value::<i64>("SELECT count(*) FROM tasks", &[]).unwrap();
    let before_events = db.value::<i64>("SELECT count(*) FROM events", &[]).unwrap();
    let mut empty_objective = child_plain();
    empty_objective.objective.clear();
    let graphs = vec![
        TaskGraph {
            tasks: vec![TaskSpec {
                key: "bad key".to_string(),
                depends_on: Vec::new(),
                priority: 0,
                contract: child_plain(),
            }],
        },
        TaskGraph {
            tasks: vec![TaskSpec {
                key: "a".to_string(),
                depends_on: Vec::new(),
                priority: 101,
                contract: child_plain(),
            }],
        },
        TaskGraph {
            tasks: vec![TaskSpec {
                key: "a".to_string(),
                depends_on: Vec::new(),
                priority: 0,
                contract: empty_objective,
            }],
        },
    ];
    for graph in graphs {
        let error = store.submit(&job.id, &graph).unwrap_err();
        assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
        assert_eq!(
            db.value::<i64>("SELECT count(*) FROM tasks", &[]).unwrap(),
            before_tasks
        );
        assert_eq!(
            db.value::<i64>("SELECT count(*) FROM events", &[]).unwrap(),
            before_events
        );
    }
}

#[test]
fn test_delegate_and_amend_validate_contracts() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let parent = base::add(&store, &job, &["a"], &[]).unwrap()["a"].clone();
    let old = store.get(&parent).unwrap().contract;
    let mut bad = child_plain();
    bad.objective.clear();
    let error = store
        .delegate(&parent, &bad, "bad-objective", "ada", None)
        .unwrap_err();
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    let error = store.amend(&parent, &bad).unwrap_err();
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    let mut zero_timeout = child_plain();
    zero_timeout.validation = vec![ai_council::models::ValidationCommand {
        run: "true".to_string(),
        timeout: 0,
        must_match: None,
    }];
    let error = store.amend(&parent, &zero_timeout).unwrap_err();
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    assert_eq!(store.tasks(None, &[]).unwrap().len(), 1);
    assert_eq!(store.get(&parent).unwrap().contract, old);
}

#[test]
fn test_submit_keeps_graph_key_order() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let keys = ["z", "a", "m", "b"];
    let graph = TaskGraph {
        tasks: keys
            .iter()
            .map(|key| TaskSpec {
                key: (*key).to_string(),
                depends_on: Vec::new(),
                priority: 0,
                contract: child_plain(),
            })
            .collect(),
    };
    let ids = store.submit(&job.id, &graph).unwrap();
    let order: Vec<String> = ids.keys().cloned().collect();
    assert_eq!(order, keys);
}

#[test]
fn test_start_over_can_raise_priority_in_the_same_transition() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    store
        .transition(&ids["b"], S::NeedsHelp, "", TaskFields::default())
        .unwrap();
    let retried = store
        .start_over(
            &ids["b"],
            "urgent retry",
            TaskFields {
                priority: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(retried.priority, 10);
    let first = store.dispatchable().unwrap().remove(0);
    assert_eq!(first.id, ids["b"]);
}

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Db(#[from] ai_council::db::DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("expected failure")]
    Runtime,
}

#[test]
fn test_transactions_roll_back_together() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let graph = TaskGraph {
        tasks: vec![TaskSpec {
            key: "a".to_string(),
            depends_on: Vec::new(),
            priority: 0,
            contract: child_plain(),
        }],
    };
    let result = db.tx(|| -> Result<(), TestError> {
        store.submit(&job.id, &graph)?;
        Err(TestError::Runtime)
    });
    assert!(matches!(result, Err(TestError::Runtime)));
    assert!(store.tasks(None, &[]).unwrap().is_empty());
}
