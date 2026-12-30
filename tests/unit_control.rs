mod common;

use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use ai_council::config::Settings;
use ai_council::control::{Control, ControlError, page};
use ai_council::db::Database;
use ai_council::models::{DataPolicy, Job, JobState, MessageType, TaskState as S};
use ai_council::orchestrator::delivery::NotPossible;
use ai_council::orchestrator::office::{KILL, PAUSED, is_open, wake_socket};
use ai_council::orchestrator::providers::Providers;
use ai_council::orchestrator::store::{StoreError, TaskFields, TaskStore};
use ai_council::workspace::Workspaces;
use common::base;
use tempfile::TempDir;
use tokio::task::LocalSet;

static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

/// Who git takes the person for, whoever runs the tests (tests/conftest.py).
fn ensure_person() {
    PERSON_CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        // SAFETY: called before any git command in this test binary.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
            // Let the test see whether a push keeps the person's own setting.
            std::env::set_var("GIT_TERMINAL_PROMPT", "1");
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

struct Fixture {
    _root: TempDir,
    _db_folder: TempDir,
    settings: Rc<Settings>,
    db: Rc<Database>,
    store: TaskStore,
    control: Control,
}

fn fixture() -> Fixture {
    let (root, settings) = base::settings_fixture();
    let settings = Rc::new(settings);
    let (db_folder, db) = base::db();
    let store = base::store(&db);
    let control = Control::new(Rc::clone(&settings), Rc::clone(&db));
    Fixture {
        _root: root,
        _db_folder: db_folder,
        settings,
        db,
        store,
        control,
    }
}

fn add_task(f: &Fixture, job: &Job, name: &str) -> String {
    base::add(&f.store, job, &[name], &[])
        .expect("add task")[name]
        .clone()
}

fn listen(settings: &Settings) -> UnixDatagram {
    fs::create_dir_all(settings.root.join("state")).expect("create state folder");
    let listener = UnixDatagram::bind(wake_socket(settings)).expect("bind wake socket");
    listener
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("read timeout");
    listener
}

fn wake_text(listener: &UnixDatagram) -> String {
    let mut buffer = [0u8; 16];
    let count = listener.recv(&mut buffer).expect("receive wake");
    String::from_utf8_lossy(&buffer[..count]).into_owned()
}

fn not_possible(error: ControlError) -> String {
    match error {
        ControlError::NotPossible(NotPossible(message)) => message,
        other => panic!("expected NotPossible, got {other:?}"),
    }
}

// -- pause and resume -----------------------------------------------------------------------------------------

#[test]
fn test_pause_and_resume_change_the_flags_and_wake() {
    let f = fixture();
    let listener = listen(&f.settings);

    assert_eq!(
        f.control.pause(None).unwrap(),
        "No new turns are started; running ones end normally."
    );
    assert_eq!(f.db.flag(PAUSED).unwrap().as_deref(), Some("1"));
    assert_eq!(wake_text(&listener), "1");

    f.db.set_flag(KILL, Some("1")).unwrap();
    assert_eq!(f.control.resume(None).unwrap(), "Work goes on.");
    assert_eq!(f.db.flag(PAUSED).unwrap(), None);
    assert_eq!(f.db.flag(KILL).unwrap(), None);
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_pause_and_resume_one_provider() {
    let f = fixture();
    let listener = listen(&f.settings);
    let providers = Providers::new(Rc::clone(&f.db));

    assert_eq!(f.control.pause(Some("claude")).unwrap(), "claude is paused.");
    let status = providers.status("claude").unwrap();
    assert!(status.paused);
    assert_eq!(status.detail, "");
    assert_eq!(wake_text(&listener), "1");

    assert_eq!(
        f.control.resume(Some("claude")).unwrap(),
        "claude is in use again."
    );
    assert!(!providers.status("claude").unwrap().paused);
    assert_eq!(wake_text(&listener), "1");

    // An empty provider name means the whole office, as in Python's truthiness check.
    assert_eq!(
        f.control.pause(Some("")).unwrap(),
        "No new turns are started; running ones end normally."
    );
    assert_eq!(f.db.flag(PAUSED).unwrap().as_deref(), Some("1"));
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_unknown_provider_is_refused() {
    let f = fixture();
    for result in [
        f.control.pause(Some("missing")),
        f.control.resume(Some("missing")),
    ] {
        assert_eq!(
            not_possible(result.unwrap_err()),
            "unknown provider missing; there are fhnw, claude, codex"
        );
    }
    assert!(f.db.all("SELECT * FROM providers", &[]).unwrap().is_empty());
}

// -- the kill switch ------------------------------------------------------------------------------------------

#[tokio::test]
async fn test_stop_sets_the_kill_flag_without_a_running_office() {
    let f = fixture();
    assert!(!is_open(&f.settings));

    let said = f.control.stop().await.unwrap();
    assert_eq!(said, "Stopped. Nothing runs until you resume.");
    assert_eq!(f.db.flag(KILL).unwrap().as_deref(), Some("1"));
}

// -- approval, rejection and retry ----------------------------------------------------------------------------

#[test]
fn test_approve_and_reject_store_the_decision() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &["a", "b"], &[]).unwrap();
    for name in ["a", "b"] {
        f.store
            .transition(
                &ids[name],
                S::NeedsApproval,
                "",
                TaskFields::default(),
            )
            .unwrap();
    }
    let listener = listen(&f.settings);

    assert_eq!(f.control.approve(&ids["a"]).unwrap(), "Approved.");
    assert_eq!(
        f.db.flag(&format!("approval:{}", ids["a"]))
            .unwrap()
            .as_deref(),
        Some("approve")
    );
    assert_eq!(wake_text(&listener), "1");

    assert_eq!(f.control.reject(&ids["b"]).unwrap(), "Rejected.");
    assert_eq!(
        f.db.flag(&format!("approval:{}", ids["b"]))
            .unwrap()
            .as_deref(),
        Some("reject")
    );
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_approve_and_reject_refuse_wrong_states_and_unknown_tasks() {
    let f = fixture();
    let job = base::job(&f.store);
    let task = add_task(&f, &job, "a");

    for result in [f.control.approve(&task), f.control.reject(&task)] {
        assert_eq!(
            not_possible(result.unwrap_err()),
            format!("{task} is READY, not NEEDS_APPROVAL")
        );
    }
    assert_eq!(f.db.flag(&format!("approval:{task}")).unwrap(), None);

    let error = f.control.approve("t-missing").unwrap_err();
    assert!(
        matches!(error, ControlError::Store(StoreError::NotFound(ref message))
            if message == "no such task: t-missing"),
        "unexpected error {error:?}"
    );
}

#[test]
fn test_retry_starts_over_a_task_that_needs_help() {
    let f = fixture();
    let job = base::job(&f.store);
    let task = add_task(&f, &job, "a");
    let listener = listen(&f.settings);

    assert_eq!(
        not_possible(f.control.retry(&task).unwrap_err()),
        format!("{task} is READY, not NEEDS_HELP")
    );
    assert_eq!(f.store.get(&task).unwrap().state, S::Ready);

    let attempt = f
        .store
        .claim(&task, "ada", "fhnw", "me", 60.0)
        .unwrap()
        .expect("claimed");
    assert!(!attempt.is_empty());
    f.store
        .transition(&task, S::NeedsHelp, "gave up", TaskFields::default())
        .unwrap();

    assert_eq!(f.control.retry(&task).unwrap(), "It will be tried again.");
    let retried = f.store.get(&task).unwrap();
    assert_eq!(retried.state, S::Ready);
    assert_eq!(retried.reason, "tried again by a person");
    assert_eq!(retried.attempts, 0);
    assert_eq!(retried.spent_before, 1);
    assert_eq!(retried.interruptions, 0);
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_retry_refuses_unknown_tasks() {
    let f = fixture();
    let error = f.control.retry("t-missing").unwrap_err();
    assert!(
        matches!(error, ControlError::Store(StoreError::NotFound(ref message))
            if message == "no such task: t-missing"),
        "unexpected error {error:?}"
    );
}

// -- cancelling -----------------------------------------------------------------------------------------------

#[test]
fn test_cancel_a_whole_job_and_a_single_task() {
    let f = fixture();
    let job = base::job(&f.store);
    let ids = base::add(&f.store, &job, &["a", "b"], &[]).unwrap();
    let listener = listen(&f.settings);

    assert_eq!(f.control.cancel(&job.id).unwrap(), "Cancelled.");
    assert_eq!(f.store.job(&job.id).unwrap().state, JobState::Cancelled);
    for name in ["a", "b"] {
        let task = f.store.get(&ids[name]).unwrap();
        assert_eq!(task.state, S::Cancelled);
        assert_eq!(task.reason, "cancelled by a person");
    }
    assert_eq!(wake_text(&listener), "1");

    let other = base::job(&f.store);
    let task = add_task(&f, &other, "a");
    assert_eq!(f.control.cancel(&task).unwrap(), "Cancelled.");
    let cancelled = f.store.get(&task).unwrap();
    assert_eq!(cancelled.state, S::Cancelled);
    assert_eq!(cancelled.reason, "cancelled by a person");
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_cancel_refuses_unknown_jobs_and_tasks() {
    let f = fixture();
    let error = f.control.cancel("j-missing").unwrap_err();
    assert!(
        matches!(error, ControlError::Store(StoreError::NotFound(ref message))
            if message == "no such job: j-missing"),
        "unexpected error {error:?}"
    );
    let error = f.control.cancel("t-missing").unwrap_err();
    assert!(
        matches!(error, ControlError::Store(StoreError::NotFound(ref message))
            if message == "no such task: t-missing"),
        "unexpected error {error:?}"
    );
}

// -- sending a message ----------------------------------------------------------------------------------------

#[test]
fn test_send_stores_a_message_from_the_person_and_wakes() {
    let f = fixture();
    let job = base::job(&f.store);
    let task = add_task(&f, &job, "a");
    let listener = listen(&f.settings);

    let sent = f
        .control
        .send(&task, "ada", "here is a finding", None, None)
        .unwrap();
    assert_eq!(sent.sender, "human");
    assert_eq!(sent.recipient, "ada");
    assert_eq!(sent.job_id, job.id);
    assert_eq!(sent.task_id, task);
    assert_eq!(sent.r#type, MessageType::Finding);
    assert_eq!(sent.body, "here is a finding");
    assert_eq!(sent.reply_to, None);
    assert_eq!(wake_text(&listener), "1");

    let question = f
        .control
        .send(&task, "grace", "why?", Some(MessageType::Question), None)
        .unwrap();
    let answer = f
        .control
        .send(
            &task,
            "grace",
            "because",
            Some(MessageType::Answer),
            Some(&question.id),
        )
        .unwrap();
    assert_eq!(answer.r#type, MessageType::Answer);
    assert_eq!(answer.reply_to.as_deref(), Some(question.id.as_str()));
    assert_eq!(answer.thread_id, question.thread_id);
    assert_eq!(wake_text(&listener), "1");
}

#[test]
fn test_send_refuses_unknown_tasks_and_recipients() {
    let f = fixture();
    let job = base::job(&f.store);
    let task = add_task(&f, &job, "a");

    let error = f
        .control
        .send("t-missing", "ada", "hello", None, None)
        .unwrap_err();
    assert!(
        matches!(error, ControlError::Store(StoreError::NotFound(ref message))
            if message == "no such task: t-missing"),
        "unexpected error {error:?}"
    );

    let error = f
        .control
        .send(&task, "nobody", "hello", None, None)
        .unwrap_err();
    assert!(
        matches!(error, ControlError::Mailbox(_)),
        "unexpected error {error:?}"
    );
}

// -- where the pull request is opened -------------------------------------------------------------------------

#[test]
fn test_where_the_pull_request_is_opened() {
    assert_eq!(
        page("git@github.com:lea/fork.git", "feat/a#1"),
        "https://github.com/lea/fork/pull/new/feat/a%231"
    );
    for address in [
        "https://lea:pw@github.com/lea/fork",
        "ssh://git@ssh.github.com:443/lea/fork.git",
    ] {
        assert_eq!(
            page(address, "feat/a"),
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
        assert_eq!(
            page(address, "feat/a"),
            "the web page of your git server"
        );
    }
}

// -- delivering and pushing -----------------------------------------------------------------------------------

struct DeliveryEnv {
    _settings_root: TempDir,
    settings: Rc<Settings>,
    _db_folder: TempDir,
    db: Rc<Database>,
    store: TaskStore,
    _source_folder: TempDir,
    source: PathBuf,
    base: String,
    job: Job,
}

fn prepare_delivery() -> DeliveryEnv {
    ensure_person();
    let (settings_root, settings) = base::settings_fixture();
    let settings = Rc::new(settings);
    let (db_folder, db) = base::db();
    let store = base::store(&db);
    let source_folder = tempfile::tempdir().expect("source folder");
    let source = base::init_repo(
        &source_folder.path().join("source"),
        &[("app.py", "x = 1\n")],
    );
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
    DeliveryEnv {
        _settings_root: settings_root,
        settings,
        _db_folder: db_folder,
        db,
        store,
        _source_folder: source_folder,
        source,
        base,
        job,
    }
}

async fn finished_job(env: &DeliveryEnv) -> String {
    let ids = base::add(
        &env.store,
        &env.job,
        &[],
        &[("a", serde_json::json!({"title": "Add discount codes", "kind": "implement"}))],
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
            S::Validating,
            "",
            TaskFields {
                lease_owner: Some(Some("me".to_string())),
                lease_expires: Some(Some(9e12)),
                ..Default::default()
            },
        )
        .unwrap();
    env.store
        .transition(&task, S::Completed, "", TaskFields::default())
        .unwrap();
    let ws = Workspaces::new(env.settings.worktrees());
    ws.create(&env.job.id, &env.source).await.unwrap();
    let tree = ws.tree(&env.job.id, "integration");
    fs::write(tree.join("codes.py"), "codes = {}\n").unwrap();
    base::git(&tree, &["add", "-A"]);
    base::git(&tree, &["commit", "-qm", "Add discount codes"]);
    let commit = ws.head(&env.job.id, None).await.unwrap();
    env.store
        .set_job_state(&env.job.id, JobState::Finished)
        .unwrap();
    commit
}

fn init_bare(folder: &Path) {
    let output = Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(folder)
        .output()
        .expect("run git init --bare");
    assert!(
        output.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn test_deliver_adds_the_branch_and_writes_the_pull_request_text() {
    local(async {
        let env = prepare_delivery();
        let commit = finished_job(&env).await;
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));

        let said = control.deliver(&env.job.id, None, None).await.unwrap();
        let text = env
            .settings
            .artifacts()
            .join(&env.job.id)
            .join("pull-request.md");
        assert_eq!(
            said,
            format!(
                "The result is the branch feat/add-discount-codes in {}.\nText for the pull request: {}",
                env.source.display(),
                text.display()
            )
        );
        assert_eq!(
            base::git(
                &env.source,
                &["rev-parse", "refs/heads/feat/add-discount-codes"]
            ),
            commit
        );
        assert_eq!(base::git(&env.source, &["rev-parse", "main"]), env.base);
        assert!(text.exists());

        let error = control
            .deliver(&env.job.id, None, None)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("already has a branch feat/add-discount-codes"),
            "unexpected error {error}"
        );
    })
    .await;
}

#[tokio::test]
async fn test_deliver_refuses_a_job_that_is_not_finished() {
    local(async {
        let env = prepare_delivery();
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));
        let error = control
            .deliver(&env.job.id, None, None)
            .await
            .unwrap_err();
        assert_eq!(
            not_possible(error),
            format!(
                "{} is ACTIVE; only the result of a finished job can be delivered",
                env.job.id
            )
        );
    })
    .await;
}

#[tokio::test]
async fn test_deliver_push_sends_only_the_new_branch_to_a_local_bare_origin_without_hooks() {
    local(async {
        let env = prepare_delivery();
        let remote_folder = tempfile::tempdir().expect("remote folder");
        let remote = remote_folder.path().join("remote.git");
        init_bare(&remote);
        base::git(
            &env.source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let hook = env.source.join(".git").join("hooks").join("pre-push");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        base::git(&env.source, &["config", "push.followTags", "true"]);
        base::git(
            &env.source,
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "tag",
                "-a",
                "private",
                "-m",
                "not for others",
            ],
        );

        let commit = finished_job(&env).await;
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));
        let said = control
            .deliver(&env.job.id, None, Some(true))
            .await
            .unwrap();
        let text = env
            .settings
            .artifacts()
            .join(&env.job.id)
            .join("pull-request.md");
        assert_eq!(
            said,
            format!(
                "The result is the branch feat/add-discount-codes in {}.\nText for the pull request: {}\nPushed to origin. Open the pull request: the web page of your git server",
                env.source.display(),
                text.display()
            )
        );
        let refs = base::git(
            &remote,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );
        assert_eq!(refs, format!("{commit} refs/heads/feat/add-discount-codes"));

        // Sending the same result again is fine: origin already has exactly this commit.
        let again = control
            .deliver(&env.job.id, None, Some(true))
            .await
            .unwrap();
        assert!(again.ends_with(
            "Pushed to origin. Open the pull request: the web page of your git server"
        ));
        assert_eq!(
            base::git(
                &remote,
                &["for-each-ref", "--format=%(objectname) %(refname)"]
            ),
            refs
        );
    })
    .await;
}

#[tokio::test]
async fn test_deliver_push_keeps_the_persons_login_environment() {
    local(async {
        let env = prepare_delivery();
        let remote_folder = tempfile::tempdir().expect("remote folder");
        let remote = remote_folder.path().join("remote.git");
        init_bare(&remote);
        base::git(
            &env.source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let seen = remote_folder.path().join("prompt");
        let hook = remote.join("hooks").join("pre-receive");
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{GIT_TERMINAL_PROMPT-unset}}\" > '{}'\n",
                seen.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

        let _commit = finished_job(&env).await;
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));
        control
            .deliver(&env.job.id, None, Some(true))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&seen).unwrap(), "1");
    })
    .await;
}

