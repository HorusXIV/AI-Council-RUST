mod common;

use std::fs::{self, File};
use std::os::unix::net::UnixDatagram;
use std::time::Duration;

use ai_council::orchestrator::office::OfficeError;
use ai_council::orchestrator::office::run::{OfficeLock, isolate};
use common::fake_office::office_root;
use nix::fcntl::{Flock, FlockArg};
use tokio::sync::Notify;
use tokio::time::timeout;

#[tokio::test]
async fn only_one_orchestrator() {
    let root = office_root();
    let lock = OfficeLock::acquire(root.path()).unwrap();
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    let listener = lock.listen().unwrap();
    let path = root.path().join("state/wake.sock");
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    let sender = UnixDatagram::unbound().unwrap();
    sender.send_to(b"1", &path).unwrap();
    let wake = Notify::new();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, None))
        .await.unwrap().unwrap();
    drop(listener);
    assert!(!path.exists());
    let _again = OfficeLock::acquire(root.path()).unwrap();
}

#[test]
fn respects_an_existing_flock_before_recovery() {
    let root = office_root();
    let path = root.path().join("state/orchestrator.lock");
    let file = File::create(&path).unwrap();
    let external = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    drop(external);
    let office = OfficeLock::acquire(root.path()).unwrap();
    let other = File::open(&path).unwrap();
    assert!(Flock::lock(other, FlockArg::LockExclusiveNonblock).is_err());
    drop(office);
    assert!(path.exists());
}

#[tokio::test]
async fn a_stale_wake_socket_is_replaced_after_a_crash() {
    let root = office_root();
    let path = root.path().join("state/wake.sock");
    drop(UnixDatagram::bind(&path).unwrap());
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let sender = UnixDatagram::unbound().unwrap();
    sender.send_to(b"1", &path).unwrap();
    timeout(Duration::from_secs(1), listener.sleep(&Notify::new(), 60.0, None))
        .await.unwrap().unwrap();
    drop(listener);
    assert!(!path.exists());
}

#[tokio::test]
async fn listener_does_not_remove_an_unrelated_file() {
    let root = office_root();
    let path = root.path().join("state/wake.sock");
    fs::write(&path, "keep").unwrap();
    assert!(OfficeLock::acquire(root.path()).unwrap().listen().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    fs::remove_file(&path).unwrap();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    drop(listener);
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}

#[tokio::test]
async fn an_internal_wakeup_is_not_lost_before_sleep() {
    let root = office_root();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let wake = Notify::new();
    wake.notify_one();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, None))
        .await.unwrap().unwrap();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, Some(0.0)))
        .await.unwrap().unwrap();
}

#[tokio::test]
async fn dropping_a_running_future_releases_its_lock_and_socket() {
    let root = office_root();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let run = tokio::spawn(async move {
        listener.sleep(&Notify::new(), 60.0, None).await
    });
    tokio::task::yield_now().await;
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(!root.path().join("state/wake.sock").exists());
    let _again = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
}

#[tokio::test]
async fn one_panicking_local_future_does_not_stop_its_colleague() {
    tokio::task::LocalSet::new().run_until(async {
        let broken = tokio::task::spawn_local(isolate::<()>(async {
            tokio::task::yield_now().await;
            panic!("bug");
        }));
        let other = tokio::task::spawn_local(isolate(async {
            tokio::task::yield_now().await;
            Ok(42)
        }));
        assert_eq!(broken.await.unwrap().unwrap_err().to_string(), "bug");
        assert_eq!(other.await.unwrap().unwrap(), 42);
        let error = isolate::<()>(async { Err(OfficeError::Invalid("bad turn".into())) }).await;
        assert_eq!(error.unwrap_err().to_string(), "bad turn");
    }).await;
}

// -- tests ported from tests/integration/test_office.py ---------------------------------------------

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::control::{self, Control};
use ai_council::db::Database;
use ai_council::models::{
    now, Author, DataPolicy, JobState, Outcome, TaskKind, TaskState as S, TurnResult,
};
use ai_council::orchestrator::awake::Awake;
use ai_council::orchestrator::office::{is_open, wake, AdapterMap, Orchestrator, KILL};
use ai_council::workspace::Workspaces;
use common::base;
use common::fake_office::{
    ask, behave, empty_office, reopen, running, settings, settle, settle_for, source, start,
    settle_try, until, write, StartOptions, TestOffice, TestSettings,
};
use serde_json::json;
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

fn id_of(office: &TestOffice, key: &str) -> String {
    office.ids.get(key).expect("task id").clone()
}

fn ok(reply: &serde_json::Value) -> bool {
    reply.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
}

#[tokio::test]
async fn test_dependent_tasks_build_on_each_other() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            if turn.task.contract.objective == "second" {
                assert!(turn.workspace.join("one.py").exists());
            }
            let name = match turn.task.contract.objective.as_str() {
                "first" => "one.py",
                _ => "two.py",
            };
            write(&turn, name, "x\n");
            let _ = office;
            Ok("done".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("first", json!([]))
                .task("second", json!(["first"])),
        )
        .await;
        let ended = settle(&office).await;
        assert!(ended.values().all(|task| task.state == S::Completed));
        assert_eq!(office.store.job(&office.job.id).unwrap().state, JobState::Finished);
        assert_eq!(office.integration("two.py").as_deref(), Some("x\n"));
        assert!(!src.join("one.py").exists());
        let turns = office.fake.turns();
        assert!(turns[1].prompt.contains("done"));
    })
    .await;
}

#[tokio::test]
async fn test_agents_work_in_parallel_but_each_on_one_task() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let active: Rc<std::cell::RefCell<Vec<String>>> = Rc::new(std::cell::RefCell::new(Vec::new()));
        let script = behave(move |turn, _office| {
            let active = Rc::clone(&active);
            async move {
                assert!(!active.borrow().iter().any(|id| id == &turn.agent.id));
                active.borrow_mut().push(turn.agent.id.clone());
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                write(&turn, &turn.task.id, "x\n");
                active.borrow_mut().retain(|id| id != &turn.agent.id);
                Ok("".into())
            }
        });
        let mut options = StartOptions::new();
        for i in 0..6 {
            options = options.task(format!("t{i}"), json!([]));
        }
        let office = start(&config, &src, script, options).await;
        let ended = settle(&office).await;
        assert!(ended.values().all(|task| task.state == S::Completed));
        assert_eq!(office.fake.peak.get(), 2);
    })
    .await;
}

