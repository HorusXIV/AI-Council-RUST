mod common;

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::control::Control;
use ai_council::models::{
    Budget, Outcome, TaskContract, TaskState as S, TurnResult, Usage,
};
use common::base;
use common::fake_office::{behave, settings, settle, source, start, write, StartOptions};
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

fn result(outcome: Outcome, detail: &str, usage: Usage) -> TurnResult {
    TurnResult {
        outcome,
        text: String::new(),
        structured: None,
        session_id: None,
        usage,
        detail: detail.to_string(),
        retry_at: None,
    }
}

#[test]
fn test_only_subscriptions_have_a_limit_of_their_own() {
    let cases = vec![
        (json!({}), false, (f64::INFINITY, f64::INFINITY)),
        (json!({}), true, (200.0, 2_000_000.0)),
        (
            json!({"max_requests": 5, "max_tokens": 1000}),
            false,
            (5.0, 1000.0),
        ),
        (
            json!({"max_requests": 5, "max_tokens": 1000}),
            true,
            (5.0, 1000.0),
        ),
        (
            json!({"max_tokens": 1000}),
            false,
            (f64::INFINITY, 1000.0),
        ),
    ];
    for (fields, subscription, allowed) in cases {
        let budget: Budget = serde_json::from_value(fields).expect("valid budget");
        assert_eq!(
            budget.allowed(subscription),
            allowed,
            "subscription={subscription}"
        );
    }
}

#[tokio::test]
async fn test_a_retry_by_a_person_starts_with_a_fresh_budget() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let seen: Rc<RefCell<Vec<Usage>>> = Rc::new(RefCell::new(Vec::new()));
        let seen_for = Rc::clone(&seen);
        let script = behave(move |turn, _office| {
            let seen = Rc::clone(&seen_for);
            async move {
                let index = {
                    let mut seen = seen.borrow_mut();
                    seen.push(turn.used.clone());
                    seen.len()
                };
                if index == 1 {
                    return Ok(result(
                        Outcome::Budget,
                        "the inference budget is used up",
                        Usage {
                            requests: 26,
                            input_tokens: 2_079_766,
                            output_tokens: 15_381,
                        },
                    )
                    .into());
                }
                if index == 2 {
                    return Ok(result(
                        Outcome::Error,
                        "x",
                        Usage {
                            requests: 1,
                            input_tokens: 2,
                            output_tokens: 3,
                        },
                    )
                    .into());
                }
                write(&turn, "a.py", "x\n");
                Ok("".into())
            }
        });
        let office = start(
            &config,
            &src,
            script,
            StartOptions::new().task("a", json!({"risk": "low"})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap().clone();
        assert_eq!(a.state, S::NeedsHelp);
        Control::new(Rc::clone(&office.settings), Rc::clone(&office.db))
            .retry(&a.id)
            .unwrap();
        assert_eq!(settle(&office).await.get("a").unwrap().state, S::Completed);
        let requests: Vec<i64> = seen.borrow().iter().map(|usage| usage.requests).collect();
        assert_eq!(
            requests,
            vec![0, 0, 1],
            "only what was used since the retry counts"
        );
        let everything: i64 = office
            .db
            .value(
                "SELECT sum(requests) FROM attempts WHERE task_id = ?",
                &[&a.id],
            )
            .unwrap()
            .expect("attempts exist");
        assert_eq!(everything, 27, "what was used before is still known");
    })
    .await;
}

#[tokio::test]
async fn test_a_delegated_task_never_gets_more() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let cases: Vec<(Option<i64>, Option<i64>, Option<i64>)> = vec![
            (None, None, None),
            (None, Some(5000), Some(5000)),
            (Some(5000), None, Some(5000)),
            (Some(5000), Some(9000), Some(5000)),
        ];
        for (parent, child, result) in cases {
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
                StartOptions::new().task("a", json!({"budget": {"max_tokens": parent}})),
            )
            .await;
            let tasks = office.store.tasks(None, &[]).unwrap();
            assert_eq!(tasks.len(), 1);
            let task = tasks[0].clone();
            let contract: TaskContract = serde_json::from_value(json!({
                "objective": "x",
                "permitted_paths": ["a.py"],
                "budget": {"max_tokens": child},
            }))
            .expect("valid contract");
            let made = office
                .store
                .delegate(&task.id, &contract, "d", "ada", None)
                .unwrap();
            assert_eq!(
                made.contract.budget.max_tokens,
                result,
                "parent={parent:?} child={child:?}"
            );
        }
    })
    .await;
}
