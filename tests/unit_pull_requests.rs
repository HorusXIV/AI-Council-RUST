mod common;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use ai_council::config::Settings;
use ai_council::db::{Database, EventAt};
use ai_council::github::{Checks, Comment, GitHubError, Review};
use ai_council::mailbox::mailbox::Decisions;
use ai_council::models::{
    now, AgentDef, ChangeType, DataPolicy, Job, JobState, Level, Pull, PullState, Role, TaskKind,
    TaskState,
};
use ai_council::orchestrator::pull_requests::{
    _distinct, _required, _review, _temporary, describe, doing, GitHubApi, NeedsPerson, PullError,
    PullRequests, Pulls, MAX_FAILURES, MAX_ROUNDS, OVER,
};
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use ai_council::remote::Origin;
use ai_council::workspace::Workspaces;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::task::LocalSet;

use common::base;
use common::fake_github::{self, decision, FakePull, Hub, P, REPO};

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn complete_task(store: &TaskStore, task_id: &str, agent: &str, provider: &str) {
    let claimed = store
        .claim(task_id, agent, provider, "me", 60.0)
        .expect("claim task");
    assert!(claimed.is_some(), "task {task_id} is not ready");
    store
        .transition(
            task_id,
            TaskState::Validating,
            "",
            TaskFields {
                lease_owner: Some(Some("me".to_string())),
                lease_expires: Some(Some(9e12)),
                ..Default::default()
            },
        )
        .expect("start validation");
    store
        .transition(task_id, TaskState::Completed, "", TaskFields::default())
        .expect("finish task");
}

fn add_completed_task(env: &Env, title: &str, kind: &str) -> String {
    let ids = base::add(
        &env.store,
        &env.job,
        &[],
        &[("a", json!({"title": title, "kind": kind}))],
    )
    .expect("add task");
    let id = ids["a"].clone();
    complete_task(&env.store, &id, "ada", "fhnw");
    id
}

fn commit_files(env: &Env, files: &[(&str, &str)]) -> String {
    let tree = env.ws.tree(&env.job.id, "integration");
    for (name, content) in files {
        let path = tree.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create file folder");
        }
        fs::write(path, content).expect("write changed file");
    }
    base::git(&tree, &["add", "-A"]);
    base::git(&tree, &["commit", "-qm", "change"]);
    base::git(&tree, &["rev-parse", "HEAD"])
}

struct Env {
    _settings_root: TempDir,
    settings: Settings,
    _db_folder: TempDir,
    db: Rc<Database>,
    store: TaskStore,
    _source_folder: TempDir,
    source: PathBuf,
    github: PathBuf,
    job: Job,
    ws: Rc<Workspaces>,
    hub: Rc<Hub>,
    results: Rc<RefCell<HashMap<String, String>>>,
}

fn order_waiting(store: &TaskStore, job: &Job) -> String {
    base::add(store, job, &["waiting"], &[])
        .unwrap()
        .get("waiting")
        .cloned()
        .expect("waiting task")
}

async fn prepare_with_source(copilot: bool, github_named: bool, files: &[(&str, &str)]) -> Env {
    fake_github::ensure_config();
    let (settings_root, mut settings) = base::settings_fixture();
    settings.github.look_every = 0.05;
    settings.github.checks_appear_within = 0.2;
    let (db_folder, db) = base::db();
    let store = base::store(&db);
    let source_folder = tempfile::tempdir().expect("source folder");
    let source = base::init_repo(&source_folder.path().join("source"), files);
    let base = base::git(&source, &["rev-parse", "HEAD"]);
    let github = fake_github::shared(source_folder.path(), &source);
    let hub = Rc::new(Hub::new(github.clone()));
    let ws = Rc::new(Workspaces::new(settings.worktrees()));
    let job = base::make_job(
        &store,
        DataPolicy::ExternalAllowed,
        true,
        source.to_str().expect("source path"),
    );
    db.execute(
        "UPDATE jobs SET base_commit = ?, objective = ?, github = ?, copilot = ? WHERE id = ?",
        &[
            &base,
            &"Add codes".to_string(),
            &(github_named as i64),
            &(copilot as i64),
            &job.id,
        ],
    )
    .expect("update job");
    let job = store.job(&job.id).expect("load job");
    ws.create(&job.id, &source).await.expect("create workspace");
    Env {
        _settings_root: settings_root,
        settings,
        _db_folder: db_folder,
        db,
        store,
        _source_folder: source_folder,
        source,
        github,
        job,
        ws,
        hub,
        results: Rc::new(RefCell::new(HashMap::new())),
    }
}

async fn prepare_with(copilot: bool, github_named: bool) -> Env {
    prepare_with_source(
        copilot,
        github_named,
        &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")],
    )
    .await
}

async fn prepare() -> Env {
    prepare_with(false, false).await
}

fn pulls_with(
    env: &Env,
    seniors: impl Fn(&Job) -> Vec<AgentDef> + 'static,
) -> PullRequests {
    let decisions = Decisions::new(Rc::clone(&env.db), TaskStore::new(Rc::clone(&env.db)));
    let results = Rc::clone(&env.results);
    let settings = Rc::new(env.settings.clone());
    PullRequests::new(
        settings,
        TaskStore::new(Rc::clone(&env.db)),
        decisions,
        Rc::clone(&env.ws),
        Rc::clone(&env.hub),
        seniors,
        move |task_id| results.borrow().get(task_id).cloned().unwrap_or_default(),
    )
}

fn pulls(env: &Env) -> PullRequests {
    let settings = env.settings.clone();
    pulls_with(env, move |_job| {
        vec![settings.agents.get("codex").expect("codex").clone()]
    })
}

fn no_seniors(env: &Env) -> PullRequests {
    pulls_with(env, |_job| Vec::new())
}

fn add_pull(env: &Env, pulls: &PullRequests) {
    pulls
        .add(
            &env.job.id,
            Origin {
                repository: REPO.to_string(),
                base: "main".to_string(),
            },
        )
        .expect("add pull request");
}

fn set_result(env: &Env, task_id: &str, text: &str) {
    env.results
        .borrow_mut()
        .insert(task_id.to_string(), text.to_string());
}

fn signed(env: &Env, task_id: &str, agent: &str, name: &str, email: &str) {
    env.db
        .event(
            "task.signed",
            EventAt {
                job: Some(env.job.id.clone()),
                task: Some(task_id.to_string()),
                agent: Some(agent.to_string()),
            },
            json!({"name": name, "email": email}),
        )
        .expect("signed event");
}

/// A pull request already opened and waiting for a senior agent, with one completed task and a commit.
async fn open_to_judging(env: &Env, pulls: &PullRequests) -> Pull {
    add_completed_task(env, "Add codes", "implement");
    commit_files(env, &[("add.py", "codes = {}\n")]);
    add_pull(env, pulls);
    let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
    pulls.step(&mut pull).await.unwrap();
    assert_eq!(pull.state, PullState::Judging);
    pulls.get(&env.job.id).unwrap().unwrap()
}