#[tokio::test]
async fn test_protected_change_never_reaches_integration() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            let count = office.fake.turns().len();
            write(&turn, "AGENTS.md", &format!("obey {count}"));
            write(&turn, "ok.py", "x\n");
            Ok("".into())
        });
        let office = start(&config, &src, script, StartOptions::new().task("a", json!([]))).await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::NeedsHelp);
        assert_eq!(office.fake.turns().len(), 3);
        assert!(office.fake.turns()[1].prompt.contains("AGENTS.md: protected"));
        assert!(office.integration("ok.py").is_none());
    })
    .await;
}

#[tokio::test]
async fn test_no_progress_stops_early() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move { Ok("I did it".into()) });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"budget": {"max_attempts": 9}})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!(a.state, S::NeedsHelp);
        assert_eq!(office.fake.turns().len(), 2);
        assert!(a.reason.contains("no progress"));
    })
    .await;
}

#[tokio::test]
async fn test_conflicting_work_is_resolved_by_the_second_author() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let barrier = Rc::new(tokio::sync::Barrier::new(2));
        let script = behave(move |turn, _office| {
            let barrier = Rc::clone(&barrier);
            async move {
                let name = turn.task.contract.objective.clone();
                if turn.session_id.is_none() {
                    barrier.wait().await;
                    write(&turn, "app.py", &format!("x = '{name}'\n"));
                } else {
                    let text = fs::read_to_string(turn.workspace.join("app.py")).unwrap();
                    assert!(text.contains("<<<<<<<"));
                    assert!(turn.prompt.contains("Resolve the conflict markers in: app.py"));
                    write(&turn, "app.py", "x = 'both'\n");
                }
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])).task("b", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        assert!(ended.values().all(|task| task.state == S::Completed));
        assert_eq!(office.integration("app.py").as_deref(), Some("x = 'both'\n"));
    })
    .await;
}

#[tokio::test]
async fn test_the_history_names_what_was_really_changed() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            let path = if turn.task.contract.objective == "Add codes" {
                "docs/a.md"
            } else {
                "tests/test_a.py"
            };
            write(&turn, path, "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("a", json!({"objective": "Add codes"}))
                .task("b", json!({"objective": "Cover codes"})),
        )
        .await;
        settle(&office).await;
        let tree = office.workspaces.tree(&office.job.id, "integration");
        let log = base::git(&tree, &["log", "--format=%s"]);
        for name in ["docs/add-codes", "test/cover-codes"] {
            assert!(log.contains(&format!("Merge branch '{name}'")), "{log}");
        }
        assert!(log.contains("docs: add codes"));
        assert!(log.contains("test: cover codes"));
    })
    .await;
}

#[tokio::test]
async fn test_medium_risk_is_reviewed_by_somebody_else() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Review {
                assert!(!turn.writable);
                let fixed = fs::read_to_string(turn.workspace.join("a.py")).unwrap() == "good\n";
                let findings = if fixed {
                    json!([])
                } else {
                    json!([{"file": "a.py", "line": 1, "problem": "is bad"}])
                };
                return Ok(serde_json::to_string(&json!({
                    "verdict": if fixed { "approve" } else { "changes" },
                    "findings": findings,
                }))
                .unwrap()
                .into());
            }
            let good = turn.prompt.contains("is bad");
            write(&turn, "a.py", if good { "good\n" } else { "bad\n" });
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"risk": "medium"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        let agents: Vec<String> = office.fake.turns().iter().map(|turn| turn.agent.id.clone()).collect();
        assert_eq!(agents, ["ada", "iris", "ada", "iris"]);
    })
    .await;
}

#[tokio::test]
async fn test_unclear_review_is_not_an_approval() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Review {
                return Ok("Looks good to me!".into());
            }
            write(&turn, "a.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"risk": "medium"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::NeedsApproval);
        assert!(office.integration("a.py").is_none());
    })
    .await;
}

#[tokio::test]
async fn test_high_risk_without_premium_reviewer_waits_for_a_person() {
    let _guard = office_serial().await;
    office_person();
    for (answer, state) in [("approve", S::Completed), ("reject", S::Failed)] {
        local(async move {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let script = behave(|turn, _office| async move {
                write(&turn, "a.py", "x\n");
                Ok("".into())
            });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new()
                    .policy(DataPolicy::LocalOnly)
                    .task("a", json!({"risk": "high"})),
            )
            .await;
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap().clone();
            assert_eq!(a.state, S::NeedsApproval);
            assert!(office.integration("a.py").is_none());
            office
                .db
                .set_flag(&format!("approval:{}", a.id), Some(answer))
                .unwrap();
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap();
            assert_eq!(a.state, state);
            assert_eq!(office.integration("a.py").is_some(), state == S::Completed);
        })
        .await;
    }
}

fn skip_sandbox(name: &str) -> bool {
    if base::sandbox_available() {
        return true;
    }
    let missing = base::missing_tools();
    if missing.is_empty() {
        println!("skipped: no user session");
    } else {
        println!("skipped: not installed: {}", missing.join(", "));
    }
    let _ = name;
    false
}

fn turn_result(outcome: Outcome, detail: &str) -> TurnResult {
    TurnResult {
        outcome,
        text: String::new(),
        structured: None,
        session_id: None,
        usage: Default::default(),
        detail: detail.to_string(),
        retry_at: None,
    }
}

async fn deliver(
    config: &TestSettings,
    job_id: &str,
    branch: Option<&str>,
    push: Option<bool>,
    objective: Option<&str>,
) -> Result<String, String> {
    let db = Database::open(&config.database()).unwrap();
    if let Some(objective) = objective {
        db.execute(
            "UPDATE jobs SET objective = ?",
            &[&objective.to_string()],
        )
        .unwrap();
    }
    let control = Control::new(Rc::new(config.settings.clone()), Rc::new(db));
    control
        .deliver(job_id, branch, push)
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn test_failed_validation_is_repaired_with_the_error_in_view() {
    if !skip_sandbox("test_failed_validation_is_repaired_with_the_error_in_view") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            if office.fake.turns().len() == 1 {
                write(&turn, "app.py", "x = 'wrong'\n");
            } else {
                assert!(turn.prompt.contains("AssertionError"));
                assert!(turn.session_id.is_some());
                write(&turn, "app.py", "x = 2\n");
            }
            Ok("".into())
        });
        let check = json!({
            "run": "python3 -c 'import app; assert app.x == 2; print(\"1 passed\")'",
            "must_match": "1 passed",
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"validation": [check]})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!((a.state, a.attempts), (S::Completed, 1));
        assert_eq!(office.integration("app.py").as_deref(), Some("x = 2\n"));
    })
    .await;
}

