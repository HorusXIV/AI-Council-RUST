mod common;

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::models::{
    now, parse, DataPolicy, Outcome, Role, TaskContract, TaskGraph, TaskKind, TaskSpec,
    TaskState as S, TurnResult, Usage,
};
use ai_council::security::policy::Reach;
use common::base;
use common::fake_office::{
    behave, running, settings, settle, source, start, until, write, Answer, Behave, FakeTurn,
    StartOptions, TestOffice,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::task::LocalSet;

static OFFICE_SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static OFFICE_PERSON: OnceLock<TempDir> = OnceLock::new();

async fn office_serial() -> tokio::sync::MutexGuard<'static, ()> {
    OFFICE_SERIAL.lock().await
}

fn office_person() {
    OFFICE_PERSON.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        // SAFETY: all git-using tests in this binary hold OFFICE_SERIAL.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn skip(reason: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "skipped: {reason}");
}

fn sandbox_ready() -> bool {
    let missing = base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
        return false;
    }
    if !base::user_session_available() {
        skip("a user session (XDG_RUNTIME_DIR)");
        return false;
    }
    let healthy = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !healthy {
        skip("a systemd user session");
        return false;
    }
    true
}

fn answer_behave<F>(function: F) -> Behave
where
    F: Fn(&FakeTurn, &Rc<TestOffice>) -> Answer + 'static,
{
    behave(move |turn, office| {
        let reply = function(&turn, &office);
        async move { Ok(reply) }
    })
}

fn form(answer: Value) -> Answer {
    TurnResult {
        outcome: Outcome::Ok,
        text: serde_json::to_string(&answer).expect("form JSON"),
        structured: Some(answer),
        session_id: None,
        usage: Usage::default(),
        detail: String::new(),
        retry_at: None,
    }
    .into()
}

fn quota(detail: &str, retry_at: Option<f64>) -> Answer {
    TurnResult {
        outcome: Outcome::Quota,
        text: String::new(),
        structured: None,
        session_id: None,
        usage: Usage::default(),
        detail: detail.to_string(),
        retry_at,
    }
    .into()
}

fn planned(key: &str) -> Value {
    json!({
        "key": key,
        "objective": format!("build {key}"),
        "specification": "",
        "kind": "implement",
        "change": "feat",
        "permitted_paths": [format!("{key}.py")],
        "checks": [],
        "acceptance_criteria": [],
        "risk": "low",
        "depends_on": [],
    })
}

fn planned_with(key: &str, fields: Value) -> Value {
    let mut base = planned(key);
    if let Value::Object(extra) = fields {
        base.as_object_mut().unwrap().extend(extra);
    }
    base
}

fn planner() -> Value {
    json!({"kind": "plan", "role": "chief_architect"})
}

fn planner_with(fields: Value) -> Value {
    let mut base = planner();
    if let Value::Object(extra) = fields {
        base.as_object_mut().unwrap().extend(extra);
    }
    base
}

fn stuck_until(word: &'static str, advice: Value) -> Behave {
    answer_behave(move |turn, _office| {
        if turn.task.contract.kind == TaskKind::Advice {
            return form(advice.clone());
        }
        if turn.prompt.contains(word) {
            write(turn, "ok.py", "x\n");
            fs::write(turn.workspace.join("AGENTS.md"), "rules\n").expect("write AGENTS.md");
        } else {
            write(turn, "AGENTS.md", "x\n");
        }
        Answer::from("")
    })
}