#[tokio::test]
async fn test_deliver_push_refuses_to_overwrite_a_branch_that_already_exists_on_origin() {
    local(async {
        let env = prepare_delivery();
        let remote_folder = tempfile::tempdir().expect("remote folder");
        let remote = remote_folder.path().join("remote.git");
        init_bare(&remote);
        base::git(
            &env.source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        base::git(
            &env.source,
            &[
                "push",
                "-q",
                "origin",
                "main:refs/heads/feat/add-discount-codes",
            ],
        );
        let before = base::git(
            &remote,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );
        assert_eq!(
            before,
            format!("{} refs/heads/feat/add-discount-codes", env.base)
        );

        let _commit = finished_job(&env).await;
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));
        let error = control
            .deliver(&env.job.id, None, Some(true))
            .await
            .unwrap_err();
        let message = not_possible(error);
        assert!(
            message.starts_with(
                "the branch feat/add-discount-codes is there, but could not be pushed: "
            ),
            "unexpected message {message}"
        );
        assert_eq!(
            base::git(
                &remote,
                &["for-each-ref", "--format=%(objectname) %(refname)"]
            ),
            before
        );
    })
    .await;
}

#[tokio::test]
async fn test_deliver_push_refuses_without_an_origin_remote() {
    local(async {
        let env = prepare_delivery();
        let commit = finished_job(&env).await;
        let control = Control::new(Rc::clone(&env.settings), Rc::clone(&env.db));
        let error = control
            .deliver(&env.job.id, None, Some(true))
            .await
            .unwrap_err();
        assert_eq!(
            not_possible(error),
            "the branch feat/add-discount-codes is there, but could not be pushed: there is no remote `origin`"
        );
        assert_eq!(
            base::git(
                &env.source,
                &["rev-parse", "refs/heads/feat/add-discount-codes"]
            ),
            commit
        );
    })
    .await;
}