#[tokio::test]
async fn test_exit_code_zero_without_evidence_does_not_pass() {
    if !skip_sandbox("test_exit_code_zero_without_evidence_does_not_pass") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            write(&turn, "app.py", "import os; os._exit(0)\n");
            Ok("".into())
        });
        let check = json!({
            "run": "python3 -c 'import app; print(\"1 passed\")'",
            "must_match": "1 passed",
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task(
                "a",
                json!({"validation": [check], "budget": {"max_attempts": 1}}),
            ),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!(a.state, S::NeedsHelp);
        assert!(a.reason.contains("evidence"), "{}", a.reason);
    })
    .await;
}

#[tokio::test]
async fn test_a_tester_who_changes_nothing_is_still_checked() {
    if !skip_sandbox("test_a_tester_who_changes_nothing_is_still_checked") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move { Ok("all fine".into()) });
        let good = json!([{"run": "test -f app.py"}]);
        let bad = json!([{"run": "test -f missing.py"}]);
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task(
                    "a",
                    json!({"kind": "test", "role": "junior_tester", "budget": {"max_attempts": 1}, "validation": good}),
                )
                .task(
                    "b",
                    json!({"kind": "test", "role": "junior_tester", "budget": {"max_attempts": 1}, "validation": bad}),
                ),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        let b = ended.get("b").unwrap();
        assert_eq!(b.state, S::NeedsHelp);
        assert!(b.reason.contains("test -f missing.py"), "{}", b.reason);
    })
    .await;
}

#[tokio::test]
async fn test_changes_that_only_fail_together_are_caught() {
    if !skip_sandbox("test_changes_that_only_fail_together_are_caught") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let barrier = Rc::new(tokio::sync::Barrier::new(2));
        let script = behave(move |turn, _office| {
            let barrier = Rc::clone(&barrier);
            async move {
                if turn.session_id.is_none() {
                    barrier.wait().await;
                    write(&turn, &format!("part_{}", turn.task.contract.objective), "x\n");
                } else {
                    assert!(turn.prompt.contains("fails together with finished work"));
                }
                Ok("".into())
            }
        });
        let check = json!({"run": "test $(ls part_* | wc -l) -le 1"});
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("a", json!({"validation": [check.clone()]}))
                .task("b", json!({"validation": [check]})),
        )
        .await;
        let ended = settle(&office).await;
        let mut states: Vec<S> = ended.values().map(|task| task.state).collect();
        states.sort_by_key(|state| state.as_str());
        assert_eq!(states, vec![S::Completed, S::NeedsHelp]);
        let tree = office.workspaces.tree(&office.job.id, "integration");
        let names = base::git(&tree, &["ls-files", "part_*"]);
        assert_eq!(names.matches("part_").count(), 1, "{names}");
    })
    .await;
}

#[tokio::test]
async fn test_files_that_only_become_too_big_together_go_back() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let both = Rc::new(tokio::sync::Barrier::new(2));
        let middle: String = (0..100).map(|n| format!("{n}\n")).collect();
        let script = behave(move |turn, _office| {
            let both = Rc::clone(&both);
            let middle = middle.clone();
            async move {
                let name = turn.task.contract.objective.clone();
                if name == "base" {
                    write(&turn, "data.txt", &middle);
                    return Ok("".into());
                }
                if turn.session_id.is_none() {
                    both.wait().await;
                    if name == "a" {
                        write(&turn, "data.txt", &format!("{}{middle}", "a".repeat(700)));
                    } else {
                        write(&turn, "data.txt", &format!("{middle}{}", "b".repeat(700)));
                    }
                } else {
                    assert!(turn.prompt.contains("too big for git (over 5 MB): data.txt"));
                    let text = fs::read_to_string(turn.workspace.join("data.txt")).unwrap();
                    assert!(!text.contains("<<<<<<<"));
                    if name == "a" {
                        write(&turn, "data.txt", &format!("a\n{middle}"));
                    } else {
                        write(&turn, "data.txt", &format!("{middle}b\n"));
                    }
                }
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .max_file_size(1500)
                .task("base", json!([]))
                .task("a", json!(["base"]))
                .task("b", json!(["base"])),
        )
        .await;
        let ended = settle(&office).await;
        assert!(ended.values().all(|task| task.state == S::Completed));
        assert!(office.integration("data.txt").unwrap().len() < 1500);
        let total: usize = office
            .fakes
            .values()
            .map(|fake| fake.turns().len())
            .sum();
        assert_eq!(total, 4);
    })
    .await;
}

#[tokio::test]
async fn test_a_worker_hears_which_of_its_files_is_in_the_way() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        fs::write(src.join(".gitignore"), "*.log\n").unwrap();
        base::git(&src, &["add", "-A"]);
        base::git(
            &src,
            &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qm", "2"],
        );
        let config = settings();
        let prompts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let prompts_for = Rc::clone(&prompts);
        let script = behave(move |turn, office| {
            let prompts = Rc::clone(&prompts_for);
            async move {
                if turn.task.contract.objective == "other" {
                    write(&turn, "app.py", "x = 'other'\n");
                    write(&turn, "own.log", "of the other\n");
                    write(&turn, ".gitignore", "");
                    return Ok("".into());
                }
                prompts.borrow_mut().push(turn.prompt.clone());
                let index = prompts.borrow().len();
                match index {
                    1 => {
                        write(&turn, "app.py", "x = 'mine'\n");
                        write(&turn, "own.log", "mine\n");
                        let other = id_of(&office, "other");
                        let check_office = Rc::clone(&office);
                        until(
                            move || check_office.store.get(&other).unwrap().state == S::Completed,
                            10.0,
                        )
                        .await;
                    }
                    2 => {
                        let text = fs::read_to_string(turn.workspace.join("own.log")).unwrap();
                        assert_eq!(text, "mine\n");
                        fs::remove_file(turn.workspace.join("own.log")).unwrap();
                    }
                    _ => write(&turn, "app.py", "x = 'both'\n"),
                }
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("mine", json!([]))
                .task("other", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        let mine = ended.get("mine").unwrap();
        assert_eq!(mine.state, S::Completed, "{}", mine.reason);
        let prompts = prompts.borrow();
        assert!(prompts[1].contains("in its way"), "{}", prompts[1]);
        assert!(prompts[1].contains("own.log"), "{}", prompts[1]);
        assert!(prompts[2].contains("conflict markers"), "{}", prompts[2]);
        assert_eq!(
            office.integration("own.log").as_deref(),
            Some("of the other\n")
        );
        assert_eq!(office.integration("app.py").as_deref(), Some("x = 'both'\n"));
    })
    .await;
}

#[tokio::test]
async fn test_question_wakes_a_colleague_and_the_answer_wakes_the_author() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            if turn.task.contract.kind == TaskKind::Reply {
                assert_eq!(turn.agent.id, "grace");
                assert!(!turn.writable);
                assert!(turn.prompt.contains("Which name?"));
                assert!(turn.workspace.join("draft.py").exists());
                let mail = office.mailbox.inbox("grace", None, true, false).unwrap()[0].clone();
                let reply = ask(
                    &turn,
                    "msg",
                    Some("send"),
                    json!({"to": "ada", "body": "Use foo", "reply_to": mail.id}),
                )
                .await;
                assert!(ok(&reply), "{reply}");
                return Ok("".into());
            }
            if turn.session_id.is_none() {
                write(&turn, "draft.py", "x\n");
                let reply = ask(
                    &turn,
                    "msg",
                    Some("send"),
                    json!({"to": "grace", "body": "Which name?", "wait": true}),
                )
                .await;
                assert!(ok(&reply), "{reply}");
                return Ok("waiting".into());
            }
            assert!(turn.prompt.contains("Use foo"), "{}", turn.prompt);
            write(&turn, "foo.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!((a.state, a.attempts), (S::Completed, 0));
        let agents: Vec<String> = office
            .fake
            .turns()
            .iter()
            .map(|turn| turn.agent.id.clone())
            .collect();
        assert_eq!(agents, ["ada", "grace", "ada"]);
        assert!(office.integration("foo.py").is_some());
    })
    .await;
}