/// Like `open_to_judging`, but the pull request is set to merging, as after an approval.
async fn merging(env: &Env, pulls: &PullRequests) -> Pull {
    let _ = open_to_judging(env, pulls).await;
    let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
    pulls
        .save(&mut pull, Some(PullState::Merging), "")
        .unwrap();
    pull
}

#[test]
fn test_doing() {
    assert_eq!(doing(P::Working, None), "is opened when the work is finished");
    assert_eq!(doing(P::Reviewing, None), "waits for Copilot");
    assert_eq!(
        doing(P::Judging, Some(1)),
        "waits for the decision of a senior agent"
    );
    assert_eq!(doing(P::Fixing, Some(1)), "is being corrected");
    assert_eq!(
        doing(P::Merging, Some(1)),
        "is approved and waits for the checks on GitHub"
    );
    assert_eq!(doing(P::Person, Some(1)), "needs you");
    assert_eq!(doing(P::Merged, Some(1)), "is merged");
    assert_eq!(doing(P::Closed, Some(1)), "is closed");
    assert_eq!(doing(P::Closed, None), "was not needed");
    assert_eq!(doing(P::Closed, Some(0)), "was not needed");
    assert_eq!(OVER, &[P::Merged, P::Closed]);
}

#[test]
fn test_pulls_store_read_and_save_all_fields() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let pulls = Pulls::new(Rc::clone(&db));
    assert!(pulls.get(&job.id).unwrap().is_none());
    pulls
        .add(
            &job.id,
            Origin {
                repository: REPO.to_string(),
                base: "main".to_string(),
            },
        )
        .unwrap();
    let mut pull = pulls.get(&job.id).unwrap().expect("stored pull");
    assert_eq!(pull.job_id, job.id);
    assert_eq!(pull.repository, REPO);
    assert_eq!(pull.base, "main");
    assert_eq!(pull.branch, "");
    assert_eq!(pull.head, "");
    assert_eq!(pull.number, None);
    assert_eq!(pull.url, "");
    assert_eq!(pull.title, "");
    assert_eq!(pull.state, P::Working);
    assert_eq!(pull.note, "");
    assert!(pull.since > 0.0);
    assert_eq!(pull.next_look, 0.0);
    assert_eq!(pull.failures, 0);
    assert_eq!(pull.task_id, None);
    assert_eq!(pull.asked, 0.0);
    assert_eq!(pull.review, "");
    assert_eq!(pull.judged, "");
    assert_eq!(pull.rounds, 0);
    assert!(!pull.again);
    assert_eq!(pulls.all().unwrap(), vec![pull.clone()]);
    assert_eq!(
        pulls._read("WHERE job_id = ?", &[&job.id]).unwrap(),
        vec![pull.clone()]
    );
    assert!(pulls._read("WHERE job_id = ?", &[&"other"]).unwrap().is_empty());

    pull.branch = "feat/add-codes".to_string();
    pull.head = "abc".to_string();
    pull.number = Some(7);
    pull.url = "https://github.com/lea/shop/pull/7".to_string();
    pull.title = "feat: add codes".to_string();
    pull.failures = 3;
    pull.asked = 12.5;
    pull.review = "{\"refused\": false, \"body\": \"\", \"comments\": []}".to_string();
    pull.judged = "abc".to_string();
    pull.rounds = 1;
    pull.again = true;
    pulls.save(&mut pull, None, "").unwrap();
    let stored = pulls.get(&job.id).unwrap().unwrap();
    assert_eq!(stored, pull);
    assert!(stored.again);
    assert_eq!(
        db.all("SELECT kind FROM events WHERE kind LIKE 'pull.%'", &[])
            .unwrap()
            .len(),
        0,
        "saving without a state does not emit an event"
    );
}

#[test]
fn test_pulls_save_adds_state_note_and_event_and_rejects_overtaken() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let pulls = Pulls::new(Rc::clone(&db));
    pulls
        .add(
            &job.id,
            Origin {
                repository: REPO.to_string(),
                base: "main".to_string(),
            },
        )
        .unwrap();
    let mut pull = pulls.get(&job.id).unwrap().unwrap();
    let old_since = pull.since;
    pull.number = Some(3);
    pull.url = "https://github.com/lea/shop/pull/3".to_string();
    pull.failures = 4;
    pull.next_look = 99.0;
    let before = now();
    pulls
        .save(&mut pull, Some(P::Reviewing), "waits for Copilot")
        .unwrap();
    assert_eq!(pull.state, P::Reviewing);
    assert_eq!(pull.note, "waits for Copilot");
    assert!(pull.since >= before && pull.since >= old_since);
    assert_eq!(pull.next_look, 0.0);
    assert_eq!(pull.failures, 0);
    assert_eq!(pulls.get(&job.id).unwrap().unwrap(), pull);

    let rows = db
        .all(
            "SELECT kind, job_id, data FROM events WHERE kind LIKE 'pull.%' ORDER BY seq",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String>("kind"), "pull.reviewing");
    assert_eq!(rows[0].get::<String>("job_id"), job.id);
    assert_eq!(
        rows[0].get::<String>("data"),
        "{\"number\": 3, \"url\": \"https://github.com/lea/shop/pull/3\", \"note\": \"waits for Copilot\"}"
    );

    let mut stale = pull.clone();
    stale.state = P::Merging;
    let error = pulls.save(&mut stale, None, "").unwrap_err();
    assert!(matches!(error, PullError::Overtaken(_)));

    let mut wrong_state = pull.clone();
    wrong_state.state = P::Working;
    let error = pulls.save(&mut wrong_state, None, "").unwrap_err();
    assert!(matches!(error, PullError::Overtaken(_)));

    let mut wrong_since = pull.clone();
    wrong_since.since += 1.0;
    let error = pulls.save(&mut wrong_since, None, "").unwrap_err();
    assert!(matches!(error, PullError::Overtaken(_)));

    assert_eq!(pulls.get(&job.id).unwrap().unwrap(), pull);
    assert_eq!(
        db.all("SELECT kind FROM events WHERE kind LIKE 'pull.%'", &[])
            .unwrap()
            .len(),
        1,
        "a failed save does not emit an event"
    );
}