fn git_commit(src: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(src)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn test_an_objective_becomes_tasks_and_the_whole_is_checked() {
    if !sandbox_ready() {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Plan {
                let decision = json!({"title": "Names", "reason": "short ones"});
                return form(json!({
                    "summary": "two parts",
                    "decisions": [decision],
                    "tasks": [planned("a"), planned_with("b", json!({"depends_on": ["a"]}))],
                }));
            }
            if turn.task.contract.objective.starts_with("build") {
                let name = format!(
                    "{}.py",
                    turn.task.contract.objective.chars().last().unwrap()
                );
                write(turn, &name, "x\n");
            }
            Answer::from("")
        });
        let check = json!({"run": "test -f a.py && test -f b.py"});
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "plan",
                planner_with(json!({"validation": [check], "permitted_paths": ["*.py"]})),
            ),
        )
        .await;
        let ended = settle(&office).await;
        let plan = &ended["plan"];
        assert_eq!(
            (plan.state, plan.reason.as_str(), plan.agent_id.as_deref()),
            (S::Completed, "two parts", Some("claude"))
        );
        let parts: Vec<_> = office
            .store
            .tasks(None, &[])
            .unwrap()
            .into_iter()
            .filter(|task| task.id != plan.id)
            .collect();
        let found: HashSet<(S, DataPolicy)> = parts
            .iter()
            .map(|task| (task.state, task.contract.data_policy))
            .collect();
        let expected: HashSet<(S, DataPolicy)> =
            [(S::Completed, DataPolicy::ExternalAllowed)].into_iter().collect();
        assert_eq!(found, expected);
        let whole = parts
            .iter()
            .find(|task| !task.contract.validation.is_empty())
            .expect("whole task");
        assert!(whole.contract.objective.starts_with("Make sure"));
        assert_eq!(office.integration("b.py").as_deref(), Some("x\n"));
        let titles: Vec<String> = office
            .decisions
            .list(&office.job.id, Reach::Machine, false)
            .unwrap()
            .into_iter()
            .map(|decision| decision.title)
            .collect();
        assert_eq!(titles, vec!["Names"]);
        let turns = office.fakes["claude"].turns();
        assert_eq!(turns.len(), 1, "claude should plan once");
        let turn = &turns[0];
        let schema = turn.schema.as_ref().expect("planning schema");
        let usable = match schema {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(number) => number.as_f64() != Some(0.0),
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(entries) => !entries.is_empty(),
        };
        assert!(usable, "planning schema is empty: {schema}");
        assert!(turn.prompt.contains("You have no tools"));
        assert!(!turn.prompt.contains("ai-council msg"));
        assert!(turn.prompt.contains("test -f a.py"));
    })
    .await;
}

#[tokio::test]
async fn test_the_whole_does_not_pass_without_its_checks() {
    if !sandbox_ready() {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Plan {
                return form(json!({
                    "summary": "",
                    "decisions": [],
                    "tasks": [planned("a")],
                }));
            }
            if turn.task.contract.objective.starts_with("build") {
                write(turn, "a.py", "x\n");
            }
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "plan",
                planner_with(json!({
                    "validation": [{"run": "test -f b.py"}],
                    "budget": {"max_attempts": 1}
                })),
            ),
        )
        .await;
        settle(&office).await;
        let whole = office
            .store
            .tasks(None, &[])
            .unwrap()
            .into_iter()
            .find(|task| task.contract.objective.starts_with("Make sure"))
            .expect("whole task");
        assert_eq!(whole.state, S::NeedsHelp);
        assert!(whole.reason.contains("test -f b.py"), "{}", whole.reason);
    })
    .await;
}