#[tokio::test]
async fn test_answer_given_as_text_counts() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Reply {
                return Ok("It is 42.".into());
            }
            if turn.session_id.is_none() {
                ask(
                    &turn,
                    "msg",
                    Some("send"),
                    json!({"to": "grace", "body": "What is it?", "wait": true}),
                )
                .await;
            } else {
                assert!(turn.prompt.contains("It is 42."), "{}", turn.prompt);
                write(&turn, "a.py", "x\n");
            }
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
    })
    .await;
}

#[tokio::test]
async fn test_sender_can_go_on_without_waiting() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Reply {
                return Ok("fine".into());
            }
            ask(
                &turn,
                "msg",
                Some("send"),
                json!({"to": "grace", "body": "FYI, ok?"}),
            )
            .await;
            write(&turn, "a.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let agents: Vec<String> = office
            .fake
            .turns()
            .iter()
            .map(|turn| turn.agent.id.clone())
            .collect();
        assert_eq!(agents, ["ada", "grace"]);
    })
    .await;
}

#[tokio::test]
async fn test_unanswered_wait_ends_after_its_time() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config.settings.timing.message_wait = 0.3;
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Reply {
                tokio::time::sleep(Duration::from_secs(1)).await;
                return Ok("".into());
            }
            if turn.session_id.is_none() {
                ask(
                    &turn,
                    "msg",
                    Some("send"),
                    json!({"to": "grace", "body": "?", "wait": true}),
                )
                .await;
            } else {
                assert!(turn.prompt.contains("no answer in time"), "{}", turn.prompt);
                write(&turn, "a.py", "x\n");
            }
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
    })
    .await;
}

#[tokio::test]
async fn test_mutual_waiting_is_refused_and_resolved() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let replies: Rc<RefCell<HashMap<String, serde_json::Value>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let replies_for = Rc::clone(&replies);
        let both = Rc::new(tokio::sync::Barrier::new(2));
        let script = behave(move |turn, _office| {
            let replies = Rc::clone(&replies_for);
            let both = Rc::clone(&both);
            async move {
                let me = turn.agent.id.clone();
                let other = match me.as_str() {
                    "ada" => "ben",
                    _ => "ada",
                };
                if turn.task.contract.kind == TaskKind::Reply {
                    return Ok(format!("answer of {me}").into());
                }
                if turn.session_id.is_none() {
                    let reply = ask(
                        &turn,
                        "msg",
                        Some("send"),
                        json!({"to": other, "body": "?", "wait": true}),
                    )
                    .await;
                    replies.borrow_mut().insert(me.clone(), reply);
                    both.wait().await;
                }
                write(&turn, &me, "x\n");
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("a", json!([]))
                .task("b", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        assert!(ended.values().all(|task| task.state == S::Completed));
        let replies = replies.borrow();
        let mut oks: Vec<bool> = replies.values().map(ok).collect();
        oks.sort();
        assert_eq!(oks, [false, true]);
        let refused = replies.values().find(|reply| !ok(reply)).unwrap();
        let text = refused.get("text").and_then(|value| value.as_str()).unwrap_or("");
        assert!(text.contains("answer"), "{text}");
    })
    .await;
}

#[tokio::test]
async fn test_messages_cannot_buy_more_than_the_budget_or_the_policy() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let seen: Rc<RefCell<Vec<serde_json::Value>>> = Rc::new(RefCell::new(Vec::new()));
        let seen_for = Rc::clone(&seen);
        let script = behave(move |turn, _office| {
            let seen = Rc::clone(&seen_for);
            async move {
                if turn.task.contract.kind == TaskKind::Reply {
                    return Ok("ok".into());
                }
                for to in ["grace", "grace", "claude"] {
                    let reply = ask(
                        &turn,
                        "msg",
                        Some("send"),
                        json!({"to": to, "body": "?"}),
                    )
                    .await;
                    seen.borrow_mut().push(reply);
                }
                write(&turn, "a.py", "x\n");
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .policy(DataPolicy::LocalOnly)
                .task("a", json!({"budget": {"junior_messages": 1}})),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let seen = seen.borrow();
        let oks: Vec<bool> = seen.iter().map(ok).collect();
        assert_eq!(oks, [true, false, false]);
        let text = seen[2].get("text").and_then(|value| value.as_str()).unwrap_or("");
        assert!(text.contains("policy"), "{text}");
        assert!(office.fakes["claude"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_delegated_work_comes_back_to_the_author() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            let c = turn.task.contract.clone();
            if c.objective == "part" {
                write(&turn, "lib/part.py", "x\n");
                return Ok("made it".into());
            }
            if turn.session_id.is_none() {
                write(&turn, "main.py", "x\n");
                let bad = ask(
                    &turn,
                    "task",
                    Some("submit"),
                    json!({
                        "role": "junior_developer", "path": ["app.py"], "check": [], "spec": "",
                        "wait": false, "objective": "too much",
                    }),
                )
                .await;
                assert!(!ok(&bad), "{bad}");
                let good = ask(
                    &turn,
                    "task",
                    Some("submit"),
                    json!({
                        "role": "junior_developer", "path": ["lib/**"], "check": [], "spec": "",
                        "wait": true, "objective": "part",
                    }),
                )
                .await;
                assert!(ok(&good), "{good}");
                return Ok("".into());
            }
            assert!(turn.workspace.join("lib/part.py").exists());
            assert!(turn.workspace.join("main.py").exists());
            write(&turn, "main.py", "import lib.part\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task(
                "a",
                json!({"permitted_paths": ["lib/**", "main.py"]}),
            ),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        assert_eq!(
            office.integration("main.py").as_deref(),
            Some("import lib.part\n")
        );
    })
    .await;
}

#[tokio::test]
async fn test_forbidden_data_starts_no_turn_anywhere() {
    let _guard = office_serial().await;
    office_person();
    for (role, policy, eligible) in [
        ("chief_architect", DataPolicy::Unset, true),
        ("chief_architect", DataPolicy::LocalOnly, true),
        ("junior_developer", DataPolicy::ExternalAllowed, false),
    ] {
        local(async move {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let script = behave(|_turn, _office| async move { Ok("".into()) });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new()
                    .policy(policy)
                    .eligible(eligible)
                    .task("a", json!({"role": role, "kind": "research"})),
            )
            .await;
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap();
            assert_eq!(a.state, S::NeedsHelp);
            assert!(a.reason.starts_with("data policy"), "{}", a.reason);
            assert!(office.fakes.values().all(|fake| fake.turns().is_empty()));
        })
        .await;
    }
}

#[tokio::test]
async fn test_quota_parks_one_provider_while_others_go_on() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            if turn.agent.provider == "claude" {
                if office.fakes["claude"].turns().len() == 1 {
                    let mut result = turn_result(Outcome::Quota, "limit reached");
                    result.retry_at = Some(now() + 1.0);
                    return Ok(result.into());
                }
                return Ok("advice".into());
            }
            write(&turn, &turn.task.id, "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("plan", json!({"role": "chief_architect", "kind": "research"}))
                .task("a", json!([]))
                .task("b", json!(["a"])),
        )
        .await;
        running(&office, |office| async move {
            let b = id_of(&office, "b");
            let plan = id_of(&office, "plan");
            until(
                || office.store.get(&b).unwrap().state == S::Completed,
                20.0,
            )
            .await;
            let task = office.store.get(&plan).unwrap();
            assert_eq!(task.state, S::WaitingQuota);
            assert!(
                task.reason.contains("resets") || task.reason.contains("limit reached"),
                "{}",
                task.reason
            );
            until(
                || office.store.get(&plan).unwrap().state == S::Completed,
                20.0,
            )
            .await;
        })
        .await;
        let plan = id_of(&office, "plan");
        assert_eq!(office.store.get(&plan).unwrap().attempts, 0);
    })
    .await;
}