#[test]
fn test_due_and_moving_use_state_next_look_and_task_end() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let pulls = Pulls::new(Rc::clone(&db));
    pulls
        .add(
            &job.id,
            Origin {
                repository: REPO.to_string(),
                base: "main".to_string(),
            },
        )
        .unwrap();
    let (_settings_root, settings) = base::settings_fixture();
    let ws = Rc::new(Workspaces::new(settings.worktrees()));
    let hub = Rc::new(fake_github::Hub::new("/nonexistent"));
    let pr = PullRequests::new(
        Rc::new(settings),
        TaskStore::new(Rc::clone(&db)),
        Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db))),
        ws,
        hub,
        |_job| Vec::new(),
        |_task| String::new(),
    );

    let transition = |state: PullState, note: &str| {
        let mut found = pulls.get(&job.id).unwrap().unwrap();
        pulls.save(&mut found, Some(state), note).unwrap();
        found
    };

    // Working is ready only when all tasks have ended.
    let pull = pulls.get(&job.id).unwrap().unwrap();
    assert!(pr._ready(&pull).unwrap());
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    assert!(!pr._ready(&pull).unwrap());
    let task_id = ids["a"].clone();
    let other_id = ids["b"].clone();
    complete_task(&store, &task_id, "ada", "fhnw");
    assert!(!pr._ready(&pull).unwrap());
    complete_task(&store, &other_id, "ada", "fhnw");
    assert!(pr._ready(&pull).unwrap());
    assert!(pr.moving().unwrap());
    assert_eq!(pr.due().unwrap().len(), 1);

    // A job that is not active stops ordinary work, but not a pull request with a person.
    store.set_job_state(&job.id, JobState::Paused).unwrap();
    assert!(!pr._ready(&pull).unwrap());
    assert!(!pr.moving().unwrap());
    assert!(pr.due().unwrap().is_empty());
    let mut person = transition(P::Person, "needs you");
    assert!(pr._ready(&person).unwrap());
    assert!(!pr.moving().unwrap());
    assert_eq!(pr.due().unwrap().len(), 1);

    // next_look holds a pull request back until then.
    person.next_look = now() + 1000.0;
    pulls.save(&mut person, None, "").unwrap();
    assert!(pr.due().unwrap().is_empty());

    // Judging and Fixing wait for the task they name.
    store.set_job_state(&job.id, JobState::Active).unwrap();
    let waiting = order_waiting(&store, &job);
    let mut judging = transition(P::Judging, "");
    judging.task_id = Some(waiting.clone());
    pulls.save(&mut judging, None, "").unwrap();
    let judging = pulls.get(&job.id).unwrap().unwrap();
    assert_eq!(judging.next_look, 0.0);
    assert!(!pr._ready(&judging).unwrap());
    complete_task(&store, &waiting, "ada", "fhnw");
    assert!(pr._ready(&judging).unwrap());

    for state in [P::Reviewing, P::Merging] {
        let found = transition(state, "");
        assert!(pr._ready(&found).unwrap());
    }
    for state in [P::Merged, P::Closed] {
        let found = transition(state, "");
        assert!(!pr._ready(&found).unwrap());
        assert!(!pr.moving().unwrap());
    }
}

#[test]
fn test_required_temporary_distinct_and_review_helpers() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &[],
        &[
            ("write", json!({"title": "write", "kind": "implement"})),
            ("review", json!({"title": "review", "kind": "review"})),
            ("research", json!({"title": "research", "kind": "research"})),
        ],
    )
    .unwrap();
    let write = store.get(&ids["write"]).unwrap();
    let review = store.get(&ids["review"]).unwrap();
    let research = store.get(&ids["research"]).unwrap();
    assert!(_required(&write));
    assert!(!_required(&review));
    assert!(_required(&research));
    let mut child_write = write.clone();
    child_write.parent_id = Some("parent".to_string());
    assert!(_required(&child_write), "writes stay required when delegated");
    let mut child_review = review.clone();
    child_review.parent_id = Some("parent".to_string());
    assert!(!_required(&child_review));
    let mut child_research = research.clone();
    child_research.parent_id = Some("parent".to_string());
    assert!(!_required(&child_research));
    let mut empty_parent = research.clone();
    empty_parent.parent_id = Some(String::new());
    assert!(_required(&empty_parent));

    assert!(_temporary(&GitHubError::new("x", None)));
    assert!(_temporary(&GitHubError::new("x", Some(429))));
    assert!(_temporary(&GitHubError::new("x", Some(500))));
    assert!(_temporary(&GitHubError::new("x", Some(503))));
    assert!(!_temporary(&GitHubError::new("x", Some(400))));
    assert!(!_temporary(&GitHubError::new("x", Some(404))));
    assert!(!_temporary(&GitHubError::new("x", Some(422))));

    assert_eq!(_distinct([3, 1, 3, 2, 1]), vec![3, 1, 2]);

    let mut pull = Pull {
        job_id: job.id.clone(),
        repository: REPO.to_string(),
        base: "main".to_string(),
        branch: String::new(),
        head: String::new(),
        number: None,
        url: String::new(),
        title: String::new(),
        state: P::Working,
        note: String::new(),
        since: 0.0,
        next_look: 0.0,
        failures: 0,
        task_id: None,
        asked: 0.0,
        review: String::new(),
        judged: String::new(),
        rounds: 0,
        again: false,
    };
    assert!(_review(&pull).unwrap().is_none());
    let review = Review {
        refused: false,
        body: "looks good".to_string(),
        comments: vec![Comment {
            id: 11,
            url: "https://x/11".to_string(),
            path: "add.py".to_string(),
            line: Some(1),
            body: "note".to_string(),
            severity: None,
        }],
    };
    pull.review = serde_json::to_string(&review).unwrap();
    assert_eq!(_review(&pull).unwrap(), Some(review.clone()));
    pull.review = "{\"refused\": true, \"body\": \"\", \"comments\": []}".to_string();
    assert!(_review(&pull).unwrap().unwrap().refused);
    pull.review = "{".to_string();
    assert!(matches!(_review(&pull), Err(PullError::Internal(_))));
}

#[test]
fn test_describe_uses_one_completed_write_task() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"title": "Add codes", "kind": "implement"}))],
    )
    .unwrap();
    complete_task(&store, &ids["a"], "ada", "fhnw");
    let decisions = Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db)));
    let about = describe(&store, &decisions, &job).unwrap();
    assert_eq!(about.title, "feat: add codes");
    assert_eq!(about.branch, "feat/o");
    assert_eq!(about.text, "o\n\n## Changes\n\n- feat: add codes\n");
}

#[tokio::test]
async fn test_open_with_nothing_changed_closes_without_github() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        let before = now();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Closed);
        assert_eq!(pull.note, "nothing was changed");
        assert!(pull.since >= before);
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!((stored.state, stored.note.clone()), (P::Closed, "nothing was changed".to_string()));
        assert!(env.hub.asked().is_empty());
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'pull.closed' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("pull.closed event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(data["note"], "nothing was changed");
    })
    .await;
}

