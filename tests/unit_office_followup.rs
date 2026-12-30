mod common;

use std::cell::{Cell, RefCell};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::adapters::base::{Adapter, Turn};
use ai_council::config::OrderedMap;
use ai_council::db::Database;
use ai_council::models::{
    parse, DataPolicy, Gauge, Job, JobState, Level, Mode, Role, Task, TaskContract, TaskKind,
    TaskState as S, TurnResult, ValidationReport,
};
use ai_council::orchestrator::office::{AdapterMap, OfficeError, Orchestrator};
use ai_council::orchestrator::store::{job_from, TaskFields, TaskStore};
use ai_council::security::sandbox::{Completed, Sandbox};
use ai_council::security::supplies::SuppliesError;
use ai_council::validation::gate::{Gate, SupplyRunner};
use common::base;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;

const MODES: [&str; 4] = ["automatic", "economy", "balanced", "quality"];

static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

fn ensure_person() {
    PERSON_CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        // SAFETY: all git-using tests in this binary hold SERIAL and call this once.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn shipped_modes() -> OrderedMap<Mode> {
    let mut modes = OrderedMap::new();
    modes.insert(
        "automatic".to_string(),
        parse(json!({
            "low": "none",
            "medium": "peer",
            "high": "premium",
            "advice": true,
            "accept": false,
            "rescues": 2,
            "restarts": 2,
            "rounds": 1,
            "alone": true,
            "plan": true
        }))
        .expect("automatic mode"),
    );
    modes.insert(
        "economy".to_string(),
        parse(json!({
            "low": "none",
            "medium": "peer",
            "high": "premium",
            "advice": false,
            "accept": false,
            "rescues": 0,
            "restarts": 0,
            "rounds": null,
            "alone": false,
            "plan": false
        }))
        .expect("economy mode"),
    );
    modes.insert(
        "balanced".to_string(),
        parse(json!({
            "low": "none",
            "medium": "peer",
            "high": "premium",
            "advice": true,
            "accept": false,
            "rescues": 0,
            "restarts": 0,
            "rounds": null,
            "alone": false,
            "plan": false
        }))
        .expect("balanced mode"),
    );
    modes.insert(
        "quality".to_string(),
        parse(json!({
            "low": "peer",
            "medium": "premium",
            "high": "premium",
            "advice": true,
            "accept": true,
            "rescues": 0,
            "restarts": 0,
            "rounds": null,
            "alone": false,
            "plan": false
        }))
        .expect("quality mode"),
    );
    modes
}

struct FakeAdapter;

#[async_trait::async_trait(?Send)]
impl Adapter for FakeAdapter {
    fn written(&self) -> bool {
        false
    }

    async fn run(&self, _turn: Turn) -> TurnResult {
        unreachable!("follow-up tests do not run adapter turns")
    }

    async fn problems(&self) -> Vec<String> {
        Vec::new()
    }

    fn capacity(&self) -> usize {
        4
    }

    fn gauge(&self) -> Option<Gauge> {
        None
    }

    async fn aclose(&self) {}
}

fn adapters() -> AdapterMap {
    let mut map: AdapterMap = OrderedMap::new();
    for name in ["fhnw", "claude", "codex"] {
        map.insert(
            name.to_string(),
            Rc::new(FakeAdapter) as Rc<dyn Adapter>,
        );
    }
    map
}