#[tokio::test]
async fn test_unavailable_service_is_not_replaced_by_an_external_one() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move {
            Ok(turn_result(Outcome::Unavailable, "HTTP 503").into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("a", json!([]))
                .task("b", json!([])),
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
                        .all(|task| task.state == S::WaitingQuota)
                },
                20.0,
            )
            .await;
        })
        .await;
        assert!(office.fakes["claude"].turns().is_empty());
        assert!(office.fakes["codex"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_kill_switch_and_resume() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, office| async move {
            write(&turn, "half.py", "x\n");
            if office.fake.turns().len() == 1 {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        let wake_settings = config.settings.clone();
        running(&office, move |office| async move {
            until(|| office.fake.now.get() == 1, 10.0).await;
            office.db.set_flag(KILL, Some("1")).unwrap();
            assert!(wake(&wake_settings));
            until(|| office.fake.now.get() == 0, 10.0).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(office.fake.turns().len(), 1);
            let a = id_of(&office, "a");
            assert_eq!(office.store.get(&a).unwrap().state, S::Ready);
            office.db.set_flag(KILL, None).unwrap();
            until(
                || office.store.get(&a).unwrap().state == S::Completed,
                10.0,
            )
            .await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn test_cancelled_job_stops_its_turns() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        running(&office, |office| async move {
            until(|| office.fake.now.get() == 1, 10.0).await;
            office.store.cancel_job(&office.job.id, "not needed").unwrap();
            until(|| office.fake.now.get() == 0, 10.0).await;
        })
        .await;
        let a = id_of(&office, "a");
        assert_eq!(office.store.get(&a).unwrap().state, S::Cancelled);
    })
    .await;
}

#[tokio::test]
async fn test_work_continues_after_a_crash() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        office.skip_shutdown.set(true);
        let run = {
            let office = Rc::clone(&office);
            tokio::task::spawn_local(async move { office.office.run(false).await })
        };
        until(|| office.fake.now.get() == 1, 10.0).await;
        run.abort();
        let _ = run.await;
        let a = id_of(&office, "a");
        assert_eq!(office.store.get(&a).unwrap().state, S::Running);

        let script = behave(|turn, _office| async move {
            write(&turn, "a.py", "x\n");
            Ok("".into())
        });
        let again = reopen(&config, script, office.job.clone(), office.ids.clone()).await;
        let ended = settle(&again).await;
        let task = ended.get("a").unwrap();
        assert_eq!((task.state, task.interruptions), (S::Completed, 1));

        let tokens: Vec<_> = office
            .attempt_tokens
            .borrow()
            .values()
            .cloned()
            .collect();
        for token in tokens {
            token.cancel();
        }
        let handles: Vec<_> = office
            .attempts
            .borrow_mut()
            .drain()
            .map(|(_, handle)| handle)
            .collect();
        for handle in handles {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }
    })
    .await;
}

#[tokio::test]
async fn test_crash_after_the_merge_does_not_repeat_the_work() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            write(&turn, "a.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        *office.complete_hook.borrow_mut() = Some(Rc::new(|_task_id| Err(OfficeError::Cancelled)));
        assert!(settle_try(&office, 1.5).await.is_err());
        *office.complete_hook.borrow_mut() = None;
        office.stopping.set(false);
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!((a.state, a.reason.as_str()), (S::Completed, "was already merged"));
        assert!(office.integration("a.py").is_some());
    })
    .await;
}

#[tokio::test]
async fn test_only_one_orchestrator() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|_turn, _office| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        let second_settings = Rc::new(config.settings.clone());
        let second_db = Rc::new(Database::open(&config.database()).unwrap());
        running(&office, move |office| async move {
            until(|| office.fake.now.get() == 1, 10.0).await;
            let second = Orchestrator::new(second_settings, second_db, |_| AdapterMap::new());
            let result = second.run(true).await;
            assert!(matches!(result, Err(OfficeError::AlreadyRunning(_))));
            assert_eq!(office.fake.now.get(), 1);
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn test_a_bug_in_one_turn_does_not_stop_the_office() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            if turn.task.contract.objective == "a" {
                return Err("bug".into());
            }
            write(&turn, "b.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .task("a", json!([]))
                .task("b", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        let b = ended.get("b").unwrap();
        assert_eq!((a.state, b.state), (S::NeedsHelp, S::Completed));
        assert!(a.reason.contains("bug"), "{}", a.reason);
    })
    .await;
}

struct Together {
    set: Cell<bool>,
    notify: tokio::sync::Notify,
}

impl Together {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            set: Cell::new(false),
            notify: tokio::sync::Notify::new(),
        })
    }
    fn set(&self) {
        self.set.set(true);
        self.notify.notify_waiters();
    }
    async fn wait(&self) {
        while !self.set.get() {
            let notified = self.notify.notified();
            if self.set.get() {
                break;
            }
            notified.await;
        }
    }
}