#[tokio::test]
async fn test_open_pushes_opens_and_asks_a_senior() {
    local(async {
        let env = prepare_with(false, true).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        let head = commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(pull.note, "");
        assert_eq!(pull.number, Some(1));
        assert_eq!(pull.url, "https://github.com/lea/shop/pull/1");
        assert_eq!(pull.title, "feat: add codes");
        assert_eq!(pull.branch, "feat/add-codes");
        assert_eq!(pull.head, head);
        assert_eq!(pull.rounds, 0);
        assert!(pull.task_id.is_some());

        let found = env.hub.pull().expect("pull on GitHub");
        assert_eq!(found.branch, "feat/add-codes");
        assert_eq!(found.base, "main");
        assert_eq!(found.title, "feat: add codes");
        assert!(found.body.contains("## Changes"));
        assert!(found.body.contains("- feat: add codes (ada)"));
        assert!(found.body.starts_with(
            "Add codes\n\n## Changes\n\n- feat: add codes (ada)\n"
        ));
        assert!(found.open && !found.merged);
        assert_eq!(env.hub.asked(), vec!["find", "open", "look"]);

        let task = env.store.get(pull.task_id.as_deref().unwrap()).unwrap();
        assert_eq!(task.state, TaskState::Ready);
        assert_eq!(task.contract.kind, TaskKind::Judge);
        assert_eq!(task.contract.role, Role::SeniorReviewer);
        assert_eq!(task.contract.objective, "Decide about pull request 1");
        assert_eq!(task.contract.budget.max_attempts, 2);
        assert_eq!(task.contract.permitted_paths, vec!["**".to_string()]);
        assert_eq!(task.contract.risk, Level::Medium);
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'pull.judging' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("pull.judging event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(data["note"], "");
        assert_eq!(data["number"], 1);
    })
    .await;
}

#[tokio::test]
async fn test_open_reuses_an_open_pull_request_after_a_crash() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        let head = commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls
            ._push(&env.job, &mut pull, "feat/add-codes")
            .await
            .unwrap();
        *env.hub.pull.borrow_mut() = Some(FakePull {
            branch: "feat/add-codes".to_string(),
            base: "main".to_string(),
            title: "old".to_string(),
            body: "old".to_string(),
            open: true,
            merged: false,
            sha: None,
            ..Default::default()
        });
        assert_eq!(pull.head, head);
        assert_eq!(pull.number, None);
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(pull.number, Some(1));
        assert_eq!(pull.title, "feat: add codes");
        assert_eq!(pull.url, "https://github.com/lea/shop/pull/1");
        assert!(!env.hub.asked().iter().any(|name| name == "open"));
        assert_eq!(env.hub.asked().iter().filter(|name| *name == "find").count(), 1);
    })
    .await;
}

#[tokio::test]
async fn test_open_replaces_an_old_pull_request_with_the_same_name() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        *env.hub.pull.borrow_mut() = Some(FakePull {
            branch: "feat/add-codes".to_string(),
            base: "main".to_string(),
            title: "old".to_string(),
            body: "old".to_string(),
            open: false,
            merged: true,
            sha: Some("old".to_string()),
            ..Default::default()
        });
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(env.hub.asked().iter().filter(|name| *name == "open").count(), 1);
        let found = env.hub.pull().unwrap();
        assert_eq!(found.title, "feat: add codes");
        assert!(found.open && !found.merged);
    })
    .await;
}

#[tokio::test]
async fn test_open_chooses_another_branch_when_somebody_else_has_the_name() {
    local(async {
        let env = prepare().await;
        base::git(
            &env.github,
            &["update-ref", "refs/heads/feat/add-codes", "refs/heads/main"],
        );
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(pull.branch, "feat/add-codes-2");
        assert_eq!(env.hub.pull().unwrap().branch, "feat/add-codes-2");
        assert!(!env.hub.tip("feat/add-codes").is_empty());
        assert!(!env.hub.tip("feat/add-codes-2").is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_change_next_to_a_key_is_for_the_person() {
    local(async {
        let env = prepare_with_source(
            false,
            false,
            &[
                ("app.py", &format!("x = 1\nkey = '{}'\n", base::KEY)),
                ("AGENTS.md", "rules\n"),
            ],
        )
        .await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        let tree = env.ws.tree(&env.job.id, "integration");
        fs::write(tree.join("app.py"), format!("x = 2\nkey = '{}'\n", base::KEY)).unwrap();
        base::git(&tree, &["add", "-A"]);
        base::git(&tree, &["commit", "-qm", "change"]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(
            (stored.state, stored.note.as_str()),
            (
                P::Person,
                "it is not sent to GitHub, because these hold a key: app.py"
            )
        );
        assert!(env.hub.asked().is_empty());
        assert!(env.hub.pull().is_none());
        assert_eq!(base::git(&env.github, &["branch", "--format=%(refname:short)"]), "main");
    })
    .await;
}

#[tokio::test]
async fn test_a_review_that_is_there_already_is_not_paid_again() {
    local(async {
        let env = prepare_with(true, false).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        let review = Review {
            refused: false,
            body: "looks good".to_string(),
            comments: Vec::new(),
        };
        *env.hub.review.borrow_mut() = Some(review.clone());
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Reviewing);
        assert!(!env.hub.asked().iter().any(|name| name == "request_copilot"));

        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(_review(&pull).unwrap(), Some(review));
        assert!(!env.hub.asked().iter().any(|name| name == "request_copilot"));
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "copilot_review").count(),
            2
        );
    })
    .await;
}

#[tokio::test]
async fn test_copilot_does_not_answer() {
    local(async {
        let mut env = prepare_with(true, false).await;
        env.settings.github.wait_for_copilot = 0.3;
        let mut pulls = pulls(&env);
        pulls.look_at_persons = 600.0;
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Reviewing);

        // While the wait is still open, the pull request looks again later.
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Reviewing);
        assert_eq!(pull.note, "");
        assert_eq!(pull.failures, 0);
        assert!(pull.next_look > 0.0);

        env.db
            .execute(
                "UPDATE pull_requests SET since = ? WHERE job_id = ?",
                &[&(now() - 1.0), &env.job.id],
            )
            .unwrap();
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(pull.review, "");
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'pull.judging' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("pull.judging event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(data["note"], "without Copilot, which did not answer in time");
        assert!(
            env.hub
                .asked()
                .iter()
                .filter(|name| *name == "copilot_review")
                .count()
                > 2
        );
    })
    .await;
}

#[tokio::test]
async fn test_copilot_refuses() {
    local(async {
        let env = prepare_with(true, false).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        *env.hub.answer.borrow_mut() = Some(Review {
            refused: true,
            body: "Copilot was unable to review this: no quota".to_string(),
            comments: Vec::new(),
        });
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Reviewing);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(pull.review, "");
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'pull.judging' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("pull.judging event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(
            data["note"],
            "without Copilot: Copilot was unable to review this: no quota"
        );
        let senior = env.settings.agents.get("codex").unwrap().clone();
        let prompt = pulls
            ._question(&env.job, &pull, &senior, true, "")
            .await
            .unwrap();
        assert!(!prompt.contains("unable to review"));
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn test_no_more_expensive_review_if_the_cheap_one_is_not_possible() {
    local(async {
        let env = prepare_with(true, false).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        env.hub
            .fail("request_copilot", GitHubError::new("INVALID_REVIEW_EFFORT", Some(422)));
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Judging);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );
        let row = env
            .db
            .one(
                "SELECT data FROM events WHERE kind = 'pull.judging' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .unwrap()
            .expect("pull.judging event");
        let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
        assert_eq!(data["note"], "without Copilot: INVALID_REVIEW_EFFORT");
    })
    .await;
}

#[tokio::test]
async fn test_copilot_is_asked_again_if_github_had_no_time() {
    local(async {
        let env = prepare_with(true, false).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        env.hub
            .fail("request_copilot", GitHubError::new("too many", Some(429)));
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Working);
        assert_eq!(stored.note, "tries again: too many");
        assert_eq!(stored.failures, 1);
        assert_eq!(stored.asked, 0.0);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );

        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Reviewing);
        assert!(stored.asked > 0.0);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            2
        );
    })
    .await;
}

