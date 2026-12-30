mod common;

use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use ai_council::config::Settings;
use ai_council::db::Database;
use ai_council::models::{DataPolicy, Job, JobState, TaskState, now};
use ai_council::orchestrator::delivery::{
    DeliveryError, NotPossible, agree, deliver, due, keep, outcome,
};
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use ai_council::orchestrator::tidy::tidy_up;
use ai_council::workspace::Workspaces;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::LocalSet;

use common::base;

static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

/// Who git takes the person for, whoever runs the tests (tests/conftest.py).
fn ensure_person() {
    PERSON_CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

struct Env {
    _settings_root: TempDir,
    settings: Settings,
    _db_folder: TempDir,
    db: Rc<Database>,
    store: TaskStore,
    _source_folder: TempDir,
    source: PathBuf,
    base: String,
    job: Job,
    ws: Workspaces,
}

fn prepare() -> Env {
    ensure_person();
    let (settings_root, settings) = base::settings_fixture();
    let (db_folder, db) = base::db();
    let store = base::store(&db);
    let source_folder = tempfile::tempdir().expect("source folder");
    let source = base::init_repo(&source_folder.path().join("source"), &[("app.py", "x = 1\n")]);
    let base = base::git(&source, &["rev-parse", "HEAD"]);
    let mut job = base::make_job(
        &store,
        DataPolicy::ExternalAllowed,
        true,
        source.to_str().expect("source path"),
    );
    job.base_commit = base.clone();
    job.objective = "Add discount codes".to_string();
    db.execute(
        "UPDATE jobs SET base_commit = ?, objective = ? WHERE id = ?",
        &[&base, &job.objective, &job.id],
    )
    .unwrap();
    let job = store.job(&job.id).unwrap();
    let ws = Workspaces::new(settings.worktrees());
    Env {
        _settings_root: settings_root,
        settings,
        _db_folder: db_folder,
        db,
        store,
        _source_folder: source_folder,
        source,
        base,
        job,
        ws,
    }
}

fn completed_task(env: &Env, objective: &str) -> String {
    let ids = base::add(
        &env.store,
        &env.job,
        &[],
        &[("a", json!({"title": objective, "kind": "implement"}))],
    )
    .unwrap();
    let task = ids["a"].clone();
    env.store
        .claim(&task, "ada", "fhnw", "me", 60.0)
        .unwrap()
        .expect("task claimed");
    env.store
        .transition(
            &task,
            TaskState::Validating,
            "",
            TaskFields {
                lease_owner: Some(Some("me".to_string())),
                lease_expires: Some(Some(9e12)),
                ..Default::default()
            },
        )
        .unwrap();
    env.store
        .transition(&task, TaskState::Completed, "", TaskFields::default())
        .unwrap();
    task
}

fn not_possible(error: DeliveryError) -> String {
    match error {
        DeliveryError::NotPossible(NotPossible(message)) => message,
        other => panic!("expected NotPossible, got {other:?}"),
    }
}

#[tokio::test]
async fn test_delivery_adds_branch_writes_event_and_pull_request_text() {
    local(async {
        let env = prepare();
        completed_task(&env, "Add discount codes");
        env.ws.create(&env.job.id, &env.source).await.unwrap();
        let tree = env.ws.tree(&env.job.id, "integration");
        fs::write(tree.join("codes.py"), "codes = {}\n").unwrap();
        base::git(&tree, &["add", "-A"]);
        base::git(&tree, &["commit", "-qm", "Add discount codes"]);
        let commit = env.ws.head(&env.job.id, None).await.unwrap();
        env.store
            .set_job_state(&env.job.id, JobState::Finished)
            .unwrap();

        let result = deliver(&env.settings, &env.db, &env.job.id, None, None)
            .await
            .unwrap();
        let text_path = env
            .settings
            .artifacts()
            .join(&env.job.id)
            .join("pull-request.md");
        assert_eq!(result.source, PathBuf::from(&env.job.source_repo));
        assert_eq!(result.branch, "feat/add-discount-codes");
        assert_eq!(result.commit, commit);
        assert_eq!(result.text, text_path);
        assert_eq!(
            result.to_string(),
            format!(
                "The result is the branch feat/add-discount-codes in {}.\nText for the pull request: {}",
                env.source.display(),
                text_path.display()
            )
        );
        assert_eq!(
            fs::read_to_string(&text_path).unwrap(),
            "# feat: add discount codes\n\nAdd discount codes\n\n## Changes\n\n- feat: add discount codes\n"
        );

        let refs = base::git(
            &env.source,
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname:short)",
                "refs/heads/feat",
            ],
        );
        assert_eq!(refs, format!("{commit} feat/add-discount-codes"));
        assert_eq!(base::git(&env.source, &["rev-parse", "main"]), env.base);
        assert_eq!(base::git(&env.source, &["rev-parse", "HEAD"]), env.base);

        let row = env
            .db
            .one(
                "SELECT job_id, data FROM events WHERE kind = 'job.delivered' ORDER BY seq LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("job.delivered event");
        assert_eq!(row.get::<String>("job_id"), env.job.id);
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(data, json!({"branch": "feat/add-discount-codes"}));
        assert_eq!(
            outcome(&env.db, &env.job.id).unwrap(),
            format!(
                "The result is the branch feat/add-discount-codes in {}.",
                env.source.display()
            )
        );

        let again = deliver(
            &env.settings,
            &env.db,
            &env.job.id,
            Some("feat/add-discount-codes"),
            Some(true),
        )
        .await
        .unwrap();
        assert_eq!(again.commit, commit);
        assert_eq!(
            base::git(
                &env.source,
                &[
                    "for-each-ref",
                    "--format=%(objectname) %(refname:short)",
                    "refs/heads/feat",
                ],
            ),
            refs
        );
    })
    .await;
}