/// A validation command runner that returns a fixed exit code and records every command.
struct ScriptedSupply {
    exit_code: Cell<i64>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl ScriptedSupply {
    fn new() -> Self {
        Self {
            exit_code: Cell::new(0),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn set_exit(&self, code: i64) {
        self.exit_code.set(code);
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }
}

#[async_trait::async_trait(?Send)]
impl SupplyRunner for ScriptedSupply {
    async fn run(
        &self,
        _box_: &Sandbox,
        command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        _cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        self.calls.borrow_mut().push(command.to_vec());
        Ok(Completed {
            exit_code: self.exit_code.get(),
            output: if self.exit_code.get() == 0 {
                "ok\n".to_string()
            } else {
                "failed\n".to_string()
            },
            seconds: 0.01,
            timed_out: false,
            truncated: false,
            unreachable: Vec::new(),
        })
    }
}

struct Fixture {
    _config_root: TempDir,
    _database_folder: TempDir,
    _work: TempDir,
    source: PathBuf,
    db: Rc<Database>,
    store: TaskStore,
    office: Rc<Orchestrator>,
    supply: Rc<ScriptedSupply>,
}

fn fixture() -> Fixture {
    ensure_person();
    let (config_root, mut settings) = base::settings_fixture();
    settings.modes = shipped_modes();
    let (database_folder, db) = base::db();
    let store = base::store(&db);
    let settings = Rc::new(settings);
    let supply = Rc::new(ScriptedSupply::new());
    let mut office = Orchestrator::new(Rc::clone(&settings), Rc::clone(&db), |_| adapters());
    let runner: Rc<dyn SupplyRunner> = Rc::clone(&supply) as Rc<dyn SupplyRunner>;
    let gate = Gate::new(
        Rc::clone(&office.workspaces),
        settings.artifacts(),
        Rc::clone(&office.builds),
        settings.sandbox.clone(),
        runner,
        None,
    );
    Rc::get_mut(&mut office).expect("unique office").gate = Rc::new(gate);

    let work = tempfile::tempdir().expect("work folder");
    let source = work.path().join("source");
    base::init_repo(&source, &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")]);

    Fixture {
        _config_root: config_root,
        _database_folder: database_folder,
        _work: work,
        source,
        db,
        store,
        office,
        supply,
    }
}

impl Fixture {
    async fn job_with_policy(&self, mode: &str, policy: DataPolicy) -> Job {
        let repo = self.source.to_string_lossy().into_owned();
        let job = self
            .store
            .create_job(job_from(
                "p",
                "o",
                &repo,
                policy,
                true,
                false,
                false,
                mode,
            ))
            .expect("create job");
        self.office
            .workspaces
            .create(&job.id, &self.source)
            .await
            .expect("create workspace");
        job
    }

    async fn job(&self, mode: &str) -> Job {
        self.job_with_policy(mode, DataPolicy::ExternalAllowed).await
    }

    fn add_task(&self, job: &Job, name: &str, spec: Value) -> Task {
        let ids = base::add(&self.store, job, &[], &[(name, spec)]).expect("add task");
        self.store.get(&ids[name]).expect("task")
    }

    fn start_task(&self, task: &Task, agent: &str) {
        self.store
            .transition(
                &task.id,
                S::Running,
                "",
                TaskFields {
                    agent_id: Some(Some(agent.to_string())),
                    ..Default::default()
                },
            )
            .expect("start task");
    }

    async fn commit_task(&self, job: &Job, task: &Task, path: &str, content: &str) -> String {
        let tree = self
            .office
            .workspaces
            .open(&job.id, &task.id)
            .await
            .expect("open task worktree");
        let target = tree.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create file parent");
        }
        fs::write(&target, content).expect("write change");
        let (commit, changes, violations, _) = self
            .office
            .workspaces
            .capture(&job.id, &task.id, &task.contract, |_| "change".to_string(), None)
            .await
            .expect("capture change");
        assert!(violations.is_empty(), "{violations:?}");
        let commit = commit.expect("a commit");
        self.store
            .set_commit(&task.id, Some(&commit))
            .expect("set commit");
        self.store
            .record_validation(
                &task.id,
                "a1",
                &ValidationReport {
                    passed: true,
                    commit: Some(commit.clone()),
                    violations: Vec::new(),
                    commands: Vec::new(),
                    changed_paths: changes.iter().map(|change| change.path.clone()).collect(),
                    needs_review: false,
                    fingerprint: "fingerprint".to_string(),
                    patch_path: None,
                },
            )
            .expect("record validation");
        commit
    }

    fn to_reviewing(&self, task: &Task) {
        self.store
            .transition(&task.id, S::Validating, "", TaskFields::default())
            .expect("move to validating");
        self.store
            .transition(&task.id, S::Reviewing, "needs a peer review", TaskFields::default())
            .expect("move to reviewing");
    }

    fn add_review(
        &self,
        task: &Task,
        key: &str,
        risk: Level,
        role: Role,
        reviewer: &str,
        verdict: &str,
    ) -> Task {
        let contract: TaskContract = parse(json!({
            "objective": format!("Review: {}", task.contract.objective),
            "kind": "review",
            "role": role.as_str(),
            "risk": risk.as_str(),
            "data_policy": "external_allowed",
            "permitted_paths": ["**"],
            "budget": {"max_attempts": 2}
        }))
        .expect("review contract");
        let review = self
            .store
            .internal(&task.id, &contract, key, None)
            .expect("create review");
        self.store
            .transition(
                &review.id,
                S::Running,
                "",
                TaskFields {
                    agent_id: Some(Some(reviewer.to_string())),
                    ..Default::default()
                },
            )
            .expect("start review");
        self.store
            .transition(&review.id, S::Validating, "", TaskFields::default())
            .expect("validate review");
        self.store
            .transition(&review.id, S::Completed, verdict, TaskFields::default())
            .expect("complete review");
        self.store.get(&review.id).expect("review")
    }

    fn integration(&self, job: &Job, path: &str) -> String {
        fs::read_to_string(
            self.office
                .workspaces
                .tree(&job.id, "integration")
                .join(path),
        )
        .expect("read integration file")
    }

    fn event_rows(&self, kind: &str, task_id: &str) -> Vec<Value> {
        self.db
            .all(
                "SELECT data FROM events WHERE kind = ? AND task_id = ? ORDER BY seq",
                &[&kind, &task_id],
            )
            .expect("events")
            .iter()
            .map(|row| {
                let data: String = row.get("data");
                serde_json::from_str(&data).expect("event JSON")
            })
            .collect()
    }
}

#[tokio::test]
async fn test_a_merge_advances_in_each_mode_and_never_merges_a_commit_twice() {
    local(async {
        let _serial = serial().await;
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(&job, "a", json!({"risk": "low"}));
            f.start_task(&task, "ada");
            let commit = f.commit_task(&job, &task, "app.py", "x = 2\n").await;
            let before = f
                .office
                .workspaces
                .head(&job.id, None)
                .await
                .expect("integration head");

            f.office.merge(&job, &task.id, None).await.expect("merge");
            let done = f.store.get(&task.id).expect("task");
            assert_eq!(done.state, S::Completed, "mode {mode}");
            let head = f
                .office
                .workspaces
                .head(&job.id, None)
                .await
                .expect("integration head");
            assert_ne!(head, before, "mode {mode}");
            assert_eq!(f.integration(&job, "app.py"), "x = 2\n", "mode {mode}");
            assert_eq!(f.event_rows("job.merged", &task.id).len(), 1, "mode {mode}");

            // A task whose commit is already in integration is only completed, not merged again.
            let other = f.add_task(&job, "b", json!({"risk": "low"}));
            f.start_task(&other, "ben");
            f.store
                .set_commit(&other.id, Some(&commit))
                .expect("set already merged commit");
            f.office
                .merge(&job, &other.id, None)
                .await
                .expect("skip merge");
            let skipped = f.store.get(&other.id).expect("other task");
            assert_eq!(skipped.state, S::Completed, "mode {mode}");
            assert_eq!(
                f.office
                    .workspaces
                    .head(&job.id, None)
                    .await
                    .expect("integration head"),
                head,
                "mode {mode}"
            );
            assert!(
                f.event_rows("job.merged", &other.id).is_empty(),
                "mode {mode}"
            );
            assert_eq!(f.event_rows("job.merged", &task.id).len(), 1, "mode {mode}");

            f.office.merge(&job, &task.id, None).await.expect("repeat completion");
            assert_eq!(f.event_rows("job.merged", &task.id).len(), 1);
            f.office.follow_up().expect("finish jobs");
            assert_ne!(f.store.job(&job.id).expect("job").state, JobState::Active);
        }
    })
    .await;
}

#[tokio::test]
async fn test_merge_with_unseen_integration_work_advances_only_after_passing_checks() {
    local(async {
        let _serial = serial().await;
        let f = fixture();
        let job = f.job("balanced").await;
        let a = f.add_task(&job, "a", json!({"risk": "low"}));
        let b = f.add_task(
            &job,
            "b",
            json!({"risk": "low", "validation": [{"run": "check"}]}),
        );
        f.start_task(&a, "ada");
        f.start_task(&b, "ben");
        // Both branches start at the initial integration commit.
        f.commit_task(&job, &a, "a.txt", "a\n").await;
        let commit_b = f.commit_task(&job, &b, "b.txt", "b\n").await;

        f.office.merge(&job, &a.id, None).await.expect("merge a");
        let head_after_a = f
            .office
            .workspaces
            .head(&job.id, None)
            .await
            .expect("head after a");

        f.supply.set_exit(1);
        f.office.merge(&job, &b.id, None).await.expect("failed merge");
        let blocked = f.store.get(&b.id).expect("blocked task");
        assert_eq!(blocked.state, S::Ready);
        assert_eq!(blocked.attempts, 1);
        assert!(
            blocked
                .reason
                .starts_with("fails together with finished work: `check` failed with exit code 1:"),
            "{}",
            blocked.reason
        );
        assert_eq!(
            f.office
                .workspaces
                .head(&job.id, None)
                .await
                .expect("head while blocked"),
            head_after_a
        );
        assert!(f.event_rows("job.merged", &b.id).is_empty());
        assert_eq!(f.supply.calls().len(), 1);
        let report = f
            .store
            .last_validation(&b.id)
            .expect("last validation")
            .expect("failed report");
        assert!(!report.passed);
        assert_eq!(report.commit.as_deref(), Some(commit_b.as_str()));
        assert_eq!(report.commands.len(), 1);
        assert!(!report.commands[0].passed);
        f.office.follow_up().expect("follow up on blocked job");
        assert_eq!(f.store.job(&job.id).expect("job").state, JobState::Active);

        f.supply.set_exit(0);
        f.store
            .transition(&b.id, S::Running, "", TaskFields::default())
            .expect("run again");
        f.office.merge(&job, &b.id, None).await.expect("passing merge");
        let done = f.store.get(&b.id).expect("merged task");
        assert_eq!(done.state, S::Completed);
        assert_eq!(f.supply.calls().len(), 2);
        let head_after_b = f
            .office
            .workspaces
            .head(&job.id, None)
            .await
            .expect("head after b");
        assert_ne!(head_after_b, head_after_a);
        assert_eq!(f.integration(&job, "a.txt"), "a\n");
        assert_eq!(f.integration(&job, "b.txt"), "b\n");
        assert_eq!(f.event_rows("job.merged", &b.id).len(), 1);
    })
    .await;
}

#[tokio::test]
async fn test_missing_required_artifact_blocks_the_merge_even_when_no_command_runs() {
    local(async {
        let _serial = serial().await;
        let f = fixture();
        let job = f.job("balanced").await;
        let a = f.add_task(&job, "a", json!({"risk": "low"}));
        let b = f.add_task(
            &job,
            "b",
            json!({
                "risk": "low",
                "required_artifacts": ["app.py"],
                "validation": [{"run": "check"}]
            }),
        );
        f.start_task(&a, "ada");
        f.start_task(&b, "ben");
        let commit = f.commit_task(&job, &b, "b.txt", "b\n").await;
        let tree = f.office.workspaces.open(&job.id, &a.id).await.expect("open a");
        fs::remove_file(tree.join("app.py")).expect("delete the required artifact");
        f.commit_task(&job, &a, "a.txt", "a\n").await;
        f.office.merge(&job, &a.id, None).await.expect("merge deletion");
        let head = f.office.workspaces.head(&job.id, None).await.expect("head");

        f.office.merge(&job, &b.id, None).await.expect("check merged tree");
        let blocked = f.store.get(&b.id).expect("blocked task");
        assert_eq!(blocked.state, S::Ready);
        assert_eq!(blocked.attempts, 1);
        assert!(blocked.reason.starts_with("fails together with finished work: "));
        let report = f.store.last_validation(&b.id).expect("validation").expect("report");
        assert!(!report.passed);
        assert_eq!(report.commit.as_deref(), Some(commit.as_str()));
        assert!(!report.violations.is_empty());
        assert!(report.commands.is_empty());
        assert!(f.supply.calls().is_empty());
        assert_eq!(f.office.workspaces.head(&job.id, None).await.expect("head"), head);
        assert!(!f.office.workspaces.tree(&job.id, "integration").join("b.txt").exists());
        assert!(f.event_rows("job.merged", &b.id).is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_conflict_sends_the_task_back_in_each_mode() {
    local(async {
        let _serial = serial().await;
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let a = f.add_task(&job, "a", json!({"risk": "low"}));
            let b = f.add_task(&job, "b", json!({"risk": "low"}));
            f.start_task(&a, "ada");
            f.start_task(&b, "ben");
            f.commit_task(&job, &a, "app.py", "x = 2\n").await;
            f.commit_task(&job, &b, "app.py", "x = 3\n").await;

            f.office.merge(&job, &a.id, None).await.expect("merge a");
            let head = f
                .office
                .workspaces
                .head(&job.id, None)
                .await
                .expect("integration head");
            f.office.merge(&job, &b.id, None).await.expect("merge b");

            let after = f.store.get(&b.id).expect("conflicted task");
            assert_eq!(after.state, S::Ready, "mode {mode}");
            assert_eq!(after.attempts, 1, "mode {mode}");
            assert_eq!(
                after.reason, "conflict with finished work in app.py",
                "mode {mode}"
            );
            assert_eq!(
                f.office
                    .workspaces
                    .head(&job.id, None)
                    .await
                    .expect("integration head"),
                head,
                "mode {mode}"
            );
            assert_eq!(f.integration(&job, "app.py"), "x = 2\n", "mode {mode}");
            assert!(
                f.event_rows("job.merged", &b.id).is_empty(),
                "mode {mode}"
            );

            let tree = f.office.workspaces.tree(&job.id, &b.id);
            fs::write(tree.join("draft.txt"), "unfinished\n").expect("pending work");
            let (updated, notes) = f.office
                .update_from_integration(&job, &after, "ben")
                .await
                .expect("refresh the author's worktree");
            assert_eq!(updated, tree);
            assert_eq!(
                notes,
                "Colleagues changed the same lines. Resolve the conflict markers in: app.py",
                "mode {mode}"
            );
            let conflict = fs::read_to_string(tree.join("app.py")).expect("conflict markers");
            assert!(conflict.contains("<<<<<<<"));
            assert!(conflict.contains("x = 2"));
            assert!(conflict.contains("x = 3"));
            assert_eq!(fs::read_to_string(tree.join("draft.txt")).expect("draft"), "unfinished\n");
            assert_eq!(f.integration(&job, "app.py"), "x = 2\n");
            assert_eq!(f.office.workspaces.head(&job.id, None).await.expect("head"), head);
        }
    })
    .await;
}

#[tokio::test]
async fn test_each_mode_asks_for_the_reference_reviews() {
    local(async {
        let _serial = serial().await;
        let cases: [(&str, &str, Option<(&str, Role, Level)>); 12] = [
            ("automatic", "low", None),
            ("automatic", "medium", Some(("peer", Role::JuniorReviewer, Level::Low))),
            ("automatic", "high", Some(("premium", Role::SeniorReviewer, Level::High))),
            ("economy", "low", None),
            ("economy", "medium", Some(("peer", Role::JuniorReviewer, Level::Low))),
            ("economy", "high", Some(("premium", Role::SeniorReviewer, Level::High))),
            ("balanced", "low", None),
            ("balanced", "medium", Some(("peer", Role::JuniorReviewer, Level::Low))),
            ("balanced", "high", Some(("premium", Role::SeniorReviewer, Level::High))),
            ("quality", "low", Some(("peer", Role::JuniorReviewer, Level::Low))),
            ("quality", "medium", Some(("premium", Role::SeniorReviewer, Level::High))),
            ("quality", "high", Some(("premium", Role::SeniorReviewer, Level::High))),
        ];
        for (mode, risk, expected) in cases {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(
                &job,
                "a",
                json!({"risk": risk, "validation": [{"run": "true"}]}),
            );
            f.start_task(&task, "ada");
            let tree = f
                .office
                .workspaces
                .open(&job.id, &task.id)
                .await
                .expect("open worktree");
            fs::write(tree.join("app.py"), "x = 2\n").expect("write change");
            let agent = f
                .office
                .settings
                .staff()
                .get("ada")
                .expect("ada")
                .clone();
            f.office
                .validate(&job, &task, &agent, "a1", None)
                .await
                .expect("validate");

            let after = f.store.get(&task.id).expect("task");
            let reviews = f
                .store
                .children(&task.id, TaskKind::Review)
                .expect("reviews");
            match expected {
                None => {
                    assert_eq!(after.state, S::Completed, "{mode}/{risk}");
                    assert!(reviews.is_empty(), "{mode}/{risk}");
                    assert_eq!(f.integration(&job, "app.py"), "x = 2\n", "{mode}/{risk}");
                }
                Some((need, role, level)) => {
                    assert_eq!(after.state, S::Reviewing, "{mode}/{risk}");
                    assert_eq!(
                        after.reason,
                        format!("needs a {need} review"),
                        "{mode}/{risk}"
                    );
                    assert_eq!(reviews.len(), 1, "{mode}/{risk}");
                    let review = &reviews[0];
                    assert_eq!(review.contract.kind, TaskKind::Review, "{mode}/{risk}");
                    assert_eq!(review.contract.objective, "Review: a", "{mode}/{risk}");
                    assert_eq!(review.contract.role, role, "{mode}/{risk}");
                    assert_eq!(review.contract.risk, level, "{mode}/{risk}");
                    assert_eq!(review.contract.budget.max_attempts, 2, "{mode}/{risk}");
                    assert_eq!(
                        review.contract.permitted_paths,
                        vec!["**".to_string()],
                        "{mode}/{risk}"
                    );
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_review_asking_for_changes_in_each_mode() {
    local(async {
        let _serial = serial().await;
        let changes = json!({
            "verdict": "changes",
            "findings": [{"file": "app.py", "line": 1, "problem": "it may rain"}]
        })
        .to_string();
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(
                &job,
                "a",
                json!({"risk": "low", "budget": {"max_attempts": 1}}),
            );
            f.start_task(&task, "ada");
            f.commit_task(&job, &task, "app.py", "x = 2\n").await;
            f.to_reviewing(&task);
            let review = f.add_review(
                &task,
                "review-1",
                Level::Low,
                Role::JuniorReviewer,
                "iris",
                &changes,
            );
            let task_now = f.store.get(&task.id).expect("task");
            f.office
                .apply_verdict(&task_now, &review)
                .await
                .expect("apply verdict");
            let after = f.store.get(&task.id).expect("task");
            assert_eq!(after.state, S::NeedsHelp, "mode {mode}");
            assert_eq!(after.attempts, 1, "mode {mode}");
            assert_eq!(
                after.reason, "after 1 attempts: the review asked for changes",
                "mode {mode}"
            );
            let rows = f
                .db
                .all(
                    "SELECT recipient, type, body, dedupe_key FROM messages WHERE task_id = ?",
                    &[&task.id],
                )
                .expect("messages");
            assert_eq!(rows.len(), 1, "mode {mode}");
            let recipient: String = rows[0].get("recipient");
            let kind: String = rows[0].get("type");
            let body: String = rows[0].get("body");
            let dedupe: Option<String> = rows[0].get("dedupe_key");
            assert_eq!(recipient, "ada", "mode {mode}");
            assert_eq!(kind, "finding", "mode {mode}");
            assert_eq!(
                body,
                "iris reviewed your change and asks for corrections:\n- app.py:1: it may rain",
                "mode {mode}"
            );
            assert_eq!(
                dedupe,
                Some(format!("verdict:{}", review.id)),
                "mode {mode}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_automatic_asks_a_premium_reviewer_after_a_peer_round() {
    local(async {
        let _serial = serial().await;
        let changes = json!({
            "verdict": "changes",
            "findings": [{"file": "app.py", "line": 1, "problem": "it may rain"}]
        })
        .to_string();
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(
                &job,
                "a",
                json!({"risk": "low", "budget": {"max_attempts": 3}}),
            );
            f.start_task(&task, "ada");
            f.commit_task(&job, &task, "app.py", "x = 2\n").await;
            f.to_reviewing(&task);
            f.add_review(
                &task,
                "review-1",
                Level::Low,
                Role::JuniorReviewer,
                "iris",
                &changes,
            );
            let second = f.add_review(
                &task,
                "review-2",
                Level::Low,
                Role::JuniorReviewer,
                "iris",
                &changes,
            );
            let task_now = f.store.get(&task.id).expect("task");
            f.office
                .apply_verdict(&task_now, &second)
                .await
                .expect("apply verdict");
            let after = f.store.get(&task.id).expect("task");
            if mode == "automatic" {
                assert_eq!(after.state, S::Reviewing);
                assert_eq!(after.reason, "needs a peer review");
                let reviews = f
                    .store
                    .children(&task.id, TaskKind::Review)
                    .expect("reviews");
                assert_eq!(reviews.len(), 3);
                let premium = reviews
                    .iter()
                    .find(|review| review.contract.risk == Level::High)
                    .expect("premium review");
                assert_eq!(premium.contract.role, Role::SeniorReviewer);
                assert_eq!(premium.contract.objective, "Review: a");
                assert_eq!(premium.contract.budget.max_attempts, 2);
                let messages = f
                    .db
                    .all("SELECT id FROM messages WHERE task_id = ?", &[&task.id])
                    .expect("messages");
                assert!(messages.is_empty());
            } else {
                assert_eq!(after.state, S::Ready, "mode {mode}");
                assert_eq!(after.reason, "the review asked for changes", "mode {mode}");
                assert_eq!(after.attempts, 1, "mode {mode}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_accepted_high_risk_review_needs_a_person_only_where_the_mode_says_so() {
    local(async {
        let _serial = serial().await;
        let approve = json!({"verdict": "approve", "findings": []}).to_string();
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(&job, "a", json!({"risk": "high"}));
            f.start_task(&task, "ada");
            let commit = f.commit_task(&job, &task, "app.py", "x = 2\n").await;
            f.to_reviewing(&task);
            let review = f.add_review(
                &task,
                "review-1",
                Level::High,
                Role::SeniorReviewer,
                "codex",
                &approve,
            );
            let task_now = f.store.get(&task.id).expect("task");
            f.office
                .apply_verdict(&task_now, &review)
                .await
                .expect("apply verdict");
            let after = f.store.get(&task.id).expect("task");
            if mode == "quality" {
                assert_eq!(after.state, S::NeedsApproval);
                assert_eq!(after.reason, "codex approved it; you decide");
                assert_eq!(
                    f.db.flag(&format!("reviewed:{}", task.id))
                        .expect("flag"),
                    Some(format!("{commit} {}", review.id))
                );
                assert!(
                    f.event_rows("job.merged", &task.id).is_empty(),
                    "mode {mode}"
                );
                f.db.set_flag(&format!("approval:{}", task.id), Some("approve"))
                    .expect("approval");
                f.office
                    .after_approval(&after)
                    .await
                    .expect("after approval");
                let done = f.store.get(&task.id).expect("task");
                assert_eq!(done.state, S::Completed);
                assert_eq!(f.integration(&job, "app.py"), "x = 2\n");
                assert_eq!(f.event_rows("job.merged", &task.id).len(), 1);
            } else {
                assert_eq!(after.state, S::Completed, "mode {mode}");
                assert_eq!(f.integration(&job, "app.py"), "x = 2\n", "mode {mode}");
                assert_eq!(f.event_rows("job.merged", &task.id).len(), 1, "mode {mode}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_stuck_task_in_each_mode_gets_the_reference_help() {
    local(async {
        let _serial = serial().await;
        for mode in MODES {
            let f = fixture();
            let job = f.job(mode).await;
            let task = f.add_task(&job, "a", json!({"risk": "low", "kind": "implement"}));
            f.start_task(&task, "ada");
            f.store
                .transition(
                    &task.id,
                    S::NeedsHelp,
                    "after 3 attempts: no idea",
                    TaskFields::default(),
                )
                .expect("stuck");
            f.office
                .help(&f.store.get(&task.id).expect("task"))
                .expect("help");

            let advice = f
                .store
                .children(&task.id, TaskKind::Advice)
                .expect("advice");
            let rescues = f
                .store
                .children(&task.id, TaskKind::Rescue)
                .expect("rescue");
            if mode == "economy" {
                assert!(advice.is_empty(), "mode {mode}");
                assert!(rescues.is_empty(), "mode {mode}");
                continue;
            }
            assert_eq!(advice.len(), 1, "mode {mode}");
            assert!(rescues.is_empty(), "mode {mode}");
            let advice = &advice[0];
            assert_eq!(advice.contract.objective, "Advice: a", "mode {mode}");
            assert_eq!(advice.contract.role, Role::SeniorEngineer, "mode {mode}");
            assert_eq!(advice.contract.risk, Level::Low, "mode {mode}");
            assert_eq!(advice.contract.budget.max_attempts, 2, "mode {mode}");
            assert_eq!(
                advice.contract.permitted_paths,
                vec!["**".to_string()],
                "mode {mode}"
            );
            assert_eq!(
                advice.contract.data_policy,
                DataPolicy::ExternalAllowed,
                "mode {mode}"
            );
            assert_eq!(
                f.store.get(&task.id).expect("task").state,
                S::NeedsHelp,
                "mode {mode}"
            );

            f.store
                .transition(&advice.id, S::Cancelled, "test", TaskFields::default())
                .expect("cancel advice");
            f.office
                .help(&f.store.get(&task.id).expect("task"))
                .expect("help again");
            let rescues = f
                .store
                .children(&task.id, TaskKind::Rescue)
                .expect("rescue");
            if mode == "automatic" {
                assert_eq!(rescues.len(), 1);
                assert_eq!(rescues[0].contract.objective, "Take over: a");
                assert_eq!(rescues[0].contract.role, Role::SeniorEngineer);
                assert_eq!(rescues[0].contract.risk, Level::Low);
                assert_eq!(rescues[0].contract.budget.max_attempts, 2);
                f.store
                    .transition(&rescues[0].id, S::Cancelled, "test", TaskFields::default())
                    .expect("cancel first rescue");
                f.office
                    .help(&f.store.get(&task.id).expect("task"))
                    .expect("help for second rescue");
                let rescues = f
                    .store
                    .children(&task.id, TaskKind::Rescue)
                    .expect("rescue");
                assert_eq!(rescues.len(), 2);
                f.store
                    .transition(&rescues[1].id, S::Cancelled, "test", TaskFields::default())
                    .expect("cancel second rescue");
                f.office
                    .help(&f.store.get(&task.id).expect("task"))
                    .expect("no third rescue");
                assert_eq!(
                    f.store
                        .children(&task.id, TaskKind::Rescue)
                        .expect("rescue")
                        .len(),
                    2
                );
            } else {
                assert!(rescues.is_empty(), "mode {mode}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_stuck_task_without_advisers_restarts_only_in_automatic() {
    local(async {
        let _serial = serial().await;
        for mode in MODES {
            let f = fixture();
            let job = f
                .job_with_policy(mode, DataPolicy::LocalOnly)
                .await;
            let task = f.add_task(&job, "a", json!({"risk": "low", "kind": "implement"}));
            f.start_task(&task, "ada");
            f.store
                .transition(
                    &task.id,
                    S::NeedsHelp,
                    "after 3 attempts: no idea",
                    TaskFields::default(),
                )
                .expect("stuck");
            f.office
                .help(&f.store.get(&task.id).expect("task"))
                .expect("help");
            let after = f.store.get(&task.id).expect("task");
            let events = f.event_rows("task.restarted", &task.id);
            if mode == "automatic" {
                assert_eq!(after.state, S::Ready);
                assert_eq!(after.reason, "another agent got stuck: after 3 attempts: no idea");
                assert_eq!(after.agent_id, None);
                assert_eq!(after.attempts, 0);
                assert_eq!(events.len(), 1);
                assert_eq!(
                    events[0]["text"],
                    "after 3 attempts: no idea; a colleague starts over"
                );
                assert_eq!(events[0]["on"], "implement");
            } else {
                assert_eq!(after.state, S::NeedsHelp, "mode {mode}");
                assert_eq!(after.reason, "after 3 attempts: no idea", "mode {mode}");
                assert!(events.is_empty(), "mode {mode}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_guard_stops_following_a_task_when_aborted() {
    local(async {
        let _serial = serial().await;
        let f = fixture();
        let task_id = "t-aborted".to_string();
        let placeholder = tokio::task::spawn_local(async {});
        f.office
            .following
            .borrow_mut()
            .insert(task_id.clone(), placeholder);

        let started = Rc::new(Cell::new(false));
        let step_started = Rc::clone(&started);
        let office = Rc::clone(&f.office);
        let followed = task_id.clone();
        let handle = tokio::task::spawn_local(async move {
            office
                .guard(
                    &followed,
                    async move {
                        step_started.set(true);
                        std::future::pending::<Result<(), OfficeError>>().await
                    },
                )
                .await
        });
        while !started.get() {
            tokio::task::yield_now().await;
        }
        assert!(f.office.following.borrow().contains_key(&task_id));

        handle.abort();
        let cancelled = handle.await.expect_err("guard task was aborted");
        assert!(cancelled.is_cancelled());
        assert!(!f.office.following.borrow().contains_key(&task_id));
    })
    .await;
}