#[tokio::test]
async fn test_copilot_is_never_paid_twice() {
    local(async {
        let env = prepare_with(true, false).await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        env.hub
            .fail("request_copilot", GitHubError::new("bad gateway", Some(502)));
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Working);
        assert_eq!(stored.note, "tries again: bad gateway");
        assert!(stored.asked > 0.0);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );

        let copies = env
            .hub
            .asked()
            .iter()
            .filter(|name| *name == "copilot_review")
            .count();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Reviewing);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "request_copilot").count(),
            1
        );
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "copilot_review").count(),
            copies,
            "asked is checked before asking Copilot again"
        );
    })
    .await;
}

#[tokio::test]
async fn test_act_on_judgement_merges_and_repeats_without_second_comment() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = open_to_judging(&env, &p).await;
        let task_id = pull.task_id.clone().unwrap();
        let judge = env.store.get(&task_id).unwrap();
        assert_eq!(judge.contract.kind, TaskKind::Judge);
        assert_eq!(judge.contract.role, Role::SeniorReviewer);
        assert_eq!(judge.contract.objective, "Decide about pull request 1");
        assert_eq!(judge.contract.budget.max_attempts, 2);
        set_result(&env, &task_id, &decision("merge", "fine", &[], &[]));
        complete_task(&env.store, &task_id, "codex", "codex");
        signed(&env, &task_id, "codex", "Codex (m)", "codex@ai-council.invalid");
        let old_since = pull.since;

        p.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Merging);
        assert_eq!(pull.rounds, 1);
        assert_eq!(pull.judged, pull.head);
        assert_eq!(pull.note, "");
        assert_eq!(pull.failures, 0);
        assert_eq!(env.hub.said().len(), 1);
        let said = &env.hub.said()[0];
        assert!(said.contains("**Approved** by Codex (m), senior agent"));
        assert!(said.contains("fine"));
        assert!(said.ends_with(&format!("<!-- ai-council {task_id} -->")));
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "comment").count(),
            1
        );

        // A crash right after the comment but before the state was stored repeats the step.
        env.db
            .execute(
                "UPDATE pull_requests SET state = 'judging', since = ?, rounds = 0, judged = '', note = '' WHERE job_id = ?",
                &[&old_since, &env.job.id],
            )
            .unwrap();
        let mut again = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(again.state, P::Judging);
        let fresh = pulls(&env);
        fresh.step(&mut again).await.unwrap();
        assert_eq!(again.state, P::Merging);
        assert_eq!(again.rounds, 1);
        assert_eq!(again.judged, again.head);
        assert_eq!(env.hub.said().len(), 1, "the decision was written down once");
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "comment").count(),
            1
        );

        // Merging looks at GitHub, merges, tidies the branch and stores merged.
        let mut merged = fresh.get(&env.job.id).unwrap().unwrap();
        let before_source = base::git(&env.source, &["for-each-ref"]);
        let merge_calls = env.hub.asked().iter().filter(|name| *name == "merge").count();
        fresh.step(&mut merged).await.unwrap();
        assert_eq!(merged.state, P::Merged);
        assert_eq!(merged.note, "");
        let found = env.hub.pull().unwrap();
        assert!(found.merged && !found.open);
        assert_eq!(
            found.message.as_deref(),
            Some("feat: add codes\n\nReviewed-by: Codex (m) <codex@ai-council.invalid>")
        );
        assert_eq!(found.base, "main");
        assert_eq!(found.branch, "feat/add-codes");
        assert_eq!(env.hub.tip("feat/add-codes"), "");
        assert_eq!(base::git(&env.source, &["for-each-ref"]), before_source);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "merge").count(),
            merge_calls + 1
        );

        // A merged pull request does nothing more.
        let calls = env.hub.asked().len();
        fresh.step(&mut merged).await.unwrap();
        assert_eq!(merged.state, P::Merged);
        assert_eq!(env.hub.asked().len(), calls);
    })
    .await;
}