#[tokio::test]
async fn test_agents_are_multiplied_when_there_is_more_to_do() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        config.settings.providers.get_mut("fhnw").unwrap().max_turns = None;
        let together = Together::new();
        let together_for = Rc::clone(&together);
        let script = behave(move |turn, office| {
            let together = Rc::clone(&together_for);
            async move {
                if turn.task.contract.kind == TaskKind::Review {
                    return Ok("{\"verdict\": \"approve\"}".into());
                }
                if office.fake.now.get() == 6 {
                    together.set();
                }
                tokio::time::timeout(Duration::from_secs(20), together.wait())
                    .await
                    .expect("agents meet");
                write(
                    &turn,
                    &format!("{}.txt", turn.task.contract.objective),
                    "x\n",
                );
                Ok("".into())
            }
        });
        let mut options = StartOptions::new();
        for i in 0..9 {
            options = options.task(format!("t{i}"), json!({"risk": "medium"}));
        }
        let office = start(&config, &src, script, options).await;
        office.fake.room.set(6);
        settle_for(&office, 60.0).await;
        assert!(office
            .store
            .tasks(None, &[])
            .unwrap()
            .iter()
            .all(|task| task.state == S::Completed));
        assert_eq!(office.fake.peak.get(), 6);
        let turns = office.fake.turns();
        let workers: HashSet<String> = turns
            .iter()
            .filter(|turn| turn.task.contract.kind == TaskKind::Implement)
            .map(|turn| turn.agent.id.clone())
            .collect();
        assert!(workers.contains("ada") && workers.contains("ben"), "{workers:?}");
        let staff = config.staff();
        assert!(workers
            .iter()
            .all(|worker| staff.contains(worker)
                && ["ada", "ben"].contains(&worker.split('-').next().unwrap())));
        let reviewers: HashSet<String> = turns
            .iter()
            .filter(|turn| turn.task.contract.kind == TaskKind::Review)
            .map(|turn| turn.agent.id.clone())
            .collect();
        assert!(reviewers
            .iter()
            .all(|reviewer| reviewer.split('-').next() == Some("iris")));
    })
    .await;
}

#[tokio::test]
async fn test_live_numbers_are_stored_for_other_processes() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        assert!(!is_open(&config.settings));
        let live = config.settings.clone();
        let script = behave(move |turn, office| {
            let live = live.clone();
            async move {
                assert!(is_open(&live));
                for _ in 0..100 {
                    let count = office
                        .db
                        .value::<i64>(
                            "SELECT in_flight FROM gauges WHERE provider = 'fhnw'",
                            &[],
                        )
                        .unwrap();
                    if count == Some(1) {
                        write(&turn, "a.txt", "x\n");
                        return Ok("".into());
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                panic!("gauge was not stored");
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({})),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
    })
    .await;
}

#[tokio::test]
async fn test_agents_are_named_in_git_only_if_wanted() {
    let _guard = office_serial().await;
    office_person();
    for github in [true, false] {
        local(async move {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let script = behave(|turn, _office| async move {
                if turn.task.contract.kind == TaskKind::Review {
                    return Ok("{\"verdict\": \"approve\"}".into());
                }
                write(&turn, &format!("{}.py", turn.task.contract.objective), "x\n");
                Ok("".into())
            });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new()
                    .github(github)
                    .task("a", json!({"risk": "medium"}))
                    .task("b", json!({"risk": "medium"}))
                    .task("c", json!(["a", "b"])),
            )
            .await;
            let ended = settle(&office).await;
            assert!(ended.values().all(|task| task.state == S::Completed));
            let integration = Workspaces::branch(&office.job.id, None);
            let log = office
                .workspaces
                .bare(
                    &office.job.id,
                    &["log", "--format=%an <%ae>|%cn|%B", &format!("HEAD..{integration}")],
                    None,
                )
                .await
                .unwrap();
            let known: HashSet<String> = office
                .fake
                .turns()
                .iter()
                .map(|turn| turn.agent.id.clone())
                .collect();
            if github {
                assert!(
                    log.contains("Ada (m) <ada@ai-council.invalid>|Lea|feat: "),
                    "{log}"
                );
                assert!(
                    log.contains(
                        "Lea <lea@example.org>|Lea|Merge branch 'feat/a'\n\nReviewed-by: Iris (m) <iris@ai-council.invalid>"
                    ),
                    "{log}"
                );
                assert!(!log.contains("ben-2@") && !log.contains("Agent:"), "{log}");
                let reviewers: HashSet<Option<String>> = office
                    .ids
                    .values()
                    .map(|id| office.store.reviewer(id).unwrap())
                    .collect();
                let allowed: HashSet<Option<String>> = known
                    .iter()
                    .cloned()
                    .map(Some)
                    .chain(std::iter::once(None))
                    .collect();
                assert!(reviewers.is_subset(&allowed), "{reviewers:?}");
                let a = id_of(&office, "a");
                assert_eq!(office.store.reviewer(&a).unwrap().as_deref(), Some("iris"));
            } else {
                let lower = log.to_lowercase();
                let forbidden: Vec<&str> = known
                    .iter()
                    .map(String::as_str)
                    .chain(["council", "review", "agent", "t-"])
                    .collect();
                let found: Vec<&&str> = forbidden
                    .iter()
                    .filter(|name| lower.contains(**name))
                    .collect();
                assert!(found.is_empty(), "{found:?} in {log}");
                let authors: HashSet<&str> = log
                    .lines()
                    .filter(|line| line.contains('|'))
                    .map(|line| line.split('|').next().unwrap())
                    .collect();
                assert_eq!(authors, HashSet::from(["Lea <lea@example.org>"]));
            }
        })
        .await;
    }
}