#[tokio::test]
async fn test_a_plan_cannot_widen_what_may_be_changed() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind != TaskKind::Plan {
                write(turn, "src/a.py", "x\n");
                return Answer::from("");
            }
            let wide = !turn.prompt.contains("outside of what may be changed");
            form(json!({
                "summary": "",
                "decisions": [],
                "tasks": [planned_with("a", json!({
                    "permitted_paths": [if wide { "**" } else { "src/a.py" }]
                }))],
            }))
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "plan",
                planner_with(json!({"permitted_paths": ["src/**"]})),
            ),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended["plan"].state, S::Completed);
        assert_eq!(office.fakes["claude"].turns().len(), 2);
        let paths: Vec<Vec<String>> = office
            .store
            .tasks(None, &[])
            .unwrap()
            .into_iter()
            .filter(|task| task.contract.writes())
            .map(|task| task.contract.permitted_paths.clone())
            .collect();
        assert_eq!(paths, vec![vec!["src/a.py".to_string()]]);
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_helps_when_a_junior_is_stuck() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = stuck_until(
            "write ok.py",
            json!({"advice": "write ok.py instead", "needs_person": false}),
        );
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        let a = &ended["a"];
        assert_eq!(
            (a.state, office.integration("ok.py").as_deref()),
            (S::Completed, Some("x\n"))
        );
        let turns = office.fakes["claude"].turns();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert!(turn.prompt.contains("is stuck: no progress"), "{}", turn.prompt);
        assert!(turn.prompt.contains("AGENTS.md: protected"), "{}", turn.prompt);
        let all = office.fake.turns();
        let last = all.last().expect("a turn");
        assert!(
            last.prompt.contains("claude looked at your task"),
            "{}",
            last.prompt
        );
    })
    .await;
}

#[tokio::test]
async fn test_help_ends_with_a_person() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let cases = vec![
            (
                json!({"advice": "the task contradicts itself", "needs_person": true}),
                DataPolicy::ExternalAllowed,
                1usize,
            ),
            (
                json!({"advice": "try again", "needs_person": false}),
                DataPolicy::ExternalAllowed,
                1usize,
            ),
            (
                json!({"advice": "write ok.py", "needs_person": false}),
                DataPolicy::LocalOnly,
                0usize,
            ),
        ];
        for (advice, policy, asked) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let reply = stuck_until("write ok.py", advice);
            let office = start(
                &config,
                &src,
                reply,
                StartOptions::new()
                    .policy(policy)
                    .task("a", json!([])),
            )
            .await;
            let ended = settle(&office).await;
            let a = &ended["a"];
            assert_eq!(a.state, S::NeedsHelp, "policy={policy:?}");
            assert_eq!(
                (
                    office.fakes["claude"].turns().len(),
                    office.fakes["codex"].turns().len()
                ),
                (asked, 0),
                "policy={policy:?}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_another_premium_agent_reviews_when_the_first_has_no_quota() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.agent.provider == "codex" {
                return quota("limit reached", Some(now() + 3600.0));
            }
            if turn.task.contract.kind == TaskKind::Review {
                return form(json!({"verdict": "approve", "findings": []}));
            }
            write(turn, "a.py", "x\n");
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("a", json!({"risk": "high"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended["a"].state, S::Completed);
        assert_eq!(
            (
                office.fakes["codex"].turns().len(),
                office.fakes["claude"].turns().len()
            ),
            (1, 1)
        );
        assert_eq!(office.fake.turns().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn test_a_subscription_is_not_used_more_often_than_allowed() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config
            .providers
            .get_mut("claude")
            .unwrap()
            .max_per_day = Some(2);
        let ask = json!({"role": "chief_architect", "kind": "research"});
        let reply = answer_behave(|_turn, _office| Answer::from("advice"));
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new()
                .task("a", ask.clone())
                .task("b", ask.clone())
                .task("c", ask)
                .task("d", json!([])),
        )
        .await;
        running(&office, |office| async move {
            until(
                || {
                    office
                        .store
                        .tasks(None, &[])
                        .unwrap()
                        .iter()
                        .filter(|task| task.state == S::Completed)
                        .count()
                        == 2
                },
                20.0,
            )
            .await;
            until(
                || {
                    office
                        .store
                        .tasks(None, &[])
                        .unwrap()
                        .iter()
                        .any(|task| task.reason.contains("our own limit of 2 turns"))
                },
                20.0,
            )
            .await;
        })
        .await;
        assert_eq!(office.fakes["claude"].turns().len(), 2);
        let waiting = office
            .store
            .tasks(None, &[])
            .unwrap()
            .into_iter()
            .find(|task| task.state == S::WaitingQuota)
            .expect("a task waiting for quota");
        assert!(waiting.not_before > now() + 86000.0);
    })
    .await;
}