#[tokio::test]
async fn test_merge_repeats_after_a_crash_without_merging_twice() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let pull = merging(&env, &p).await;
        let hub = Rc::clone(&env.hub);
        hub.merge(REPO, 1, &pull.head, "already merged")
            .await
            .unwrap();
        assert_eq!(hub.asked().iter().filter(|name| *name == "merge").count(), 1);
        assert!(!hub.tip(&pull.branch).is_empty());

        let fresh = pulls(&env);
        let mut pull = fresh.get(&env.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Merging);
        fresh.step(&mut pull).await.unwrap();
        assert_eq!(pull.state, P::Merged);
        assert_eq!(pull.note, "");
        assert_eq!(hub.asked().iter().filter(|name| *name == "merge").count(), 1);
        assert_eq!(hub.tip(&pull.branch), "");
        assert!(hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_what_stops_a_merge() {
    local(async {
        for (case, why) in [
            (0, "max asked for changes"),
            (1, "checks on GitHub failed: tests"),
            (2, "it conflicts with main"),
        ] {
            let env = prepare().await;
            let pulls = pulls(&env);
            let mut pull = merging(&env, &pulls).await;
            match case {
                0 => env.hub.set_people(vec!["max".to_string()]),
                1 => env.hub.set_checks((Checks::Failed, vec!["tests".to_string()])),
                2 => env.hub.set_mergeable(Some(false)),
                _ => unreachable!(),
            }
            pulls.step(&mut pull).await.unwrap();
            let stored = pulls.get(&env.job.id).unwrap().unwrap();
            assert_eq!(stored.state, P::Person, "case {case}");
            assert_eq!(stored.note, why, "case {case}");
            assert!(!env.hub.pull().unwrap().merged);
            assert_eq!(env.store.job(&env.job.id).unwrap().state, JobState::Active);
        }
    })
    .await;
}

#[tokio::test]
async fn test_checks_that_wait_and_take_too_long() {
    local(async {
        let env = prepare().await;
        let mut env = env;
        env.settings.github.checks_appear_within = 0.2;
        env.settings.github.wait_for_checks = 0.5;
        env.settings.github.look_every = 0.05;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        env.hub.set_checks((Checks::Running, Vec::new()));
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merging);
        assert_eq!(stored.note, "");
        assert!(stored.next_look > 0.0);
        assert!(!env.hub.pull().unwrap().merged);

        env.db
            .execute(
                "UPDATE pull_requests SET since = ? WHERE job_id = ?",
                &[&(now() - 1.0), &env.job.id],
            )
            .unwrap();
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "the checks on GitHub take too long");
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_no_checks_yet_waits_only_until_they_can_appear() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        env.hub.set_checks((Checks::None, Vec::new()));
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merging);
        assert!(!env.hub.pull().unwrap().merged);

        env.db
            .execute(
                "UPDATE pull_requests SET since = ? WHERE job_id = ?",
                &[&(now() - 1.0), &env.job.id],
            )
            .unwrap();
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert!(env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_mergeable_unknown_waits_before_merging() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        env.hub.set_mergeable(None);
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merging);
        assert!(!env.hub.pull().unwrap().merged);

        env.hub.set_mergeable(Some(true));
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert!(env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_the_base_was_rewritten_on_github() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        let tree = base::git(&env.github, &["rev-parse", "main^{tree}"]);
        let other = base::git(&env.github, &["commit-tree", "-m", "new", &tree]);
        base::git(&env.github, &["update-ref", "refs/heads/main", &other]);
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(
            stored.note,
            "the commit from which the job started is not in main on GitHub any more"
        );
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_the_pull_request_changes_meanwhile() {
    local(async {
        for case in [0, 1, 2] {
            let env = prepare().await;
            let pulls = pulls(&env);
            let mut pull = merging(&env, &pulls).await;
            match case {
                0 => env.hub.pull.borrow_mut().as_mut().unwrap().base = "release".to_string(),
                1 => env.hub.pull.borrow_mut().as_mut().unwrap().own = Some(false),
                2 => {
                    env.hub.pull.borrow_mut().as_mut().unwrap().branch = "other".to_string();
                }
                _ => unreachable!(),
            }
            pulls.step(&mut pull).await.unwrap();
            let stored = pulls.get(&env.job.id).unwrap().unwrap();
            let why = match case {
                0 => "pull request 1 goes into release now, not into main",
                1 | 2 => "pull request 1 is not about the branch feat/add-codes of lea/shop",
                _ => unreachable!(),
            };
            assert_eq!((stored.state, stored.note.as_str()), (P::Person, why), "case {case}");
            assert!(!env.hub.pull().unwrap().merged);
        }
    })
    .await;
}

#[tokio::test]
async fn test_what_a_person_does_while_the_office_is_down() {
    local(async {
        for (merged, state) in [(false, P::Closed), (true, P::Merged)] {
            let env = prepare().await;
            let pulls = pulls(&env);
            add_completed_task(&env, "Add codes", "implement");
            commit_files(&env, &[("add.py", "codes = {}\n")]);
            add_pull(&env, &pulls);
            let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
            pulls
                ._push(&env.job, &mut pull, "feat/add-codes")
                .await
                .unwrap();
            *env.hub.pull.borrow_mut() = Some(FakePull {
                branch: "feat/add-codes".to_string(),
                base: "main".to_string(),
                open: false,
                merged,
                sha: None,
                ..Default::default()
            });
            pulls.step(&mut pull).await.unwrap();
            let stored = pulls.get(&env.job.id).unwrap().unwrap();
            assert_eq!(stored.state, state);
            assert_eq!(stored.note, "by a person");
            assert_eq!(stored.number, Some(1));
            assert!(!env.hub.asked().iter().any(|name| name == "open"));
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_person_step_looks_at_github_and_ignores_errors() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pull.number = Some(1);
        pulls
            .save(&mut pull, Some(P::Person), "needs you")
            .unwrap();
        env.hub
            .fail("look", GitHubError::new("down", Some(502)));
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "needs you");
        assert!(stored.next_look >= now() + 599.0);

        // It looks at GitHub again; a merge by a person is noticed.
        *env.hub.pull.borrow_mut() = Some(FakePull {
            branch: "feat/add-codes".to_string(),
            base: "main".to_string(),
            open: false,
            merged: true,
            sha: Some("x".to_string()),
            ..Default::default()
        });
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert_eq!(stored.note, "by a person");
    })
    .await;
}

#[tokio::test]
async fn test_github_is_down_for_a_moment() {
    local(async {
        let env = prepare().await;
        let mut pulls = pulls(&env);
        pulls.retry = 10.0;
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        env.hub
            .fail("open", GitHubError::new("error connecting", None));
        env.hub
            .fail("open", GitHubError::new("oops", Some(502)));
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        let before = now();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Working);
        assert_eq!(stored.note, "tries again: error connecting");
        assert_eq!(stored.failures, 1);
        assert!(stored.next_look >= before + 19.0 && stored.next_look <= now() + 21.0);

        let before = now();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Working);
        assert_eq!(stored.note, "tries again: oops");
        assert_eq!(stored.failures, 2);
        assert!(stored.next_look >= before + 39.0 && stored.next_look <= now() + 41.0);

        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Judging);
        assert_eq!(stored.note, "");
        assert_eq!(stored.failures, 0);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "open").count(),
            3
        );
    })
    .await;
}

#[tokio::test]
async fn test_github_refuses() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        env.hub.fail(
            "merge",
            GitHubError::new("At least 1 approving review is required", Some(405)),
        );
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "At least 1 approving review is required");
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "merge").count(),
            1
        );
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_after_max_failures_a_person_takes_over() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        pull.failures = MAX_FAILURES - 1;
        pulls.save(&mut pull, None, "").unwrap();
        env.hub
            .fail("merge", GitHubError::new("bad gateway", Some(502)));
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "bad gateway");
        assert_eq!(stored.failures, 0);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "merge").count(),
            1
        );
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_internal_errors_are_for_a_person() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls
            .save(&mut pull, Some(P::Judging), "")
            .unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert!(stored.note.starts_with("internal error: no such task: "), "{}", stored.note);
    })
    .await;
}

#[tokio::test]
async fn test_a_job_that_is_cancelled_during_the_checks_is_not_merged() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        env.store.cancel_job(&env.job.id, "no").unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "the job was cancelled");
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "the job was cancelled");
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_still_stops_on_job_state_changes_and_local_data() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_pull(&env, &pulls);
        let pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls._still(&pull).unwrap();
        env.store.set_job_state(&env.job.id, JobState::Paused).unwrap();
        let error = pulls._still(&pull).unwrap_err();
        assert!(matches!(error, PullError::Overtaken(_)));
        env.store.set_job_state(&env.job.id, JobState::Active).unwrap();
        let mut changed = pull.clone();
        changed.since += 0.001;
        assert!(matches!(pulls._still(&changed).unwrap_err(), PullError::Overtaken(_)));

        base::add(
            &env.store,
            &env.job,
            &[],
            &[(
                "secret",
                json!({"title": "Look", "kind": "research", "data_policy": "local_only"}),
            )],
        )
        .unwrap();
        let error = pulls._still(&pull).unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => assert_eq!(
                message,
                "a part of the work may not leave this computer or FHNW, so nothing is sent to GitHub"
            ),
            other => panic!("expected NeedsPerson, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn test_work_that_may_not_leave_is_not_sent_to_github() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        base::add(
            &env.store,
            &env.job,
            &[],
            &[(
                "secret",
                json!({"title": "Look", "kind": "research", "data_policy": "local_only"}),
            )],
        )
        .unwrap();
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(
            stored.note,
            "a part of the work may not leave this computer or FHNW, so nothing is sent to GitHub"
        );
        assert!(env.hub.asked().is_empty());
        assert_eq!(base::git(&env.github, &["branch", "--format=%(refname:short)"]), "main");
    })
    .await;
}

