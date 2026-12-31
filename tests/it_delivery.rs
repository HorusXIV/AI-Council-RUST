mod common;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::orchestrator::delivery::{
    self, DeliveryError, NotPossible,
};
use ai_council::models::{JobState, TaskState as S};
use common::base;
use common::fake_office::{
    behave, settings, settle, source, start, until, write, Answer, Behave, StartOptions,
    TestOffice, TestSettings,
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

fn branches(source: &Path) -> BTreeMap<String, String> {
    let text = base::git(
        source,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads/feat",
        ],
    );
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut parts = line.split_whitespace();
            (
                parts.next().unwrap_or("").to_string(),
                parts.next().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn said(office: &TestOffice, kind: &str) -> Vec<Value> {
    office
        .db
        .all(
            "SELECT data FROM events WHERE kind = ? ORDER BY seq",
            &[&kind],
        )
        .expect("events")
        .iter()
        .map(|row| {
            let text: String = row.get("data");
            serde_json::from_str(&text).expect("event data")
        })
        .collect()
}

async fn ended(office: &Rc<TestOffice>) -> String {
    settle(office).await;
    until(
        || {
            delivery::due(&office.db)
                .map(|found| found.is_empty())
                .unwrap_or(false)
                && office.office.following.borrow().is_empty()
        },
        8.0,
    )
    .await;
    office.job.id.clone()
}

async fn begin(
    config: &TestSettings,
    src: &Path,
    behave_fn: Behave,
    agreed: bool,
    tasks: Vec<(&str, Value)>,
) -> Rc<TestOffice> {
    let mut options = StartOptions::new();
    if tasks.is_empty() {
        options = options.task("a", json!({"objective": "Add discount codes"}));
    } else {
        for (key, value) in tasks {
            options = options.task(key, value);
        }
    }
    let office = start(config, src, behave_fn, options).await;
    if agreed {
        delivery::agree(&office.db, &office.job.id).expect("agree");
    }
    office
}

fn default_behave() -> Behave {
    behave(|turn, _office| async move {
        write(&turn, "codes.py", "x\n");
        Ok(Answer::from(""))
    })
}

#[tokio::test]
async fn test_the_result_is_there_when_the_job_is_finished() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for agreed in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let config = settings();
            let office = begin(&config, &src, default_behave(), agreed, Vec::new()).await;
            let job = ended(&office).await;
            let found = branches(&src);
            let events = said(&office, "job.delivered");
            assert_eq!(found.len() == 1, agreed);
            assert_eq!(agreed, events.len() == 1);
            let branch = found.keys().next().cloned().unwrap_or_default();
            let expected = format!("The result is the branch {branch}");
            assert_eq!(delivery::outcome(&office.db, &job).unwrap().contains(&expected), agreed);
        }
    })
    .await;
}

#[tokio::test]
async fn test_nothing_is_delivered_before_the_job_is_finished() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let office = begin(&config, &src, default_behave(), false, Vec::new()).await;
        assert!(delivery::due(&office.db).unwrap().is_empty());
        let error = delivery::deliver(&config, &office.db, &office.job.id, None, None)
            .await
            .unwrap_err();
        let message = match error {
            DeliveryError::NotPossible(NotPossible(message)) => message,
            other => panic!("expected NotPossible, got {other:?}"),
        };
        assert!(message.contains("ACTIVE"), "{message}");
        assert!(branches(&src).is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_after_a_crash_there_is_still_only_one_branch() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let office = begin(&config, &src, default_behave(), true, Vec::new()).await;
        let job = ended(&office).await;
        let before = branches(&src);
        delivery::agree(&office.db, &job).unwrap();
        delivery::keep(&office.settings, &office.db, &job).await.unwrap();
        assert_eq!(branches(&src), before);
        assert_eq!(said(&office, "job.delivered").len(), 2);
        assert!(said(&office, "job.undelivered").is_empty());
        assert!(delivery::due(&office.db).unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_branch_of_the_person_stays_as_it_is() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let office = begin(&config, &src, default_behave(), true, Vec::new()).await;
        let name = "feat/o";
        base::git(&src, &["branch", name]);
        let mine = branches(&src);
        let job = ended(&office).await;
        let mut found = branches(&src);
        let short: String = job.chars().rev().take(6).collect::<String>().chars().rev().collect();
        let ours = found
            .remove(&format!("{name}-{short}"))
            .expect("delivered branch with short id");
        assert_ne!(ours, mine[name]);
        assert_eq!(found, mine);
    })
    .await;
}

#[tokio::test]
async fn test_an_incomplete_result_waits_for_the_person() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let office = begin(
            &config,
            &src,
            default_behave(),
            true,
            vec![
                ("a", json!({"objective": "Add codes"})),
                ("b", json!({"objective": "Never", "deadline": 1.0})),
            ],
        )
        .await;
        let job = ended(&office).await;
        let states: std::collections::HashSet<_> = office
            .store
            .tasks(Some(&job), &[])
            .unwrap()
            .into_iter()
            .map(|task| task.state)
            .collect();
        let mut expected = std::collections::HashSet::new();
        expected.insert(S::Completed);
        expected.insert(S::Failed);
        assert_eq!(states, expected);
        assert!(branches(&src).is_empty());
        let text = delivery::outcome(&office.db, &job).unwrap();
        assert!(text.contains("not everything was done"), "{text}");
        assert!(text.contains(&format!("ai-council deliver {job}")), "{text}");
    })
    .await;
}

#[tokio::test]
async fn test_what_cannot_be_delivered_is_tried_only_once() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let config = settings();
        let tried = Rc::new(Cell::new(0usize));
        let count = Rc::clone(&tried);
        delivery::set_deliver_hook(Some(Rc::new(move |_settings, _db, _job, _branch, _again| {
            count.set(count.get() + 1);
            Err(DeliveryError::NotPossible(NotPossible("surprise".to_string())))
        })));
        let office = begin(&config, &src, default_behave(), true, Vec::new()).await;
        let job = ended(&office).await;
        delivery::set_deliver_hook(None);
        assert_eq!(tried.get(), 1);
        assert!(delivery::outcome(&office.db, &job).unwrap().contains("surprise"));
    })
    .await;
}