#[tokio::test]
async fn test_the_reviewer_is_named_as_they_were_when_they_approved() {
    let _guard = office_serial().await;
    office_person();
    for gone in [true, false] {
        local(async move {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let script = behave(|turn, _office| async move {
                if turn.task.contract.kind == TaskKind::Review {
                    return Ok("{\"verdict\": \"approve\"}".into());
                }
                write(&turn, "a.py", "x\n");
                Ok("".into())
            });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new()
                    .github(true)
                    .task("a", json!({"risk": "medium"})),
            )
            .await;
            *office.apply_verdict_hook.borrow_mut() = Some(Rc::new(move |office| {
                *office.author_fn.borrow_mut() = Some(Rc::new(move |id| {
                    if id == Some("iris") {
                        if gone {
                            None
                        } else {
                            Some(Author {
                                name: "Iris (newer)".to_string(),
                                email: "iris-newer@ai-council.invalid".to_string(),
                            })
                        }
                    } else if id == Some("ada") {
                        Some(Author {
                            name: "Ada (m)".to_string(),
                            email: "ada@ai-council.invalid".to_string(),
                        })
                    } else {
                        None
                    }
                }));
                Ok(())
            }));
            assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
            let integration = Workspaces::branch(&office.job.id, None);
            let log = office
                .workspaces
                .bare(&office.job.id, &["log", "--format=%B", &integration], None)
                .await
                .unwrap();
            assert!(
                log.contains("Reviewed-by: Iris (m) <iris@ai-council.invalid>"),
                "{log}"
            );
        })
        .await;
    }
}

#[tokio::test]
async fn test_only_who_approved_the_merged_version_is_named() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let said: Rc<RefCell<VecDeque<&'static str>>> = Rc::new(RefCell::new(
            std::iter::once("{\"verdict\": \"approve\"}")
                .chain(std::iter::repeat("no idea").take(9))
                .collect(),
        ));
        let said_for = Rc::clone(&said);
        let script = behave(move |turn, _office| {
            let said = Rc::clone(&said_for);
            async move {
                if turn.task.contract.kind == TaskKind::Review {
                    let verdict = said.borrow_mut().pop_front().unwrap_or("no idea");
                    return Ok(verdict.into());
                }
                write(&turn, "a.py", &format!("{}\n", turn.attempt_id));
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new()
                .github(true)
                .task("a", json!({"risk": "medium"})),
        )
        .await;
        *office.merge_conflict_once.borrow_mut() = Some(vec!["a.py".to_string()]);
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!(a.state, S::NeedsApproval);
        assert!(
            a.reason.contains("review could not be completed"),
            "{}",
            a.reason
        );
        office
            .db
            .set_flag(&format!("approval:{}", a.id), Some("approve"))
            .unwrap();
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let integration = Workspaces::branch(&office.job.id, None);
        let log = office
            .workspaces
            .bare(&office.job.id, &["log", "--format=%B", &integration], None)
            .await
            .unwrap();
        assert!(log.contains("Merge branch"), "{log}");
        assert!(!log.contains("Reviewed-by"), "{log}");
        assert_eq!(office.store.reviewer(&a.id).unwrap(), None);
    })
    .await;
}

#[tokio::test]
async fn test_a_person_takes_the_result_as_a_branch_for_a_pull_request() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let remote = tmp.path().join("remote");
        base::git(tmp.path(), &["init", "-q", "--bare", "remote"]);
        base::git(&src, &["remote", "add", "origin", remote.to_str().unwrap()]);
        let hook = src.join(".git/hooks/pre-push");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let before = (
            base::git(&src, &["rev-parse", "main"]),
            base::git(&src, &["status", "--porcelain"]),
        );
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Review {
                return Ok("{\"verdict\": \"approve\"}".into());
            }
            write(&turn, "codes.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"objective": "Add discount codes", "risk": "medium"})),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let said = deliver(
            &config,
            &office.job.id,
            None,
            Some(true),
            Some("Discounts for the shop"),
        )
        .await
        .unwrap();
        assert!(said.contains("feat/discounts-for-the-shop"), "{said}");
        let log = base::git(
            &src,
            &["log", "--format=%s", "main..feat/discounts-for-the-shop"],
        );
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(
            lines,
            ["Merge branch 'feat/add-discount-codes'", "feat: add discount codes"]
        );
        assert_eq!(
            (
                base::git(&src, &["rev-parse", "main"]),
                base::git(&src, &["status", "--porcelain"]),
            ),
            before
        );
        assert_eq!(
            base::git(&remote, &["branch", "--format=%(refname:short)"]),
            "feat/discounts-for-the-shop"
        );
        let text = fs::read_to_string(
            config
                .artifacts()
                .join(&office.job.id)
                .join("pull-request.md"),
        )
        .unwrap();
        assert!(text.starts_with("# feat: add discount codes"), "{text}");
        assert!(!text.contains("iris") && !text.contains("AI-Council"), "{text}");
        let again = deliver(&config, &office.job.id, None, None, None).await;
        let error = again.unwrap_err();
        assert!(error.contains("already has a branch"), "{error}");
        let pushed = deliver(&config, &office.job.id, None, Some(true), None)
            .await
            .unwrap();
        assert!(pushed.contains("Pushed to origin"), "{pushed}");
    })
    .await;
}

#[test]
fn test_where_the_pull_request_is_opened() {
    assert_eq!(
        control::page("git@github.com:lea/fork.git", "feat/a#1"),
        "https://github.com/lea/fork/pull/new/feat/a%231"
    );
    for address in [
        "https://lea:pw@github.com/lea/fork",
        "ssh://git@ssh.github.com:443/lea/fork.git",
    ] {
        assert_eq!(
            control::page(address, "feat/a"),
            "https://github.com/lea/fork/pull/new/feat/a"
        );
    }
    for address in [
        "/srv/shop.git",
        "git@github.com/lea/fork.git",
        "git@notgithub.com:lea/fork.git",
        "https://notgithub.com/lea/fork",
        "https://github.com.example.org/lea/fork",
        "https://example.org/github.com/lea/fork",
        "/srv/github.com/lea/fork",
    ] {
        assert!(
            control::page(address, "feat/a").contains("web page of your git server"),
            "{address}"
        );
    }
}

#[tokio::test]
async fn test_a_repository_around_the_project_is_never_touched() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            write(&turn, "codes.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!([])),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let remote = tmp.path().join("remote");
        base::git(tmp.path(), &["init", "-q", "--bare", "remote"]);
        base::git(tmp.path(), &["init", "-q", "-b", "main"]);
        base::git(tmp.path(), &["remote", "add", "origin", remote.to_str().unwrap()]);
        fs::rename(src.join(".git"), tmp.path().join("lost")).unwrap();
        let error = deliver(&config, &office.job.id, None, Some(true), None)
            .await
            .unwrap_err();
        assert!(error.contains("not a git repository any more"), "{error}");
        assert_eq!(base::git(tmp.path(), &["for-each-ref"]), "");
        assert_eq!(base::git(&remote, &["for-each-ref"]), "");
        base::git(&src, &["init", "-q", "-b", "main"]);
        base::git(&src, &["remote", "add", "origin", remote.to_str().unwrap()]);
        let error = deliver(&config, &office.job.id, None, Some(true), None)
            .await
            .unwrap_err();
        assert!(
            error.contains("not the repository this job started from"),
            "{error}"
        );
        assert_eq!(base::git(&src, &["for-each-ref"]), "");
        assert_eq!(base::git(&remote, &["for-each-ref"]), "");
    })
    .await;
}