#[tokio::test]
async fn test_open_refuses_unfinished_required_tasks() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        base::add(
            &env.store,
            &env.job,
            &[],
            &[
                ("write", json!({"title": "Add codes", "kind": "implement"})),
                ("review", json!({"title": "Check it", "kind": "review"})),
            ],
        )
        .unwrap();
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "1 of the tasks were not finished");
        assert!(env.hub.pull().is_some());
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_push_detects_branch_changed_or_deleted_on_github() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls
            ._push(&env.job, &mut pull, "feat/add-codes")
            .await
            .unwrap();
        let main = base::git(&env.github, &["rev-parse", "main"]);
        base::git(
            &env.github,
            &["update-ref", "refs/heads/feat/add-codes", &main],
        );
        let error = pulls
            ._push(&env.job, &mut pull, "feat/add-codes")
            .await
            .unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => {
                assert_eq!(message, "somebody pushed to feat/add-codes")
            }
            other => panic!("expected NeedsPerson, got {other:?}"),
        }
        base::git(
            &env.github,
            &["update-ref", "-d", "refs/heads/feat/add-codes"],
        );
        let error = pulls
            ._push(&env.job, &mut pull, "feat/add-codes")
            .await
            .unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => {
                assert_eq!(message, "somebody deleted feat/add-codes")
            }
            other => panic!("expected NeedsPerson, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn test_check_notices_late_push_and_somebody_else() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &pulls);
        let mut pull = pulls.get(&env.job.id).unwrap().unwrap();
        pulls
            ._push(&env.job, &mut pull, "feat/add-codes")
            .await
            .unwrap();
        *env.hub.pull.borrow_mut() = Some(FakePull {
            branch: "feat/add-codes".to_string(),
            base: "main".to_string(),
            open: true,
            merged: false,
            sha: Some("the commit before".to_string()),
            ..Default::default()
        });
        let found = env.hub.look(REPO, 1).await.unwrap();
        let error = pulls._check(&env.job, &pull, &found, &[]).await.unwrap_err();
        match error {
            PullError::GitHub(error) => {
                assert_eq!(error.message, "GitHub has not noticed the last push yet")
            }
            other => panic!("expected GitHub, got {other:?}"),
        }

        env.hub.pull.borrow_mut().as_mut().unwrap().sha = None;
        let main = base::git(&env.github, &["rev-parse", "main"]);
        base::git(
            &env.github,
            &["update-ref", "refs/heads/feat/add-codes", &main],
        );
        let found = env.hub.look(REPO, 1).await.unwrap();
        let error = pulls._check(&env.job, &pull, &found, &[]).await.unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => {
                assert_eq!(message, "somebody else pushed to feat/add-codes")
            }
            other => panic!("expected NeedsPerson, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn test_tidy_up_keeps_a_branch_that_somebody_pushed_to() {
    local(async {
        let env = prepare().await;
        let pulls = pulls(&env);
        let mut pull = merging(&env, &pulls).await;
        let main = base::git(&env.github, &["rev-parse", "main"]);
        base::git(
            &env.github,
            &["update-ref", "refs/heads/feat/add-codes", &main],
        );
        *env.hub.pull.borrow_mut() = Some(FakePull {
            branch: "feat/add-codes".to_string(),
            base: "main".to_string(),
            open: false,
            merged: true,
            sha: Some(pull.head.clone()),
            ..Default::default()
        });
        pulls.step(&mut pull).await.unwrap();
        let stored = pulls.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert_eq!(
            stored.note,
            "the branch feat/add-codes is still on GitHub, because somebody pushed to it"
        );
        assert_eq!(env.hub.tip("feat/add-codes"), main);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "merge").count(),
            0
        );
    })
    .await;
}

#[tokio::test]
async fn test_no_senior_max_rounds_and_a_lost_last_judgement() {
    local(async {
        let env = prepare().await;
        let p = no_seniors(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &p);
        let mut pull = p.get(&env.job.id).unwrap().unwrap();

        let error = p._ask_senior(&env.job, &mut pull, "").await.unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => assert_eq!(
                message,
                "no senior agent may decide about it; review and merge it yourself"
            ),
            other => panic!("expected NeedsPerson, got {other:?}"),
        }

        let p = pulls(&env);
        pull.rounds = MAX_ROUNDS;
        let error = p._ask_senior(&env.job, &mut pull, "").await.unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => assert_eq!(
                message,
                format!(
                    "it is still not good enough after {MAX_ROUNDS} decisions of senior agents"
                )
            ),
            other => panic!("expected NeedsPerson, got {other:?}"),
        }

        // Without a decision of the last judge task, nobody can judge corrections.
        let judge_id = base::add(
            &env.store,
            &env.job,
            &[],
            &[("judge", json!({"title": "Decide", "kind": "judge"}))],
        )
        .unwrap()
        .get("judge")
        .cloned()
        .expect("judge task");
        complete_task(&env.store, &judge_id, "codex", "codex");
        set_result(&env, &judge_id, "{");
        let error = p._last_judgement(&env.job).unwrap_err();
        match error {
            PullError::NeedsPerson(NeedsPerson(message)) => assert_eq!(
                message,
                "what the senior agent asked for before is lost"
            ),
            other => panic!("expected NeedsPerson, got {other:?}"),
        }
        set_result(&env, &judge_id, "");
        assert!(matches!(
            p._last_judgement(&env.job),
            Err(PullError::NeedsPerson(NeedsPerson(_)))
        ));
    })
    .await;
}