#[tokio::test]
async fn test_a_junior_plans_only_if_no_senior_may() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config
            .agents
            .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Plan {
                assert!(
                    turn.prompt.contains("must follow this JSON schema"),
                    "{}",
                    turn.prompt
                );
                let plan = json!({
                    "summary": "",
                    "decisions": [],
                    "tasks": [planned("a")],
                });
                return Answer::from(format!(
                    "My plan:\n```json\n{}\n```",
                    serde_json::to_string(&plan).unwrap()
                ));
            }
            write(turn, "a.py", "x\n");
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new()
                .policy(DataPolicy::LocalOnly)
                .task("plan", planner()),
        )
        .await;
        let ended = settle(&office).await;
        let plan = &ended["plan"];
        assert_eq!(
            (
                plan.state,
                plan.agent_id.as_deref(),
                office.integration("a.py").as_deref()
            ),
            (S::Completed, Some("otto"), Some("x\n"))
        );
        assert!(office.fakes["claude"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_plan_waits_for_the_architect() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config
            .agents
            .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
        let reply = answer_behave(|_turn, _office| Answer::from("never"));
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("plan", planner()),
        )
        .await;
        office
            .providers
            .failed("claude", Outcome::Quota, "limit reached", Some(now() + 3600.0))
            .unwrap();
        running(&office, |office| async move {
            until(
                || office.store.get(&office.ids["plan"]).unwrap().state == S::WaitingQuota,
                20.0,
            )
            .await;
        })
        .await;
        for fake in office.fakes.values() {
            assert!(fake.turns().is_empty());
        }
    })
    .await;
}

#[tokio::test]
async fn test_advice_does_not_depend_on_stored_files() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = stuck_until(
            "write ok.py",
            json!({"advice": "write ok.py instead", "needs_person": false}),
        );
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("a", json!([])).task("b", json!([])),
        )
        .await;
        *office.office.result_text_hook.borrow_mut() =
            Some(Rc::new(|_| Ok(String::new())));
        let ended = settle(&office).await;
        let states: HashSet<S> = ended.values().map(|task| task.state).collect();
        let expected: HashSet<S> = [S::Completed].into_iter().collect();
        assert_eq!(states, expected);
    })
    .await;
}

