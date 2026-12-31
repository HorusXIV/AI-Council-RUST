mod common;

use std::future::Future;
use std::sync::{LazyLock, OnceLock};

use ai_council::models::{DataPolicy, TaskKind, TaskState as S};
use ai_council::workspace::Workspaces;
use common::base;
use common::fake_office::{
    behave, settings, settle, shipped, source, start, write, Behave, StartOptions, TestOffice,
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

fn mode_behave() -> Behave {
    behave(|turn, _office| async move {
        if turn.task.contract.kind == TaskKind::Review {
            return Ok(serde_json::to_string(&json!({"verdict": "approve"}))
                .unwrap()
                .into());
        }
        write(&turn, "a.py", "x\n");
        Ok("".into())
    })
}

fn reviewers(office: &TestOffice) -> Vec<String> {
    let mut found = Vec::new();
    for provider in ["fhnw", "claude", "codex"] {
        let Some(fake) = office.fakes.get(provider) else {
            continue;
        };
        for turn in fake.turns().iter() {
            if turn.task.contract.kind == TaskKind::Review {
                found.push(
                    office
                        .settings
                        .reach(&turn.agent.id)
                        .as_str()
                        .to_string(),
                );
            }
        }
    }
    found
}

#[tokio::test]
async fn test_who_looks_at_a_change() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let cases: Vec<(&str, &str, Vec<&str>, S)> = vec![
            ("economy", "low", vec![], S::Completed),
            ("economy", "medium", vec!["fhnw"], S::Completed),
            ("economy", "high", vec!["external"], S::Completed),
            ("balanced", "low", vec![], S::Completed),
            ("balanced", "medium", vec!["fhnw"], S::Completed),
            ("balanced", "high", vec!["external"], S::Completed),
            ("quality", "low", vec!["fhnw"], S::Completed),
            ("quality", "medium", vec!["external"], S::Completed),
            ("quality", "high", vec!["external"], S::NeedsApproval),
            ("removed", "low", vec!["external"], S::Completed),
            ("removed", "high", vec!["external"], S::NeedsApproval),
        ];
        for (mode, risk, reviews, state) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let office = start(
                &config,
                &src,
                mode_behave(),
                StartOptions::new()
                    .mode(mode)
                    .task("a", json!({"risk": risk})),
            )
            .await;
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap();
            let expected: Vec<String> = reviews.into_iter().map(str::to_string).collect();
            assert_eq!(
                (a.state, reviewers(&office)),
                (state, expected),
                "mode={mode} risk={risk}"
            );
            assert_eq!(
                office.integration("a.py").is_some(),
                state == S::Completed,
                "mode={mode} risk={risk}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_no_mode_shows_a_change_to_somebody_who_may_not_see_it() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for mode in ["economy", "quality"] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let office = start(
                &config,
                &src,
                mode_behave(),
                StartOptions::new()
                    .mode(mode)
                    .policy(DataPolicy::LocalOnly)
                    .task("a", json!({"risk": "high"})),
            )
            .await;
            let ended = settle(&office).await;
            assert_eq!(ended.get("a").unwrap().state, S::NeedsApproval, "mode={mode}");
            assert!(reviewers(&office).is_empty(), "mode={mode}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_reviewer_signs_only_what_it_has_seen() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for changed in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let office = start(
                &config,
                &src,
                mode_behave(),
                StartOptions::new()
                    .mode("quality")
                    .github(true)
                    .task("a", json!({"risk": "high"})),
            )
            .await;
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap().clone();
            if changed {
                let flag = format!("reviewed:{}", a.id);
                let reviewed = office.db.flag(&flag).unwrap().expect("reviewed flag");
                let commit = a.commit.clone().expect("validated commit");
                let replaced = reviewed.replace(&commit, &"f".repeat(64));
                office.db.set_flag(&flag, Some(&replaced)).unwrap();
            }
            office
                .db
                .set_flag(&format!("approval:{}", a.id), Some("approve"))
                .unwrap();
            let ended = settle(&office).await;
            assert_eq!(ended.get("a").unwrap().state, S::Completed);
            let branch = Workspaces::branch(&office.job.id, None);
            let repo = office.workspaces.repo(&office.job.id);
            let said = base::git(&repo, &["log", "--format=%B", &branch]);
            assert_eq!(said.contains("Reviewed-by"), !changed, "changed={changed}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_whether_a_senior_helps() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for (mode, advised) in [("economy", false), ("balanced", true), ("quality", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let script = behave(|turn, _office| async move {
                if turn.task.contract.kind == TaskKind::Advice {
                    return Ok(serde_json::to_string(
                        &json!({"advice": "ask a person", "needs_person": true}),
                    )
                    .unwrap()
                    .into());
                }
                write(&turn, "AGENTS.md", "changed\n");
                Ok("".into())
            });
            let office = start(
                &config,
                &src,
                script,
                StartOptions::new()
                    .mode(mode)
                    .task("a", json!({"risk": "low"})),
            )
            .await;
            let ended = settle(&office).await;
            assert_eq!(ended.get("a").unwrap().state, S::NeedsHelp, "mode={mode}");
            let completed = !office
                .store
                .tasks(Some(&office.job.id), &[S::Completed])
                .unwrap()
                .is_empty();
            assert_eq!(completed, advised, "mode={mode}");
        }
    })
    .await;
}