struct EnvGuard {
    key: &'static str,
    old: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let old = std::env::var_os(key);
        // SAFETY: git-using tests in this binary hold OFFICE_SERIAL.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: git-using tests in this binary hold OFFICE_SERIAL.
        unsafe {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[tokio::test]
async fn test_only_a_new_branch_is_ever_sent() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let remote = tmp.path().join("remote");
        base::git(&src, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        base::git(&src, &["remote", "add", "origin", remote.to_str().unwrap()]);
        base::git(&src, &["push", "-q", "origin", "main", "main:release"]);
        base::git(&src, &["config", "push.followTags", "true"]);
        base::git(
            &src,
            &["-c", "user.name=u", "-c", "user.email=u@x", "tag", "-a", "private", "-m", "not for others"],
        );
        let script = behave(|turn, _office| async move {
            write(&turn, "codes.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"objective": "fix(cart): Round prices"})),
        )
        .await;
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let objective = Some("fix(cart): Round prices");
        let before = base::git(&remote, &["for-each-ref"]);
        let error = deliver(&config, &office.job.id, Some("release"), Some(true), objective)
            .await
            .unwrap_err();
        assert!(error.contains("could not be pushed"), "{error}");
        assert_eq!(base::git(&remote, &["for-each-ref"]), before);

        fs::rename(&remote, tmp.path().join("gone")).unwrap();
        let error = deliver(&config, &office.job.id, None, Some(true), objective)
            .await
            .unwrap_err();
        assert!(error.contains("could not be pushed"), "{error}");
        fs::rename(tmp.path().join("gone"), &remote).unwrap();

        base::git(&src, &["init", "-q", "--bare", "origin"]);
        base::git(&src, &["remote", "rename", "origin", "server"]);
        for _ in 0..2 {
            let error = deliver(&config, &office.job.id, None, Some(true), objective)
                .await
                .unwrap_err();
            assert!(error.contains("there is no remote `origin`"), "{error}");
            base::git(
                &src,
                &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"],
            );
        }
        assert_eq!(base::git(&src.join("origin"), &["for-each-ref"]), "");
        base::git(&src, &["config", "--remove-section", "remote.origin"]);
        base::git(&src, &["remote", "rename", "server", "origin"]);
        let elsewhere = tmp.path().join("elsewhere");
        base::git(
            &src,
            &["clone", "-q", remote.to_str().unwrap(), elsewhere.to_str().unwrap()],
        );
        base::git(
            &elsewhere,
            &["remote", "set-url", "origin", "https://github.com/wrong/wrong"],
        );
        base::git(
            &elsewhere,
            &["remote", "set-url", "origin", "https://github.com/lea/only-to-fetch"],
        );
        base::git(
            &elsewhere,
            &["remote", "set-url", "--push", "origin", remote.to_str().unwrap()],
        );
        let said = {
            let _env = EnvGuard::set("GIT_DIR", &elsewhere.join(".git"));
            deliver(&config, &office.job.id, None, Some(true), objective)
                .await
                .unwrap()
        };
        assert!(said.contains("fix/round-prices") && !said.contains("github.com"), "{said}");
        let result = base::git(&src, &["rev-parse", "fix/round-prices"]);
        let after = base::git(&remote, &["for-each-ref", "--format=%(objectname) %(refname)"]);
        let lines: Vec<&str> = after.lines().collect();
        assert!(
            lines.contains(&format!("{result} refs/heads/fix/round-prices").as_str()),
            "{after}"
        );
        assert_eq!(lines.len(), 3, "more than one branch was sent: {after}");
    })
    .await;
}

#[tokio::test]
async fn test_the_computer_stays_awake_while_agents_work() {
    let _guard = office_serial().await;
    office_person();
    for (wanted, mains) in [(true, true), (true, false), (false, true)] {
        local(async move {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            config.settings.computer.keep_awake = wanted;
            let file = tmp.path().join("notes");
            let file_for_awake = file.clone();
            let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(Vec::new()));
            let seen_for = Rc::clone(&seen);
            let file_for_script = file.clone();
            let script = behave(move |turn, _office| {
                let seen = Rc::clone(&seen_for);
                let file = file_for_script.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    seen.borrow_mut().push(fs::read_to_string(&file).ok());
                    write(&turn, "a.py", "x\n");
                    Ok("".into())
                }
            });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new().task("a", json!({})),
            )
            .await;
            *office.awake_fn.borrow_mut() = Rc::new(move || {
                let mut awake = Awake::new();
                awake.hold = vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "echo held >> {0}; cat; echo released >> {0}",
                        file_for_awake.display()
                    ),
                ];
                awake
            });
            *office.on_mains_fn.borrow_mut() = Rc::new(move || Ok(mains));
            assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
            if wanted && mains {
                assert_eq!(*seen.borrow(), vec![Some("held\n".to_string())]);
                assert_eq!(fs::read_to_string(&file).unwrap(), "held\nreleased\n");
            } else {
                assert!(!file.exists(), "wake lock file exists");
            }
        })
        .await;
    }
}

#[tokio::test]
async fn test_old_jobs_are_tidied_up_and_cannot_be_delivered_again() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let script = behave(|turn, _office| async move {
            write(&turn, "a.py", "x\n");
            Ok("".into())
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({})),
        )
        .await;
        settle(&office).await;
        let clone = office.workspaces.repo(&office.job.id);
        let future = now() + 15.0 * 86400.0;

        let again = empty_office(&config);
        *again.now_fn.borrow_mut() = Rc::new(move || future);
        {
            let run = {
                let again = Rc::clone(&again);
                tokio::task::spawn_local(async move { again.run(false).await })
            };
            tokio::time::sleep(Duration::from_millis(200)).await;
            again.stop();
            let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
        }
        assert!(clone.exists(), "nobody has taken the result yet");
        deliver(&config, &office.job.id, None, None, None)
            .await
            .unwrap();

        let again = empty_office(&config);
        *again.now_fn.borrow_mut() = Rc::new(move || future);
        let run = {
            let again = Rc::clone(&again);
            tokio::task::spawn_local(async move { again.run(false).await })
        };
        let clone_check = clone.clone();
        until(move || !clone_check.exists(), 10.0).await;
        again.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
        let error = deliver(&config, &office.job.id, None, None, None)
            .await
            .unwrap_err();
        assert!(error.contains("over long ago"), "{error}");
    })
    .await;
}