#[tokio::test]
async fn test_files_the_person_asked_for_have_to_exist() {
    if !sandbox_ready() {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Plan {
                assert!(turn.prompt.contains("docs/a.md"), "{}", turn.prompt);
                return form(json!({
                    "summary": "",
                    "decisions": [],
                    "tasks": [planned("a")],
                }));
            }
            if turn.task.contract.objective.starts_with("build") {
                write(turn, "a.py", "x\n");
            }
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "plan",
                planner_with(json!({
                    "required_artifacts": ["docs/a.md"],
                    "budget": {"max_attempts": 1}
                })),
            ),
        )
        .await;
        settle(&office).await;
        let whole = office
            .store
            .tasks(None, &[])
            .unwrap()
            .into_iter()
            .find(|task| task.contract.objective.starts_with("Make sure"))
            .expect("whole task");
        assert_eq!(whole.state, S::NeedsHelp);
        assert!(
            whole.reason.contains("docs/a.md: required file is missing"),
            "{}",
            whole.reason
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_key_next_to_a_change_is_not_sent() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for (risk, ended_state) in [("high", S::NeedsApproval), ("medium", S::Completed)] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            fs::write(
                src.join("app.py"),
                format!("x = 1\nkey = '{}'\n", base::KEY),
            )
            .unwrap();
            git_commit(
                &src,
                &[
                    "-c",
                    "user.name=u",
                    "-c",
                    "user.email=u@x",
                    "commit",
                    "-qam",
                    "2",
                ],
            );
            let config = settings();
            let reply = answer_behave(|turn, _office| {
                if turn.task.contract.kind == TaskKind::Review {
                    return form(json!({"verdict": "approve", "findings": []}));
                }
                write(turn, "app.py", &format!("x = 2\nkey = '{}'\n", base::KEY));
                Answer::from("")
            });
            let office = start(
                &config,
                &src,
                reply,
                StartOptions::new().task("a", json!({"risk": risk})),
            )
            .await;
            let ended = settle(&office).await;
            let a = &ended["a"];
            assert_eq!(a.state, ended_state, "risk={risk}");
            if risk == "high" {
                assert!(
                    a.reason.ends_with("app.py holds a key"),
                    "risk={risk}: {}",
                    a.reason
                );
            }
            assert!(office.fakes["claude"].turns().is_empty());
            assert!(office.fakes["codex"].turns().is_empty());
            for fake in office.fakes.values() {
                for turn in fake.turns().iter() {
                    assert!(!turn.prompt.contains(base::KEY), "risk={risk}");
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_never_gets_a_key() {
    if !sandbox_ready() {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Advice {
                return form(json!({"advice": "give up", "needs_person": true}));
            }
            write(turn, "a.py", "x\n");
            Answer::from(format!("I saw {}.", base::KEY))
        });
        let check = json!({
            "run": format!(
                "echo {}; head -c 3985 /dev/zero | tr '\\0' x; exit 1",
                base::KEY
            )
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("a", json!({"validation": [check]})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended["a"].state, S::NeedsHelp);
        let turns = office.fakes["claude"].turns();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert!(turn.prompt.contains("I saw [key removed]."), "{}", turn.prompt);
        assert!(!turn.prompt.contains("ABCDEFGH"));
    })
    .await;
}

#[tokio::test]
async fn test_a_change_that_cannot_be_shown_completely_waits_for_a_person() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            write(turn, "a.py", &"x = 1\n".repeat(20_000));
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task("a", json!({"risk": "high"})),
        )
        .await;
        let ended = settle(&office).await;
        let a = &ended["a"];
        assert_eq!(a.state, S::NeedsApproval);
        assert!(a.reason.contains("more than 100000"), "{}", a.reason);
        assert!(office.fakes["codex"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_what_belongs_to_a_change_counts_for_its_size() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Review {
                return form(json!({"verdict": "approve", "findings": []}));
            }
            write(
                turn,
                "a.py",
                &format!("first = 1\n{}last = 1\n", "x = 1\n".repeat(9000)),
            );
            Answer::from("")
        });
        let criteria: Vec<String> = (0..60).map(|_| "y".repeat(900)).collect();
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new()
                .task("a", json!({"risk": "high"}))
                .task(
                    "b",
                    json!({"risk": "high", "acceptance_criteria": criteria}),
                ),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(
            (ended["a"].state, ended["b"].state),
            (S::Completed, S::NeedsApproval)
        );
        let turns = office.fakes["codex"].turns();
        assert_eq!(turns.len(), 1);
        let expected = format!("+first = 1\n{}+last = 1\n", "+x = 1\n".repeat(9000));
        assert!(turns[0].prompt.contains(&expected));
    })
    .await;
}