#[tokio::test]
async fn test_nothing_is_delivered_before_the_job_is_finished() {
    local(async {
        let env = prepare();
        let error = deliver(&env.settings, &env.db, &env.job.id, None, None)
            .await
            .unwrap_err();
        assert_eq!(
            not_possible(error),
            format!(
                "{} is ACTIVE; only the result of a finished job can be delivered",
                env.job.id
            )
        );
        let refs = base::git(
            &env.source,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/feat"],
        );
        assert_eq!(refs, "");
    })
    .await;
}

#[tokio::test]
async fn test_undelivered_result_is_never_tidied() {
    local(async {
        let env = prepare();
        completed_task(&env, "Add discount codes");
        env.ws.create(&env.job.id, &env.source).await.unwrap();
        let tree = env.ws.tree(&env.job.id, "integration");
        fs::write(tree.join("codes.py"), "codes = {}\n").unwrap();
        base::git(&tree, &["add", "-A"]);
        base::git(&tree, &["commit", "-qm", "Add discount codes"]);
        env.store
            .set_job_state(&env.job.id, JobState::Finished)
            .unwrap();
        let old = now() - 10.0 * 86400.0;
        env.db
            .execute(
                "UPDATE events SET at = ? WHERE job_id = ?",
                &[&old, &env.job.id],
            )
            .unwrap();
        let done = tidy_up(
            &env.db,
            &env.settings.worktrees(),
            &env.settings.homes(),
            now() - 5.0 * 86400.0,
        )
        .unwrap();
        assert_eq!(done, Vec::<String>::new());
        assert!(env.ws.repo(&env.job.id).exists());
        assert_eq!(
            env.ws.commits(&env.job.id, &env.base).await.unwrap(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn test_delivery_refuses_when_clone_was_removed() {
    local(async {
        let env = prepare();
        env.store
            .set_job_state(&env.job.id, JobState::Finished)
            .unwrap();
        let error = deliver(&env.settings, &env.db, &env.job.id, None, None)
            .await
            .unwrap_err();
        assert_eq!(
            not_possible(error),
            format!(
                "the clone of {} was removed, because the job was over long ago",
                env.job.id
            )
        );
    })
    .await;
}

#[tokio::test]
async fn test_delivery_refuses_when_job_changed_nothing() {
    local(async {
        let env = prepare();
        env.ws.create(&env.job.id, &env.source).await.unwrap();
        env.store
            .set_job_state(&env.job.id, JobState::Finished)
            .unwrap();
        let error = deliver(&env.settings, &env.db, &env.job.id, None, None)
            .await
            .unwrap_err();
        assert_eq!(not_possible(error), format!("{} changed nothing", env.job.id));
    })
    .await;
}

#[tokio::test]
async fn test_incomplete_result_waits_for_the_person() {
    local(async {
        let env = prepare();
        base::add(&env.store, &env.job, &["a"], &[]).unwrap();
        env.store
            .set_job_state(&env.job.id, JobState::Finished)
            .unwrap();
        agree(&env.db, &env.job.id).unwrap();
        assert_eq!(due(&env.db).unwrap(), vec![env.job.id.clone()]);
        keep(&env.settings, &env.db, &env.job.id).await.unwrap();
        assert!(due(&env.db).unwrap().is_empty());
        let text = outcome(&env.db, &env.job.id).unwrap();
        assert!(text.contains("not everything was done"), "{text}");
        assert!(text.contains(&format!("ai-council deliver {}", env.job.id)), "{text}");
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'job.undelivered' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("job.undelivered event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert!(
            data["text"]
                .as_str()
                .is_some_and(|said| said.starts_with("not everything was done: ")),
            "{data}"
        );
    })
    .await;
}