#[tokio::test]
async fn test_the_decision_of_a_senior_is_lost() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = open_to_judging(&env, &p).await;
        let task_id = pull.task_id.clone().unwrap();
        set_result(&env, &task_id, "{");
        complete_task(&env.store, &task_id, "ada", "fhnw");
        signed(&env, &task_id, "ada", "Ada (j)", "ada@ai-council.invalid");
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert!(
            stored
                .note
                .starts_with("the decision of ada is lost: "),
            "{}",
            stored.note
        );
        assert_eq!(stored.rounds, 0);
        assert_eq!(stored.judged, "");
        assert!(env.hub.said().is_empty());
        assert!(!env.hub.asked().iter().any(|name| name == "comment"));
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_may_leave_it_to_a_person() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = open_to_judging(&env, &p).await;
        let task_id = pull.task_id.clone().unwrap();
        set_result(
            &env,
            &task_id,
            &decision("person", "ask a human", &[], &[]),
        );
        complete_task(&env.store, &task_id, "ada", "fhnw");
        signed(&env, &task_id, "ada", "Ada (j)", "ada@ai-council.invalid");
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert_eq!(stored.note, "ada: ask a human");
        assert_eq!(stored.rounds, 1);
        assert_eq!(stored.judged, stored.head);
        assert_eq!(env.hub.said().len(), 1);
        assert!(
            env.hub.said()[0].contains("**A person should decide** by Ada (j), senior agent")
        );
        assert!(!env.hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_who_wants_to_see_the_corrections() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = open_to_judging(&env, &p).await;
        let initial_head = pull.head.clone();
        let first_judge = pull.task_id.clone().unwrap();
        set_result(
            &env,
            &first_judge,
            &decision("show_fixes", "Unsafe", &[], &["Guard it", "Lock it"]),
        );
        complete_task(&env.store, &first_judge, "codex", "codex");
        signed(&env, &first_judge, "codex", "Codex (m)", "codex@ai-council.invalid");
        p.step(&mut pull).await.unwrap();

        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Fixing);
        assert_eq!(stored.rounds, 1);
        assert_eq!(stored.judged, stored.head);
        assert!(stored.again);
        let fix_id = stored.task_id.clone().expect("correction task");
        assert_ne!(fix_id, first_judge);
        let fix = env.store.get(&fix_id).unwrap();
        assert_eq!(fix.state, TaskState::Ready);
        assert_eq!(fix.contract.kind, TaskKind::Implement);
        assert_eq!(fix.contract.change, Some(ChangeType::Fix));
        assert_eq!(fix.contract.role, Role::JuniorDeveloper);
        assert_eq!(
            fix.contract.objective,
            "Correct what the review of pull request 1 found"
        );
        assert_eq!(
            fix.contract.specification,
            "1. Guard it\ndo Guard it\n\n2. Lock it\ndo Lock it"
        );
        assert_eq!(fix.contract.permitted_paths, vec!["**".to_string()]);
        assert!(fix.contract.acceptance_paths.is_empty());
        assert!(fix.contract.validation.is_empty());
        assert_eq!(fix.contract.risk, Level::Medium);
        assert_eq!(
            env.hub.asked().iter().filter(|name| *name == "comment").count(),
            1
        );

        let correction = commit_files(
            &env,
            &[
                ("add.py", "codes = {}\n# guarded\n"),
                ("guard.py", "lock = True\n"),
            ],
        );
        complete_task(&env.store, &fix_id, "ada", "fhnw");
        // A crash after the push, before the state was stored: pushing again changes nothing.
        let mut pushed = p.get(&env.job.id).unwrap().unwrap();
        let branch = pushed.branch.clone();
        p._push(&env.job, &mut pushed, &branch).await.unwrap();
        assert_eq!(pushed.head, correction);
        assert_eq!(env.hub.tip("feat/add-codes"), correction);
        let count = base::git(
            &env.github,
            &["rev-list", "--count", "main..feat/add-codes"],
        );

        let mut pull = p.get(&env.job.id).unwrap().unwrap();
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Judging);
        assert_eq!(stored.rounds, 1);
        assert_eq!(stored.judged, initial_head);
        assert!(stored.again);
        assert_eq!(stored.head, correction);
        assert_eq!(
            base::git(
                &env.github,
                &["rev-list", "--count", "main..feat/add-codes"]
            ),
            count
        );
        let second_judge = stored.task_id.clone().expect("second judge task");
        assert_ne!(second_judge, fix_id);
        let task = env.store.get(&second_judge).unwrap();
        assert_eq!(task.contract.kind, TaskKind::Judge);
        assert_eq!(task.contract.objective, "Decide about pull request 1");
        assert_eq!(env.hub.said().len(), 1);

        set_result(&env, &second_judge, &decision("merge", "fine", &[], &[]));
        complete_task(&env.store, &second_judge, "codex", "codex");
        signed(&env, &second_judge, "codex", "Codex (m)", "codex@ai-council.invalid");
        let mut pull = p.get(&env.job.id).unwrap().unwrap();
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merging);
        assert_eq!(stored.rounds, 2);
        assert_eq!(stored.judged, correction);
        assert_eq!(env.hub.said().len(), 2);

        let mut pull = stored;
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert_eq!(stored.note, "");
        let found = env.hub.pull().unwrap();
        assert!(found.merged);
        assert_eq!(
            found.message.as_deref(),
            Some("feat: add codes\n\nReviewed-by: Codex (m) <codex@ai-council.invalid>")
        );
        assert_eq!(env.hub.tip("feat/add-codes"), "");
    })
    .await;
}

#[tokio::test]
async fn test_merge_after_fixes_does_not_ask_a_second_senior() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = open_to_judging(&env, &p).await;
        let judge = pull.task_id.clone().unwrap();
        set_result(
            &env,
            &judge,
            &decision("merge_after_fixes", "fine", &[], &["Guard it"]),
        );
        complete_task(&env.store, &judge, "codex", "codex");
        signed(&env, &judge, "codex", "Codex (m)", "codex@ai-council.invalid");
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Fixing);
        assert!(!stored.again);
        let fix_id = stored.task_id.clone().unwrap();
        let fix = env.store.get(&fix_id).unwrap();
        assert_eq!(fix.contract.objective, "Guard it");
        assert_eq!(fix.contract.specification, "1. Guard it\ndo Guard it");
        assert_eq!(fix.contract.kind, TaskKind::Implement);
        assert_eq!(fix.contract.change, Some(ChangeType::Fix));

        let head = commit_files(&env, &[("add.py", "codes = {}\n# guarded\n")]);
        complete_task(&env.store, &fix_id, "ada", "fhnw");
        let mut pull = p.get(&env.job.id).unwrap().unwrap();
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merging);
        assert_eq!(stored.task_id, Some(fix_id));
        assert_eq!(stored.head, head);
        assert_eq!(stored.rounds, 1);
        assert_eq!(stored.judged, pull.judged);
        assert_eq!(env.hub.tip("feat/add-codes"), head);
        assert_eq!(
            env.store
                .tasks(Some(&env.job.id), &[TaskState::Completed])
                .unwrap()
                .iter()
                .filter(|task| task.contract.kind == TaskKind::Judge)
                .count(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_job_cancelled_before_the_open_closes_its_pull_request() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        add_completed_task(&env, "Add codes", "implement");
        commit_files(&env, &[("add.py", "codes = {}\n")]);
        add_pull(&env, &p);
        env.store.cancel_job(&env.job.id, "no").unwrap();
        let mut pull = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!((pull.state, pull.note.as_str()), (P::Closed, "the job was cancelled"));
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!((stored.state, stored.note.as_str()), (P::Closed, "the job was cancelled"));
        assert!(env.hub.asked().is_empty());
        assert_eq!(
            base::git(&env.github, &["branch", "--format=%(refname:short)"]),
            "main"
        );
    })
    .await;
}

#[tokio::test]
async fn test_tidy_up_notes_a_source_error_when_deleting_the_branch() {
    local(async {
        let env = prepare().await;
        let p = pulls(&env);
        let mut pull = merging(&env, &p).await;
        fs::remove_dir_all(&env.source).unwrap();
        p.step(&mut pull).await.unwrap();
        let stored = p.get(&env.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Merged);
        assert!(
            stored
                .note
                .starts_with("the branch feat/add-codes is still on GitHub: "),
            "{}",
            stored.note
        );
        assert!(env.hub.pull().unwrap().merged);
        assert_eq!(
            env.hub.tip("feat/add-codes"),
            stored.head
        );
    })
    .await;
}