#[tokio::test]
async fn test_the_middle_of_a_key_and_files_that_are_no_text_are_not_shown() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for risk in ["high", "medium"] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let lines: Vec<String> = (0..40)
                .map(|i| {
                    format!(
                        "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC{i:03}abcdefghij"
                    )
                })
                .collect();
            let mut key_lines: Vec<String> = vec![base::PRIVATE.0.to_string()];
            key_lines.extend(lines[..20].iter().cloned());
            key_lines.push("note".to_string());
            key_lines.extend(lines[20..].iter().cloned());
            key_lines.push(base::PRIVATE.1.to_string());
            fs::write(src.join("key.txt"), key_lines.join("\n") + "\n").unwrap();
            let mut binary = vec![0u8];
            binary.extend(base::KEY.as_bytes());
            fs::write(src.join("data.bin"), binary).unwrap();
            fs::write(src.join("old.txt"), b"caf\xe9 note\n").unwrap();
            fs::write(src.join(".gitattributes"), "*.py binary\n").unwrap();
            git_commit(&src, &["add", "-A"]);
            git_commit(
                &src,
                &[
                    "-c",
                    "user.name=u",
                    "-c",
                    "user.email=u@x",
                    "commit",
                    "-qm",
                    "2",
                ],
            );
            let config = settings();
            let reply = answer_behave(|turn, _office| {
                if turn.task.contract.kind == TaskKind::Review {
                    return Answer::from(serde_json::to_string(
                        &json!({"verdict": "approve", "findings": []}),
                    ).unwrap());
                }
                if turn.task.contract.kind == TaskKind::Advice {
                    return form(json!({"advice": "give up", "needs_person": true}));
                }
                let name = turn.task.contract.objective.clone();
                let file = turn.workspace.join(&name);
                if name == "data.bin" {
                    fs::write(&file, b"\0other").unwrap();
                } else {
                    let bytes = fs::read(&file).unwrap();
                    let replaced: Vec<u8> = {
                        let mut out = Vec::with_capacity(bytes.len());
                        let mut index = 0;
                        while index < bytes.len() {
                            if bytes[index..].starts_with(b"note") {
                                out.extend_from_slice(b"word");
                                index += 4;
                            } else {
                                out.push(bytes[index]);
                                index += 1;
                            }
                        }
                        out
                    };
                    fs::write(&file, replaced).unwrap();
                }
                write(turn, "app.py", "x = 2\n");
                Answer::from("")
            });
            let office = start(
                &config,
                &src,
                reply,
                StartOptions::new()
                    .task("a", json!({"objective": "key.txt", "risk": risk}))
                    .task("b", json!({"objective": "data.bin", "risk": risk}))
                    .task("c", json!({"objective": "old.txt", "risk": risk})),
            )
            .await;
            let ended = settle(&office).await;
            let prompts: Vec<String> = office
                .fakes
                .values()
                .flat_map(|fake| {
                    fake.turns()
                        .iter()
                        .filter(|turn| turn.task.contract.kind == TaskKind::Review)
                        .map(|turn| turn.prompt.clone())
                        .collect::<Vec<_>>()
                })
                .collect();
            if risk == "high" {
                assert!(
                    ended["a"].reason.ends_with("key.txt holds a key"),
                    "{}",
                    ended["a"].reason
                );
                assert!(ended["b"].reason.contains("data.bin"), "{}", ended["b"].reason);
                assert!(
                    ended["c"].reason.ends_with("old.txt not text"),
                    "{}",
                    ended["c"].reason
                );
                assert!(prompts.is_empty());
            } else {
                assert_eq!(prompts.len(), 3);
                assert!(prompts.iter().all(|prompt| prompt.contains("+x = 2")));
                assert!(prompts
                    .iter()
                    .any(|prompt| prompt.contains("- key.txt (holds a key)")));
                assert!(prompts.iter().any(|prompt| prompt.contains("- data.bin (")));
                assert!(prompts
                    .iter()
                    .all(|prompt| !prompt.contains("MIIE")
                        && !prompt.contains("ABCDEFGH")
                        && !prompt.contains("GIT binary")));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_long_verdict_is_not_lost() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let problem = format!(
            "{}{}",
            "it breaks after a lot of other things ".repeat(5),
            base::PRIVATE.0
        );
        let reply = answer_behave(move |turn, _office| {
            if turn.task.contract.kind == TaskKind::Review {
                let findings: Vec<Value> = (0..40)
                    .map(|i| {
                        json!({
                            "file": "a.py",
                            "line": i + 1,
                            "problem": problem.clone(),
                        })
                    })
                    .collect();
                return form(json!({"verdict": "changes", "findings": findings}));
            }
            if turn.prompt.contains("asks for corrections") {
                write(turn, "a.py", "x = 2\n");
            } else {
                write(turn, "a.py", "x = 1\n");
            }
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "a",
                json!({"risk": "medium", "budget": {"max_attempts": 2}}),
            ),
        )
        .await;
        settle(&office).await;
        let turns = office.fake.turns();
        assert!(turns.len() >= 2, "turns={}", turns.len());
        let joined = format!(
            "{}{}",
            turns[turns.len() - 2].prompt,
            turns[turns.len() - 1].prompt
        );
        assert!(
            joined.contains("a.py:1: it breaks after a lot of other"),
            "{}",
            joined
        );
    })
    .await;
}

#[tokio::test]
async fn test_nothing_of_a_job_leaves_if_a_part_of_it_may_not() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let reply = answer_behave(|turn, _office| {
            let name = format!("{}.py", turn.task.contract.objective);
            write(turn, &name, "x\n");
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new()
                .task("a", json!({"data_policy": "local_only"}))
                .task("b", json!({"deps": ["a"], "risk": "high"}))
                .task(
                    "c",
                    json!({
                        "deps": ["a"],
                        "role": "chief_architect",
                        "kind": "research"
                    }),
                ),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(
            (ended["a"].state, ended["b"].state, ended["c"].state),
            (S::Completed, S::NeedsApproval, S::NeedsHelp)
        );
        assert!(
            ended["c"].reason.contains("data policy"),
            "{}",
            ended["c"].reason
        );
        assert!(office.fakes["claude"].turns().is_empty());
        assert!(office.fakes["codex"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_results_of_a_stricter_task_do_not_get_out_through_another() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config
            .agents
            .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
        let reply = answer_behave(|turn, _office| {
            if turn.task.contract.kind == TaskKind::Research {
                return Answer::from("what only we may know");
            }
            write(turn, "b.py", "# what only we may know\n");
            Answer::from("")
        });
        let look = json!({
            "data_policy": "local_only",
            "kind": "research",
            "role": "junior_explorer"
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new()
                .task("a", look)
                .task("b", json!({"deps": ["a"], "risk": "high"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended["b"].state, S::NeedsApproval);
        assert!(office.fakes["claude"].turns().is_empty());
        assert!(office.fakes["codex"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_stricter_task_stops_a_consultation_that_is_going_on() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let said: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(Vec::new()));
        let said_in = Rc::clone(&said);
        let reply = answer_behave(move |turn, office| {
            said_in.borrow_mut().push(turn.objection());
            let stricter: TaskContract =
                parse(json!({"objective": "secret", "data_policy": "local_only"})).unwrap();
            let graph = TaskGraph {
                tasks: vec![TaskSpec {
                    key: "s".to_string(),
                    depends_on: Vec::new(),
                    priority: 0,
                    contract: stricter,
                }],
            };
            office.store.submit(&office.job.id, &graph).unwrap();
            said_in.borrow_mut().push(turn.objection());
            Answer::from("found")
        });
        let office = start(
            &config,
            &src,
            reply,
            StartOptions::new().task(
                "a",
                json!({"role": "chief_architect", "kind": "research"}),
            ),
        )
        .await;
        let said_check = Rc::clone(&said);
        running(&office, move |_office| async move {
            until(|| said_check.borrow().len() >= 2, 8.0).await;
        })
        .await;
        let said = said.borrow();
        assert_eq!(said[0], None);
        assert!(
            said[1].as_deref().unwrap_or("").contains("local_only"),
            "{:?}",
            said[1]
        );
    })
    .await;
}
